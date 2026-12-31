//! Test support for the `it` binary's modules: the apps the tests run (`apps/fixture-*`,
//! `apps/team-space` and `apps/rooms`) built into components, and the in-process three-node cluster.

// Each module of the `it` binary uses a different subset of this one.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use calimero_app_build::{build_bytes_in_repo_cache, CachedApp};
use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::attest::Mode;
use calimero_node::{run, run_job, Config, JobConfig, Running, RunningJob};

use crate::harness::poll;

pub mod egress;
pub mod paging;

/// The app `apps/<name>` (e.g. "fixture-kv" or "team-space") as a component, built on first use and cached
/// by source hash under `target/app-components` (the fixture, the SDK crates, the toolchain and
/// app-build's post-processing are hashed; see `calimero_app_build::cache_key`).
pub fn component(name: &str) -> Vec<u8> {
    components(name).app
}

/// [`component`] with every `publicView` mark cleared: the release of an app that declares no
/// `bytes.egress`, which the node refuses while any view is marked.
pub fn component_without_public_views(name: &str) -> Vec<u8> {
    let wasm = component(name);
    let mut abi = calimero_app_build::abi_of(&wasm).unwrap().unwrap();
    for m in abi["methods"].as_object_mut().unwrap().values_mut() {
        m["publicView"] = serde_json::json!(false);
    }
    calimero_app_build::with_abi(&wasm, &abi).unwrap()
}

/// The app `apps/<name>`'s app component and, when it declares compute methods, its compute component.
pub fn components(name: &str) -> CachedApp {
    build(&Path::new("apps").join(name))
}

/// The guest crate at `dir` (relative to the repository root), cached like [`component`].
pub fn guest(dir: &str) -> Vec<u8> {
    build(Path::new(dir)).app
}

/// The Rooms reference app (`apps/rooms`) as a component, cached like [`component`].
pub fn rooms() -> Vec<u8> {
    build(Path::new("apps/rooms")).app
}

/// Builds the guest crate at `dir` (relative to the repository root), cached by source hash.
fn build(dir: &Path) -> CachedApp {
    // Tests run in parallel threads of one process; two builds of the same crate into
    // one target directory race, so builds are serialized.
    static BUILDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one_at_a_time = BUILDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    build_bytes_in_repo_cache(dir).unwrap_or_else(|e| panic!("build {}: {e}", dir.display()))
}

pub const ORIGIN: &str = "http://localhost:3000";

/// The operator key test clusters start with (`Config::operator_key`).
pub const OPERATOR_SEED: [u8; 32] = [9; 32];
/// How long an upgrade run may take: each step's compile takes up to 5 s under a full `it` run.
pub const RUN_FINISHES: Duration = Duration::from_secs(20);

/// [`OPERATOR_SEED`]'s public key, hex, as `--operator-key` takes it.
pub fn operator_public() -> String {
    hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&OPERATOR_SEED)
            .verifying_key()
            .to_bytes(),
    )
}

/// POST an operator decision as mdma does: sent as is, and once the node
/// names what to sign (`428 OPERATOR_SIGNATURE_REQUIRED`), again with the
/// operator key's signature over it.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error type, as its `post` returns it"
)]
pub async fn ops_signed(
    client: &Client,
    path: &str,
    body: serde_json::Value,
) -> Result<serde_json::Value, calimero_client::Error> {
    let req = calimero_client::Request::new(reqwest::Method::POST, path).json(body);
    client
        .transport()
        .approved(req, None, Some(&operator_sign))
        .await
}

/// DELETE an operator decision (removing a node), signed as [`ops_signed`].
#[allow(
    clippy::result_large_err,
    reason = "the client's own error type, as its `delete` returns it"
)]
pub async fn ops_signed_delete(
    client: &Client,
    path: &str,
) -> Result<serde_json::Value, calimero_client::Error> {
    let req =
        calimero_client::Request::new(reqwest::Method::DELETE, path).json(serde_json::json!({}));
    client
        .transport()
        .approved(req, None, Some(&operator_sign))
        .await
}

/// The operator's statement as a signer makes it now: it expires in a day.
pub fn operator_statement(
    subject: &str,
    method: &str,
    args: &serde_json::Value,
) -> calimero_node::proof::Statement {
    let expires = calimero_node::types::now_secs() + calimero_node::proof::OPERATOR_STATEMENT_SECS;
    calimero_node::proof::Statement::for_operator(subject, method, args, expires)
}

