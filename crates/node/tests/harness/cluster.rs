//! The in-process cluster the node's tests and the cluster throughput bench
//! share: `n` nodes on loopback ports, mock attestation, sealed channels, the
//! kv fixture (`apps/fixture-kv`, a `calimero:app` component).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::attest::Mode;
use calimero_node::{run, Config, Running};
use tokio::time::Instant;

#[path = "eventually.rs"]
pub mod poll;

pub const ORIGIN: &str = "http://localhost:3000";
pub const FORMS_WITHIN: Duration = Duration::from_secs(25); // from the first start; CI stops at 30 s
pub const PORTS_FROM: u16 = 12_000; // first port `free_port` hands out
const PORTS_SPAN: u16 = 20_000; // how many ports it chooses among, ending below 32768

/// Starts one of a new cluster's nodes. A node waits here for the cluster key, so this
/// shares the deadline of [`formed`].
pub async fn start_by<'a>(
    deadline: Instant,
    config: Config,
    up: impl Iterator<Item = &'a Running>,
) -> eyre::Result<Running> {
    let id = config.node_id;
    tokio::time::timeout_at(deadline, run(config))
        .await
        .unwrap_or_else(|_| {
            let up = seen(up);
            panic!("cluster did not form within {FORMS_WITHIN:?}: node {id} did not start; started: {up:?}")
        })
}