/// The operator key's signature over `message`.
pub fn operator_sign(message: &[u8]) -> Vec<u8> {
    use ed25519_dalek::Signer;
    ed25519_dalek::SigningKey::from_bytes(&OPERATOR_SEED)
        .sign(message)
        .to_bytes()
        .to_vec()
}

pub use crate::harness::free_port;

pub struct Cluster {
    pub nodes: Vec<Option<Running>>,
    pub urls: Vec<String>,
    pub configs: Vec<Config>,
    _dirs: Vec<tempfile::TempDir>,
}

/// Numbers the clusters this process starts: each gets a name of its own, as
/// `tests/harness/cluster.rs` does, so its peer secret is its own and a node of
/// another test's cluster that a reused port leads to refuses its Raft messages.
static NEXT_CLUSTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl Cluster {
    pub async fn start(n: u64) -> Self {
        Self::start_with(n, |_| {}).await
    }

    pub async fn start_with(n: u64, configure: impl Fn(&mut Config)) -> Self {
        let deadline = tokio::time::Instant::now() + crate::harness::FORMS_WITHIN;
        // `free_port` hands the port back before a node binds it, so another test
        // can take it meanwhile: a cluster that loses that race starts again on
        // other ports, as `tests/harness/cluster.rs` does.
        let mut attempt = 0;
        let (nodes, urls, configs, dirs) = loop {
            attempt += 1;
            let ports: Vec<u16> = (0..n).map(|_| free_port()).collect();
            let urls: Vec<String> = ports
                .iter()
                .map(|p| format!("http://127.0.0.1:{p}/"))
                .collect();
            let peers: BTreeMap<u64, String> = urls
                .iter()
                .enumerate()
                .map(|(i, u)| (i as u64 + 1, u.clone()))
                .collect();
            let mut nodes: Vec<Option<Running>> = Vec::new();
            let mut dirs = Vec::new();
            let mut configs = Vec::new();
            // `c` keeps these apart from `harness::cluster_name`'s, whose counter is its own
            // and which shares the process with this one in `tests/it`.
            let name = format!(
                "test-{}-c{}",
                std::process::id(),
                NEXT_CLUSTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            );
            let mut failed = None;
            for (i, port) in ports.iter().enumerate() {
                let dir = tempfile::tempdir().unwrap();
                let mut config = Config {
                    node_id: i as u64 + 1,
                    public_url: urls[i].clone(),
                    listen: format!("127.0.0.1:{port}").parse().unwrap(),
                    data_dir: dir.path().to_owned(),
                    peers: peers.clone(),
                    bootstrap: i == 0,
                    cluster: name.clone(),
                    storage_key: [42; 32],
                    attestation: Mode::Mock,
                    allow_mock_peers: true,
                    tls_extra_roots: Vec::new(),
                    sealed_required: true,
                    rp_id: "localhost".into(),
                    origins: vec![ORIGIN.into()],
                    release: "test".into(),
                    ops_token: Some("ops-secret".into()),
                    ops_token_sha256: None,
                    metrics_listen: None,
                    replicas: 3,
                    backup_dir: Some(dir.path().join("backups")),
                    backup_upload_state: None,
                    backup_upload_url: None,
                    recovery_dir: Some(dir.path().join("recovery")),
                    recover_from: None,
                    restore_from: None,
                    raft: calimero_log::Config {
                        heartbeat_ms: 100,
                        election_min_ms: 500,
                        election_max_ms: 1000,
                        snapshot_every: 200,
                        snapshot_scale_bytes: None,
                        ordered_tags: calimero_node::component::records::as_tested(),
                        ..calimero_log::Config::default()
                    },
                    read_wait: Duration::from_secs(2),
                    // Shorter than production's `TENANT_DROP_GRACE`, so a test of placement waits less.
                    tenant_drop_grace: Duration::from_secs(3),
                    sys_read_lease: Duration::ZERO,
                    app_read_lease: Some(true),
                    refresh_rotate_after: calimero_node::api::REFRESH_ROTATE_AFTER,
                    // Tests sign up many accounts on one node; a test of the pace sets its own.
                    sign_ups_per_minute: 100_000,
                    sealed_handshakes_per_second: None,
                    max_inflight_requests: 0,
                    tee_release: None,
                    tee_profile: None,
                    peer_measurements: calimero_client::Measurements::None,
                    clock_offset_ms: 0,
                    kms_keys: Default::default(),
                    rollback: None,
                    accept_rollback: false,
                    budget: None,
                    registry: None,
                    // The component fixtures are raw uploads (`POST /bundles`), development only.
                    allow_unsigned_bundles: true,
                    allow_package_uploads: true,
                    app_logs: false,
                    outbound: None,
                    governance: Default::default(),
                    apps_domain: None,
                    origin_dns: None,
                    attestation_verifier_url: None,
                    operator_key: Some(operator_public()),
                };
                configure(&mut config);
                configs.push(config.clone());
                match crate::harness::start_by(deadline, config, nodes.iter().flatten()).await {
                    Ok(r) => nodes.push(Some(r)),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
                dirs.push(dir);
            }
            match failed {
                None => break (nodes, urls, configs, dirs),
                Some(e) if attempt < 3 => {
                    eprintln!("cluster start failed ({e:#}); retrying on other ports");
                    for r in nodes.into_iter().flatten() {
                        r.stop().await;
                    }
                }
                Some(e) => panic!("cluster did not start: {e:#}"),
            }
        };
        let c = Self {
            nodes,
            urls,
            configs,
            _dirs: dirs,
        };
        crate::harness::formed(deadline, c.nodes.iter().flatten(), n as usize).await;
        c
    }

    pub fn client(&self, i: usize) -> Client {
        Client::connect(
            &self.urls[i],
            Policy {
                allow_mock: true,
                ..Policy::default()
            },
        )
        .unwrap()
    }

    pub async fn stop(&mut self, i: usize) {
        if let Some(r) = self.nodes[i].take() {
            r.stop().await;
        }
    }

    /// Stop node `i` as a crash does: its groups first, so it hands no lead on.
    pub async fn crash(&mut self, i: usize) {
        self.nodes[i].as_ref().unwrap().node.engine.shutdown().await;
        self.stop(i).await;
    }

    /// Start node `i` again from its data directory, its configuration changed by `configure`.
    pub async fn restart(&mut self, i: usize, configure: impl Fn(&mut Config)) {
        let node = self.nodes[i]
            .as_ref()
            .map(|r| std::sync::Arc::downgrade(&r.node));
        self.stop(i).await;
        // Whatever still holds the node after its stop keeps the store, and its lock, open.
        let held = || node.as_ref().map_or(0, std::sync::Weak::strong_count);
        let mut config = self.configs[i].clone();
        config.bootstrap = false;
        configure(&mut config);
        // The stopped node's tasks may hold its log open for a moment.
        let mut last = None;
        for _ in 0..50 {
            match run(config.clone()).await {
                Ok(r) => {
                    self.nodes[i] = Some(r);
                    return;
                }
                Err(e) => last = Some(e),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!(
            "node {i} did not restart: {:#}; {} strong references to its Node outlived its stop",
            last.unwrap(),
            held()
        );
    }

    pub fn app_leader(&self, app: &str) -> Option<usize> {
        self.nodes.iter().enumerate().find_map(|(i, r)| {
            let r = r.as_ref()?;
            r.node
                .hosted(app)
                .filter(|g| g.status().is_leader)
                .map(|_| i)
        })
    }
}

/// Hands the lead of organization `org`'s group on where node `i` has it: a write to the group waits
/// until its leader applied root, so one made while `i` is behind on root must not be `i`'s.
pub async fn another_leads_org(nodes: &[Option<Running>], i: usize, org: &str) {
    let node = &nodes[i].as_ref().unwrap().node;
    poll::eventually(poll::EVENTUALLY, "another node leads the group", || async {
        // No copy here: one of its holders leads it.
        let Some(group) = node.tenant_replica(org) else {
            return Ok(());
        };
        let (status, me) = (group.status(), node.config.node_id);
        if !status.is_leader && status.leader.is_some_and(|l| l != me) {
            return Ok(());
        }
        if let Some(to) = status.voters.iter().find(|v| status.is_leader && **v != me) {
            group.hand_lead_to(*to).await.map_err(|e| e.to_string())?;
        }
        Err(format!("{status:?}"))
    })
    .await;
}

/// The caller's own organization, as a person's was before sign-ups stopped making one:
/// its only organization, else one made now ("Home").
#[allow(dead_code, reason = "a helper each test binary uses or not")]
pub async fn home_org(client: &Client) -> String {
    if let Ok(org) = client.sole_org().await {
        return org;
    }
    let made = client.orgs().create("Home", None, None).await.unwrap();
    serde_json::to_value(made).unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned()
}

pub async fn signed_up(c: &Cluster, i: usize, name: &str) -> (Client, SoftAuthenticator) {
    let client = c.client(i);
    let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
    let _s = client.sign_up(&mut pk, name).await.unwrap();
    (client, pk)
}

impl Cluster {
    /// Moves the app clock of every running node by `ms`.
    pub fn advance_all(&self, ms: i64) {
        for r in self.nodes.iter().flatten() {
            r.node.advance_clock(ms);
        }
    }

    /// Deletes `segments` on every node, which store none they are given until
    /// [`Cluster::keep_segments`]: an upload's late push or an entry's fetch would bring one back.
    #[allow(
        clippy::disallowed_methods,
        reason = "a test drops the nodes' stored bytes directly, off any runtime path"
    )]
    pub fn forget_segments(&self, segments: &[String]) {
        let nodes = || self.nodes.iter().flatten().map(|n| &n.node);
        for n in nodes() {
            calimero_node::testing::keep_no_segments(&n.config.data_dir, true);
        }
        for n in nodes() {
            for h in segments {
                n.engine.delete_segment(h).unwrap();
            }
        }
    }

    /// The nodes store the segments they are given again.
    pub fn keep_segments(&self) {
        for n in self.nodes.iter().flatten() {
            calimero_node::testing::keep_no_segments(&n.node.config.data_dir, false);
        }
    }

    /// The applied index of `app` on node `i`.
    pub fn applied_on(&self, i: usize, app: &str) -> u64 {
        self.nodes[i]
            .as_ref()
            .unwrap()
            .node
            .hosted_even_empty(app)
            .unwrap()
            .applied()
    }

    /// Waits until node `i` has applied what `app`'s leader has, and answers its index:
    /// a call is answered once a majority holds it, which may leave node `i` out.
    pub async fn caught_up_on(&self, i: usize, app: &str) -> u64 {
        poll::found(
            poll::EVENTUALLY,
            &format!("node {i} applied what the leader has"),
            || {
                let target = self.applied_on(self.app_leader(app)?, app);
                let group = self.nodes[i].as_ref()?.node.hosted(app)?;
                Some(group.applied()).filter(|applied| *applied >= target)
            },
        )
        .await
    }
}

/// A job node started next to a cluster ([`Cluster::start_job_node`]).
pub struct JobNode {
    pub running: RunningJob,
    pub id: u64,
    pub url: String,
    _dir: tempfile::TempDir,
}

impl Cluster {
    /// Starts job node `id` with the cluster's settings, `configure` applied
    /// last. It is not in the directory until [`Cluster::register_job_node`].
    pub async fn start_job_node(&self, id: u64, configure: impl Fn(&mut JobConfig)) -> JobNode {
        let dir = tempfile::tempdir().unwrap();
        let from = &self.configs[0];
        let mut config = JobConfig {
            node_id: id,
            listen: format!("127.0.0.1:{}", free_port()).parse().unwrap(),
            data_dir: dir.path().to_owned(),
            cluster: from.cluster.clone(),
            attestation: from.attestation,
            sealed_required: from.sealed_required,
            release: from.release.clone(),
            tee_release: from.tee_release.clone(),
            tee_profile: from.tee_profile.clone(),
            cluster_identity: self.nodes[0].as_ref().unwrap().node.cluster_identity(),
            slots: calimero_node::RUNS_PER_JOB_NODE,
            disk: None,
            seal_scratch: true,
        };
        configure(&mut config);
        let url = format!("http://127.0.0.1:{}/", config.listen.port());
        JobNode {
            running: run_job(config).await.unwrap(),
            id,
            url,
            _dir: dir,
        }
    }

    /// Registers `addr` as job node `id` through `/ops/nodes` and waits until
    /// the first node's directory shows it.
    pub async fn register_job_node(&self, id: u64, addr: &str) {
        self.register_job_node_in(id, addr, None).await;
    }

    /// [`Cluster::register_job_node`] into the pool `pool` names.
    pub async fn register_job_node_in(&self, id: u64, addr: &str, pool: Option<&str>) {
        let ops = self.client(0);
        ops.use_api_key("ops-secret").await;
        let mut body = serde_json::json!({ "id": id, "addr": addr, "role": "job" });
        if let Some(pool) = pool {
            body["pool"] = pool.into();
        }
        let _ = ops_signed(&ops, "ops/nodes", body).await.unwrap();
        let node = &self.nodes[0].as_ref().unwrap().node;
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node 1 applied job node {id}"),
            || node.sys(|s| s.job_nodes().any(|n| n.id == id)),
        )
        .await;
    }

    /// Waits until the leader's admission of job node `id` put its reported slots in node 1's
    /// directory: a run is granted nothing before.
    pub async fn wait_job_slots(&self, id: u64) {
        let node = &self.nodes[0].as_ref().unwrap().node;
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            &format!("node 1 holds job node {id}'s reported slots"),
            || node.sys(|s| s.job_nodes().any(|n| n.id == id && n.slots > 0)),
        )
        .await;
    }
}

/// The key the test packages are signed with.
pub const PUBLISHER: [u8; 32] = [9; 32];

/// A signed single-service `.mpk` shipping `compute` as the service's compute component, when given.
pub fn mpk_with(
    package: &str,
    version: &str,
    wasm: &[u8],
    compute: Option<&[u8]>,
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    mpk_parts(package, version, Some(wasm), compute, "0.1.0", key)
}

/// [`mpk_with`], whose manifest declares `min_runtime` as its `minRuntimeVersion`.
pub fn mpk_needing(
    package: &str,
    version: &str,
    wasm: &[u8],
    compute: Option<&[u8]>,
    min_runtime: &str,
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    mpk_parts(package, version, Some(wasm), compute, min_runtime, key)
}

/// A signed single-service `.mpk` that may ship only its compute component.
pub fn mpk_parts(
    package: &str,
    version: &str,
    wasm: Option<&[u8]>,
    compute: Option<&[u8]>,
    min_runtime: &str,
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    mpk_build(
        package,
        version,
        wasm,
        compute,
        min_runtime,
        false,
        None,
        None,
        None,
        key,
    )
}

/// A signed single-service `.mpk` of `wasm` whose manifest declares the removed `files.grants`.
pub fn mpk_declaring_file_grants(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    let files = Some(serde_json::json!({ "grants": "export" }));
    mpk_build(
        package,
        version,
        Some(wasm),
        None,
        "0.1.0",
        false,
        files,
        None,
        None,
        key,
    )
}