/// Waits for the system group to elect and every node to know all `n`, or panics with what
/// each one sees.
pub async fn formed<'a>(
    deadline: Instant,
    nodes: impl Iterator<Item = &'a Running> + Clone,
    n: usize,
) {
    while !nodes
        .clone()
        .all(|r| r.node.sys(|s| s.fleet.nodes.len() == n))
    {
        if Instant::now() >= deadline {
            let seen = seen(nodes);
            panic!("cluster did not form within {FORMS_WITHIN:?}: {seen:?}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn seen<'a>(nodes: impl Iterator<Item = &'a Running>) -> Vec<String> {
    nodes
        .map(|r| {
            let st = r.node.system.status();
            let nodes = r.node.sys(|s| s.fleet.nodes.len());
            format!("nodes {nodes}, term {}, leader {:?}", st.term, st.leader)
        })
        .collect()
}

/// The kv fixture (`apps/fixture-kv`: `set`, `get`, `entries`, `remove`, ...) as a
/// component, built on first use and cached by source hash under
/// `target/app-components`, as `tests/it/common.rs` builds its fixtures.
pub fn kv_wasm() -> Vec<u8> {
    fixture("apps/fixture-kv")
}

/// The component at `dir` (relative to the repository root), built and cached.
pub fn fixture(dir: &str) -> Vec<u8> {
    // Tests run in parallel threads of one process; two builds of the same crate into
    // one target directory race, so builds are serialized.
    static BUILDING: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _one_at_a_time = BUILDING
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    calimero_app_build::build_bytes_in_repo_cache(Path::new(dir))
        .unwrap_or_else(|e| panic!("build {dir}: {e}"))
        .app
}

/// The operator key test clusters start with (`Config::operator_key`).
pub const OPERATOR_SEED: [u8; 32] = [9; 32];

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

/// A port nothing is bound to, from below the range the OS gives outgoing connections
/// (Linux starts it at 32768, macOS at 49152), that no other test running at the same
/// time is handed. A port handed out here may stay unbound for seconds (a cluster's
/// later nodes start after its first has seeded), or be freed by a node that restarts on
/// it, so being unbound now is not enough:
///
/// - nextest runs each test in its own process and numbers the tests running at once
///   (`NEXTEST_TEST_GLOBAL_SLOT`, the lowest number no running test holds); each slot
///   takes its ports from a block of `PORTS_PER_SLOT` of its own, so two processes never
///   choose the same port;
/// - one process never hands the same port out twice (`cargo test` runs a binary's
///   tests as threads of one process, and one test restarts a node on its port while
///   asking for more).
pub fn free_port() -> u16 {
    let slot = std::env::var("NEXTEST_TEST_GLOBAL_SLOT")
        .ok()
        .and_then(|s| s.parse::<u64>().ok());
    free_port_in(slot)
}

/// How many ports each of nextest's slots chooses among: a test starts at most a few
/// clusters, of up to a dozen nodes.
const PORTS_PER_SLOT: u16 = 1_000;

/// The ports nextest's `slot` chooses among (`None`: the whole range, for `cargo test`).
/// Slots below `PORTS_SPAN / PORTS_PER_SLOT` (20) never share one.
pub fn ports_of(slot: Option<u64>) -> std::ops::Range<u16> {
    let (from, span) = slot.map_or((PORTS_FROM, PORTS_SPAN), |slot| {
        let blocks = u64::from(PORTS_SPAN / PORTS_PER_SLOT);
        let block = u16::try_from(slot % blocks).expect("fewer blocks than u16::MAX");
        (PORTS_FROM + block * PORTS_PER_SLOT, PORTS_PER_SLOT)
    });
    from..from + span
}

/// [`free_port`] for nextest's `slot`, from [`ports_of`] it.
pub fn free_port_in(slot: Option<u64>) -> u16 {
    static HANDED_OUT: std::sync::Mutex<std::collections::BTreeSet<u16>> =
        std::sync::Mutex::new(std::collections::BTreeSet::new());
    let ports = ports_of(slot);
    let (from, span) = (ports.start, ports.end - ports.start);
    let mut handed_out = HANDED_OUT.lock().unwrap_or_else(|e| e.into_inner());
    let start = u16::from_le_bytes(calimero_identity::random::<2>()) % span;
    let port = (0..span)
        .map(|i| from + (start + i) % span)
        .find(|port| {
            !handed_out.contains(port) && std::net::TcpListener::bind(("127.0.0.1", *port)).is_ok()
        })
        .expect("a free port below the OS's outgoing range");
    handed_out.insert(port);
    port
}

/// Node `id`'s configuration in a test cluster of `peers`, stored in `dir`.
pub fn node_config(id: u64, peers: &BTreeMap<u64, String>, dir: &std::path::Path) -> Config {
    let url = peers[&id].clone();
    let port = url::Url::parse(&url).unwrap().port().unwrap();
    Config {
        node_id: id,
        public_url: url,
        listen: format!("127.0.0.1:{port}").parse().unwrap(),
        data_dir: dir.to_owned(),
        peers: peers.clone(),
        bootstrap: id == 1,
        cluster: "test".into(),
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
        backup_dir: Some(dir.join("backups")),
        backup_upload_state: None,
        backup_upload_url: None,
        recovery_dir: Some(dir.join("recovery")),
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
        // Every refresh exchanges its token in the log, as the tests of
        // rotation and reuse expect; `tests/it/refresh.rs` runs the production
        // `api::REFRESH_ROTATE_AFTER`.
        refresh_rotate_after: Duration::ZERO,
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
        allow_unsigned_bundles: true,
        allow_package_uploads: true,
        app_logs: false,
        outbound: None,
        governance: Default::default(),
        apps_domain: None,
        origin_dns: None,
        attestation_verifier_url: None,
        operator_key: Some(operator_public()),
    }
}

/// Numbers the clusters this process starts (`Cluster::name`).
static NEXT_CLUSTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// A cluster name of its own in this process and run (`test-{pid}-{n}`). The
/// peer secret is derived from it, so a node of another test's cluster that a
/// reused port leads to refuses this one's Raft messages instead of applying
/// them. Every test that starts nodes names their cluster with it.
pub fn cluster_name() -> String {
    format!(
        "test-{}-{}",
        std::process::id(),
        NEXT_CLUSTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    )
}

/// The environment variable that starts every [`Cluster`] sparse: set (to anything but
/// empty or `0`), `Cluster::start(n)` starts `n` nodes that hold no copy of any organization
/// and [`SPARSE_HOLDERS`] more that hold them all. CI runs the cluster tests this way too
/// (`ci-checks.yml`, "Cluster tests on nodes without a copy").
pub const SPARSE_ENV: &str = "CALIMERO_TEST_SPARSE";

/// The nodes a sparse cluster adds after the ones a test asked for: an organization's tenant
/// group votes on [`calimero_node`]'s three placed voters, and an app has three replicas, so
/// three nodes hold every organization and app.
pub const SPARSE_HOLDERS: usize = 3;

/// Waits until every session group has a leader on one of `nodes`: a sign-in or refresh
/// routed to a group still electing would wait out its election.
pub async fn session_groups_led(nodes: &[&Running]) {
    poll::eventually(poll::EVENTUALLY, "every session group has a leader", || {
        let led: Vec<u64> = nodes
            .iter()
            .flat_map(|r| r.node.session_leads())
            .filter_map(|(g, leads)| leads.then_some(g))
            .collect();
        let missing: Vec<u64> = calimero_node::node::Node::session_group_ids()
            .into_iter()
            .filter(|g| !led.contains(g))
            .collect();
        std::future::ready(if missing.is_empty() {
            Ok(())
        } else {
            Err(missing)
        })
    })
    .await;
}

/// Whether root, as `node` applied it, has every session and tenant group the node hosts as formed
/// and with its voters. Each group's leader records both after the group has a leader, and after
/// the request that made it is answered: until then root's log grows by itself
/// ([Removing nodes](https://calimero-network.github.io/core/protocol/replication/#removing-nodes),
/// "Recorded on root").
pub fn root_records_groups(node: &calimero_node::node::Node) -> bool {
    use calimero_node::system::shard::session_group;
    let sessions = node.session_voters().into_iter();
    let sessions = sessions.map(|(k, voters)| (session_group(k), Some(voters)));
    let tenants = node.sys(|s| s.tenant_groups.clone());
    let tenants = tenants
        .iter()
        .map(|(org, g)| (*g, node.tenant_voters(org.as_str())));
    let groups: Vec<(u64, Option<Vec<u64>>)> = sessions.chain(tenants).collect();
    !groups.is_empty()
        && groups.iter().all(|(g, voters)| {
            node.sys(|s| {
                s.formed_groups.contains(g)
                    && voters.is_some()
                    && s.group_voters.get(g) == voters.as_ref()
            })
        })
}

/// Whether this process starts its clusters sparse ([`SPARSE_ENV`]).
pub fn sparse() -> bool {
    std::env::var(SPARSE_ENV).is_ok_and(|v| !v.is_empty() && v != "0")
}

/// `n` nodes started in this process, each in its own temp dir.
///
/// Started sparse ([`SPARSE_ENV`]), the cluster has [`SPARSE_HOLDERS`] nodes more than `n`,
/// at indexes `n..`: placement never picks nodes `0..n` (`testing::never_place`), so no
/// tenant group votes on them and no app is placed on them, and a test's client, which talks
/// to one of those, reaches a node that holds no copy of the organization or app it names. A
/// route that judges such an organization there instead of relaying it to a holder fails the
/// test, and as the cluster drops it asserts that no node counted a fresh read without a copy
/// (`calimero_org_fresh_reads_without_copy_total`,
/// [reads](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/reads.mdx)).
pub struct Cluster {
    /// The cluster's name, its own in this process and run: the peer secret
    /// is derived from it, so a node of another test's cluster that a reused
    /// port leads to refuses this one's Raft messages instead of applying them.
    pub name: String,
    pub nodes: Vec<Option<Running>>,
    pub urls: Vec<String>,
    pub _dirs: Vec<tempfile::TempDir>,
    /// The nodes the test asked for, which hold no copy when the cluster is sparse; `None` in
    /// a cluster started as usual.
    pub sparse: Option<usize>,
}

impl Cluster {
    /// Wait until every node hosts every session group and each group has exactly one leader.
    /// `Cluster::start` waits for root alone; a session group may still be forming or electing.
    /// A test that holds the applies of the groups a node does not lead must take that set once
    /// leadership has settled: a group without a leader yet reads as one the node does not lead,
    /// and when the node then wins its election it leads a group whose applies it holds, so every
    /// write routed there waits out `SYSTEM_WRITE_TIMEOUT`.
    /// Spec: <https://calimero-network.github.io/core/protocol/sessions-and-authority/>
    pub async fn session_groups_led(&self) {
        use calimero_node::system::shard::SESSION_SHARDS;
        poll::until(
            poll::EVENTUALLY,
            "every session group is hosted everywhere and has one leader",
            || {
                let leads: Vec<_> = self
                    .nodes
                    .iter()
                    .flatten()
                    .map(|r| r.node.session_leads())
                    .collect();
                let hosted = leads.iter().all(|l| l.len() == SESSION_SHARDS as usize);
                let led_once = leads[0].iter().all(|(g, _)| {
                    leads
                        .iter()
                        .filter(|l| l.iter().any(|(h, lead)| h == g && *lead))
                        .count()
                        == 1
                });
                hosted && led_once
            },
        )
        .await;
    }

    pub async fn start(n: u64) -> Self {
        Self::start_with(n, |_| {}).await
    }

    pub async fn start_with(n: u64, configure: impl Fn(&mut Config)) -> Self {
        if sparse() {
            Self::start_sparse_with(n, configure).await
        } else {
            Self::start_dense_with(n, configure).await
        }
    }

    /// [`Self::start_with`] with every node meant to hold every organization, sparse or not:
    /// for a test about which nodes hold what (placement, replica moves, a group's quorum),
    /// which names the nodes it stops or asks by index. Say why at the call.
    pub async fn start_dense_with(n: u64, configure: impl Fn(&mut Config)) -> Self {
        Self::start_unled_with(n, configure).await.led().await
    }

    /// [`Self::start_dense_with`] without the wait for its session groups' leaders: for a test
    /// that keeps those groups from having one.
    pub async fn start_unled_with(n: u64, configure: impl Fn(&mut Config)) -> Self {
        Self::start_on(n, None, configure).await
    }

    async fn led(self) -> Self {
        session_groups_led(&self.nodes.iter().flatten().collect::<Vec<_>>()).await;
        self
    }

    /// [`Self::start_dense_with`] with no change to the nodes' configuration.
    pub async fn start_dense(n: u64) -> Self {
        Self::start_dense_with(n, |_| {}).await
    }

    /// `n` nodes that hold no copy of any organization and [`SPARSE_HOLDERS`] that hold them
    /// all (see [`Cluster`]).
    pub async fn start_sparse_with(n: u64, configure: impl Fn(&mut Config)) -> Self {
        let started = Self::start_on(n + SPARSE_HOLDERS as u64, Some(n as usize), configure);
        started.await.led().await
    }

    async fn start_on(n: u64, sparse: Option<usize>, configure: impl Fn(&mut Config)) -> Self {
        let deadline = Instant::now() + FORMS_WITHIN;
        // `free_port` hands the port back before a node binds it, so another
        // test can take it meanwhile: a cluster that loses that race starts
        // again on other ports.
        let mut attempt = 0;
        let (name, nodes, urls, dirs) = loop {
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
            let mut name = cluster_name();
            if let Some(unplaced) = sparse {
                let ids: Vec<u64> = (1..=unplaced as u64).collect();
                calimero_node::testing::never_place(&name, &ids);
            }
            let mut nodes: Vec<Option<Running>> = Vec::new();
            let mut dirs = Vec::new();
            let mut failed = None;
            for i in 0..ports.len() {
                let dir = tempfile::tempdir().unwrap();
                let mut config = node_config(i as u64 + 1, &peers, dir.path());
                config.cluster.clone_from(&name);
                configure(&mut config);
                // A cluster founded again has its earlier name, which a node that starts later needs.
                name.clone_from(&config.cluster);
                match start_by(deadline, config, nodes.iter().flatten()).await {
                    Ok(r) => nodes.push(Some(r)),
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                }
                dirs.push(dir);
            }
            match failed {
                None => break (name, nodes, urls, dirs),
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
            name,
            nodes,
            urls,
            _dirs: dirs,
            sparse,
        };
        formed(deadline, c.nodes.iter().flatten(), n as usize).await;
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

    /// Panics if a node of this sparse cluster judged an organization it holds no copy of
    /// (`Node::fresh_without_copy`), or if one placement keeps out votes in an organization's
    /// group. A cluster started as usual passes.
    pub fn assert_relayed(&self) {
        let Some(unplaced) = self.sparse else {
            return;
        };
        let counted: Vec<(u64, u64)> = self
            .nodes
            .iter()
            .flatten()
            .map(|r| (r.node.config.node_id, r.node.fresh_without_copy()))
            .filter(|(_, n)| *n > 0)
            .collect();
        assert!(
            counted.is_empty(),
            "fresh reads of an organization on a node without a copy (node, count): {counted:?}; \
             a route naming it judged it there instead of relaying it to a holder"
        );
        let Some(r) = self.nodes.iter().flatten().next() else {
            return;
        };
        let voting: Vec<(String, Vec<u64>)> = r.node.sys(|s| {
            s.tenant_groups
                .iter()
                .filter_map(|(org, g)| Some((org.to_string(), s.group_voters.get(g)?.clone())))
                .filter(|(_, v)| v.iter().any(|id| *id <= unplaced as u64))
                .collect()
        });
        assert!(
            voting.is_empty(),
            "organizations' groups vote on nodes placement keeps out: {voting:?}"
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

impl Drop for Cluster {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            self.assert_relayed();
        }
    }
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

/// Append a forged system command (written as JSON, logged as the node logs one, never
/// judged by the API) to the
/// log of the shard it routes to (`Node::write_routed`): on whichever node
/// leads that shard, as a node that skipped every check would. Its output, or
/// the refusal `apply` answered.
pub async fn append_routed(
    c: &Cluster,
    cmd: &serde_json::Value,
) -> Result<serde_json::Value, String> {
    let bytes = calimero_node::stored::entry(cmd).unwrap();
    for _ in 0..100 {
        for r in c.nodes.iter().flatten() {
            if let Ok((_index, out)) = r.node.write_routed(bytes.clone()).await {
                return calimero_node::system::output(&out).map_err(|e| e.to_string());
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("no node leads the command's shard");
}