/// A signed single-service `.mpk` of `wasm` whose manifest declares `bytes.egress`.
pub fn mpk_with_bytes_egress(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    let bytes = Some(calimero_bundle::BundleBytes { egress: true });
    mpk_build(
        package,
        version,
        Some(wasm),
        None,
        "0.1.0",
        false,
        None,
        bytes,
        None,
        key,
    )
}

/// [`mpk_with_bytes_egress`] whose manifest also says `guests: allowed`.
pub fn mpk_with_bytes_egress_for_guests(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    let bytes = Some(calimero_bundle::BundleBytes { egress: true });
    let guests = Some(calimero_bundle::GuestPolicy::Allowed);
    mpk_build(
        package,
        version,
        Some(wasm),
        None,
        "0.1.0",
        false,
        None,
        bytes,
        guests,
        key,
    )
}

/// A signed `.mpk` with the app and compute component declared by one named service.
pub fn mpk_named_service(
    package: &str,
    version: &str,
    wasm: &[u8],
    compute: &[u8],
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    let (wasm, compute) = (Some(wasm), Some(compute));
    mpk_build(
        package, version, wasm, compute, "0.1.0", true, None, None, None, key,
    )
}

#[allow(clippy::too_many_arguments)]
fn mpk_build(
    package: &str,
    version: &str,
    wasm: Option<&[u8]>,
    compute: Option<&[u8]>,
    min_runtime: &str,
    named_service: bool,
    files: Option<serde_json::Value>,
    bytes: Option<calimero_bundle::BundleBytes>,
    guests: Option<calimero_bundle::GuestPolicy>,
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    use sha2::Digest;
    let artifact = |path: &str, bytes: &[u8]| calimero_bundle::BundleArtifact {
        path: path.to_owned(),
        hash: hex::encode(sha2::Sha256::digest(bytes)),
        size: bytes.len() as u64,
    };
    let mut manifest = calimero_bundle::BundleManifest {
        version: "1.0".to_owned(),
        package: package.to_owned(),
        app_version: version.to_owned(),
        signer_id: Some(calimero_bundle::derive_signer_id_did_key(
            key.verifying_key().as_bytes(),
        )),
        min_runtime_version: min_runtime.to_owned(),
        metadata: None,
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: wasm.map(|w| artifact("app.wasm", w)),
        abi: None,
        compute: compute.map(|c| artifact("compute.wasm", c)),
        links: None,
        frontend: None,
        frontend_aliases: Vec::new(),
        upgrades: None,
        instance_org: None,
        guests,
        lineage: None,
        outbound: Vec::new(),
        secrets: None,
        uses: None,
        services: None,
        files,
        bytes,
        visitors: None,
        recipes: Vec::new(),
        signature: None,
    };
    if named_service {
        manifest.services = Some(vec![calimero_bundle::BundleService {
            name: "svc".to_owned(),
            wasm: manifest.wasm.take().unwrap(),
            abi: None,
            compute: manifest.compute.take(),
        }]);
    }
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let mut entries = vec![("manifest.json", serde_json::to_vec(&manifest).unwrap())];
    entries.extend(wasm.map(|w| ("app.wasm", w.to_vec())));
    entries.extend(compute.map(|c| ("compute.wasm", c.to_vec())));
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// Hands bytes to the app as a call's byte body (`dropBody` of the fixture apps), which keeps no
/// reference. Answers its `id`, `blobId`, `size`, `sha256` and the call's `index`.
pub trait UploadBytes {
    fn upload_bytes(
        &self,
        app: &str,
        bytes: Vec<u8>,
    ) -> impl std::future::Future<Output = calimero_client::Result<serde_json::Value>> + Send;
}

impl UploadBytes for Client {
    async fn upload_bytes(
        &self,
        app: &str,
        bytes: Vec<u8>,
    ) -> calimero_client::Result<serde_json::Value> {
        use sha2::Digest;
        let (size, sha256) = (
            bytes.len() as u64,
            hex::encode(sha2::Sha256::digest(&bytes)),
        );
        let done = self
            .call_with_body(app, "dropBody", &serde_json::json!({}), None, bytes)
            .await?;
        let id = done.result.as_str().unwrap_or_default().to_owned();
        Ok(serde_json::json!({
            "id": id, "blobId": id, "size": size, "sha256": sha256, "index": done.index,
        }))
    }
}

/// The plaintext of file `id` of `app`, taken out as a member does (`POST /apps/{app}/export/{id}`).
#[allow(async_fn_in_trait, reason = "a test helper, awaited in place")]
pub trait ExportFile {
    async fn export_file(&self, app: &str, id: &str) -> calimero_client::Result<Vec<u8>>;
}

impl ExportFile for Client {
    async fn export_file(&self, app: &str, id: &str) -> calimero_client::Result<Vec<u8>> {
        let mut out = Vec::new();
        let _done = self.export_ref(app, id, &mut out).await?;
        Ok(out)
    }
}

/// A generated route's typed answer as the JSON the node sent, for tests that
/// assert on the wire shape: the answer's types keep every field the node sent
/// (named, or in `extra`), so nothing is lost on the way back.
pub fn wire<T: serde::Serialize>(answer: T) -> serde_json::Value {
    // SAFETY: the generated answer types serialize to JSON objects; nothing
    // in them (maps keyed by strings, plain values) can fail to serialize.
    serde_json::to_value(answer).expect("a generated answer is JSON")
}

/// A generated route's typed request, written as the JSON a test sends. It
/// must say all of it: a key the type would drop changes the request, so it
/// panics rather than send less than the test wrote.
pub fn typed<T: serde::Serialize + serde::de::DeserializeOwned>(body: serde_json::Value) -> T {
    let typed: T = serde_json::from_value(body.clone())
        .unwrap_or_else(|e| panic!("not the route's request type: {e}: {body}"));
    let sent = serde_json::to_value(&typed).ok();
    assert_eq!(
        sent.as_ref(),
        Some(&body),
        "the request type drops part of {body}"
    );
    typed
}

#[test]
fn a_free_port_is_below_the_range_the_os_gives_outgoing_connections() {
    for _ in 0..50 {
        let port = crate::harness::free_port();
        assert!(
            (crate::harness::PORTS_FROM..32_768).contains(&port),
            "{port}"
        );
        assert!(std::net::TcpListener::bind(("127.0.0.1", port)).is_ok());
    }
}

// A cluster's later nodes bind their ports seconds after `free_port` chose them, and a
// node that restarts frees its port for a while: a port handed out stays handed out.
// (`restore::each_node_of_a_cluster_founded_again_holds_the_founders_state` lost node 2's
// port to another test this way: `Address already in use`.)
#[test]
fn a_process_never_hands_out_one_port_twice() {
    let ports: Vec<u16> = (0..500)
        .map(|_| crate::harness::free_port_in(Some(3)))
        .collect();
    let distinct: std::collections::BTreeSet<u16> = ports.iter().copied().collect();
    assert_eq!(distinct.len(), ports.len(), "a port was handed out twice");
}

// nextest runs each test in a process of its own, numbered by its slot: two slots never
// choose among the same ports, so no other test's process can take one meanwhile.
#[test]
fn two_tests_running_at_once_choose_among_different_ports() {
    use crate::harness::{free_port_in, ports_of, PORTS_FROM};
    for slot in 0..20 {
        let ports = ports_of(Some(slot));
        assert!(
            PORTS_FROM <= ports.start && ports.end <= 32_768,
            "{slot}: {ports:?}"
        );
        for other in 0..slot {
            let theirs = ports_of(Some(other));
            assert!(
                ports.end <= theirs.start || theirs.end <= ports.start,
                "{slot} and {other}"
            );
        }
        for _ in 0..10 {
            let port = free_port_in(Some(slot));
            assert!(
                ports.contains(&port),
                "slot {slot} was handed {port}, outside {ports:?}"
            );
        }
    }
}

/// The node's refusal as `(status, code)`.
pub fn code(e: &calimero_client::Error) -> (u16, String) {
    match e {
        calimero_client::Error::Api { status, code, .. } => (*status, code.clone()),
        other => panic!("{other:?}"),
    }
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    hex::encode(calimero_identity::sha256(bytes))
}

/// The `len` bytes `putFile(len, seed)` writes: splitmix64 words, little endian.
pub fn stream(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out.truncate(len);
    out
}

/// The call units in `app`'s usage book, as its `owner` reads them, and the nodes' counters
/// summed by kind.
pub async fn call_units(c: &Cluster, owner: &Client, app: &str) -> (u64, BTreeMap<String, u64>) {
    let usage = owner.apps().usage(app).await.map(wire).unwrap();
    let days = usage["days"].as_array().unwrap().iter();
    let units = days
        .chain([&usage["today"]])
        .filter_map(|d| d["callUnits"].as_str())
        .map(|n| n.parse::<u64>().unwrap())
        .sum();
    let mut kinds = BTreeMap::new();
    for i in (0..c.nodes.len()).filter(|i| c.nodes[*i].is_some()) {
        let ops = c.client(i);
        ops.use_api_key("ops-secret").await;
        let text = ops.ops().metrics().await.unwrap();
        let ours = text.lines().filter(|l| {
            l.starts_with("calimero_app_call_units_total{") && l.contains(&format!("app=\"{app}\""))
        });
        for line in ours {
            let kind = line.split("kind=\"").nth(1).unwrap();
            let kind = kind.split('"').next().unwrap().to_owned();
            let n: u64 = line.rsplit(' ').next().unwrap().parse().unwrap();
            *kinds.entry(kind).or_default() += n;
        }
    }
    (units, kinds)
}

/// Reads the rest of `resp`: its bytes and whether the body ended without an error.
pub async fn drain(mut resp: reqwest::Response) -> (usize, bool) {
    let mut bytes = 0;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => bytes += chunk.len(),
            Ok(None) => return (bytes, true),
            Err(_) => return (bytes, false),
        }
    }
}

/// The record of an upgrade of `app` to `version` of its package by its owner, whose passkey `pk`
/// is, with a restore point without a file: logged, it runs nothing on the app's group.
pub fn upgrade_only_recorded(
    node: &calimero_node::node::Node,
    app: &str,
    version: &str,
    pk: &mut SoftAuthenticator,
) -> calimero_node::system::SystemCmd {
    let record = node.sys(|s| s.apps.records[app].clone());
    let mut to = record.release.unwrap();
    to.version = version.to_owned();
    let (bundle, compute_bundle) = node.sys(|s| {
        let v = &s.packages.records[&to.package].versions[version];
        (v.app_parts()[""].clone(), v.compute.get("").cloned())
    });
    let args = serde_json::json!({ "bundle": bundle });
    let statement = calimero_node::proof::Statement::new(app, "__upgrade", &args);
    let consent = calimero_node::proof::Consent {
        assertion: pk.assert(&statement.challenge().unwrap()),
        statement,
        at: 0,
    };
    calimero_node::system::SystemCmd::UpgradeApp {
        app_id: app.to_owned(),
        bundle,
        compute_bundle,
        by_operator: false,
        actor: record.owner,
        at: calimero_node::types::now_secs(),
        run: None,
        consent: serde_json::to_value(consent).unwrap(),
        release: Some(to),
        class: None,
        auto: false,
        restore_point: Some(calimero_node::types::TakenRestorePoint::default()),
        group: None,
    }
}

/// `who`'s upgrade run `run` of `org`, once it finished.
pub async fn finished_run(who: &Client, org: &str, run: &str) -> serde_json::Value {
    crate::harness::poll::eventually(RUN_FINISHES, &format!("run {run} finished"), || async {
        let r = who
            .orgs()
            .upgrade_status(org, run, None, None)
            .await
            .map(wire)
            .unwrap();
        if r["finished"] == serde_json::json!(true) {
            Ok(r)
        } else {
            Err(r)
        }
    })
    .await
}

/// Sets the cluster's `maxAppsPerAccount` to `cap`, as its operator.
pub async fn set_app_cap(ops: &Client, cap: u32) {
    let mut quotas = ops.ops().quotas_get().await.map(wire).unwrap();
    quotas["maxAppsPerAccount"] = serde_json::json!(cap);
    let _ok = ops
        .ops()
        .quotas_set(typed(quotas), Some(&operator_sign))
        .await
        .unwrap();
}

/// The apps of an upgrade run's page that have `status` (`pending`, `done` or `failed`).
pub fn run_apps(run: &serde_json::Value, status: &str) -> Vec<serde_json::Value> {
    run["items"]
        .as_array()
        .unwrap_or_else(|| panic!("no items: {run}"))
        .iter()
        .filter(|i| i["status"] == status)
        .map(|i| i["app"].clone())
        .collect()
}

/// The `error` of `app` in an upgrade run's page.
pub fn run_error(run: &serde_json::Value, app: &str) -> serde_json::Value {
    run["items"]
        .as_array()
        .and_then(|items| items.iter().find(|i| i["app"] == app))
        .map_or(serde_json::Value::Null, |i| i["error"].clone())
}

/// Cut `g`'s log on its node through `index`, so a replica behind it needs a snapshot.
pub async fn cut_log<M: calimero_log::Machine>(g: &calimero_log::Group<M>, index: u64) {
    assert!(g.wait_applied(index, Duration::from_secs(10)).await);
    let within = Duration::from_secs(30);
    g.snapshot_through(index, within).await.unwrap();
    g.purge_log_through(index, within).await.unwrap();
}

/// Reads the state of `g`, which holds up an install as it begins to take that state's place, until
/// the answer is called.
pub fn read_until_told(
    g: std::sync::Arc<calimero_log::Group<calimero_node::app::AppMachine>>,
) -> impl FnOnce() {
    let (end, ended) = std::sync::mpsc::channel::<()>();
    let (reads, reading) = std::sync::mpsc::channel();
    let reader = std::thread::spawn(move || {
        g.read_local(|_, _| {
            reads.send(()).unwrap();
            let _dropped = ended.recv();
        });
    });
    reading.recv().unwrap();
    move || {
        drop(end);
        reader.join().unwrap();
    }
}

/// `client`, using the API key `body` asks for, which `person` approves with `pk`.
pub async fn with_key(
    client: Client,
    person: &Client,
    pk: &mut SoftAuthenticator,
    body: serde_json::Value,
) -> Client {
    let made = person.auth().apikey_create(typed(body), Some(pk)).await;
    client.use_api_key(&made.unwrap().key).await;
    client
}
