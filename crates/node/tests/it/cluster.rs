//! A three-node cluster in one process, driven only through the client, over
//! sealed channels, with the kv fixture component (the cluster itself is in
//! `harness/cluster.rs`, shared with `benches/cluster_throughput.rs`).

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use calimero_client::types::{AppCreateRequest, OrgRole, TeamJoin, ViewsRequestConsistency};
use calimero_client::{Client, Error, Policy, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::run;
use futures_util::StreamExt;
use serde_json::{json, Value};

use crate::harness;

use harness::{free_port, home_org, kv_wasm, node_config, signed_up, typed, wire, Cluster, ORIGIN};
use reqwest::Method;

mod apps;
mod attestation;
mod calls;
mod cluster_key;
mod cluster_version;
mod differences;
mod founding;
mod frontends;
mod governance;
mod leads;
mod membership;
mod metrics;
mod ops;
mod orgs;
mod packages;
mod placement;
mod presence;
mod private_releases;
mod proof;
mod raft;
mod release_approvals;
mod removal;
mod sessions;
mod system_group;
mod upgrades;

const EVENTUALLY_DEADLINE: Duration = Duration::from_secs(60); // sized for a loaded CI runner

/// A node started and registered that may still wait for the cluster key.
struct Starting {
    id: u64,
    url: String,
    dir: tempfile::TempDir,
    running: tokio::task::JoinHandle<eyre::Result<calimero_node::Running>>,
}

impl Cluster {
    /// Start one more node, not a founder: it knows the cluster's addresses
    /// but joins only once the operator registers it (`/ops/nodes`).
    pub(crate) async fn join(&mut self) -> usize {
        self.join_with(|_| {}).await
    }

    /// [`Self::join`], the node's configuration changed by `configure`. As in a
    /// deployment, the node starts first: on an empty data directory it waits
    /// for the cluster key, serving `/health`, until the operator registers it
    /// (`/ops/nodes`, no zone yet) and a peer delivers the key to its address.
    async fn join_with(&mut self, configure: impl Fn(&mut calimero_node::Config)) -> usize {
        self.join_many_with(1, configure).await[0]
    }

    /// [`Self::join_with`] for `n` nodes at once: all start, then the operator registers each,
    /// and each takes the key and joins while the others do, as a release's new nodes come up
    /// together. Answers their indexes, in the order of their ids.
    async fn join_many_with(
        &mut self,
        n: usize,
        configure: impl Fn(&mut calimero_node::Config),
    ) -> Vec<usize> {
        let starting = self.start_registered(n, configure).await;
        self.joined(starting).await
    }

    /// The first half of a join: `n` nodes started and registered, each still asking for the
    /// cluster key. [`Self::joined`] waits for them.
    async fn start_registered(
        &mut self,
        n: usize,
        configure: impl Fn(&mut calimero_node::Config),
    ) -> Vec<Starting> {
        let first = self.urls.len();
        for _ in 0..n {
            self.urls.push(format!("http://127.0.0.1:{}/", free_port()));
        }
        let peers: BTreeMap<u64, String> = self
            .urls
            .iter()
            .enumerate()
            .map(|(i, u)| (i as u64 + 1, u.clone()))
            .collect();
        let mut starting = Vec::new();
        for i in first..first + n {
            let id = i as u64 + 1;
            let url = self.urls[i].clone();
            let dir = tempfile::tempdir().unwrap();
            let mut config = node_config(id, &peers, dir.path());
            config.cluster.clone_from(&self.name);
            config.bootstrap = false;
            configure(&mut config);
            starting.push(Starting {
                id,
                url,
                dir,
                running: tokio::spawn(run(config)),
            });
        }
        let at = self.nodes.iter().position(Option::is_some).unwrap();
        for Starting { id, url, .. } in &starting {
            let mut waiting = Value::Null;
            for _ in 0..100 {
                if let Ok(r) = reqwest::get(format!("{url}health")).await {
                    waiting = r.json().await.unwrap_or_default();
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(waiting["waiting"].is_string(), "{waiting}");
            let _ = ops_at(self, at)
                .await
                .ops()
                .register_node(
                    *id,
                    url,
                    Some(""),
                    None,
                    None,
                    Some(&harness::operator_sign),
                )
                .await
                .map(wire)
                .unwrap();
        }
        starting
    }

    /// Wait for the nodes of [`Self::start_registered`] to take the key and run; answers their
    /// indexes.
    async fn joined(&mut self, starting: Vec<Starting>) -> Vec<usize> {
        let mut joined = Vec::new();
        for Starting { dir, running, .. } in starting {
            self.nodes.push(Some(running.await.unwrap().unwrap()));
            self._dirs.push(dir);
            joined.push(self.nodes.len() - 1);
        }
        joined
    }

    /// Stop node `i` as a crash does: its groups first, so it hands no lead on.
    pub async fn crash(&mut self, i: usize) {
        self.nodes[i].as_ref().unwrap().node.engine.shutdown().await;
        self.stop(i).await;
    }

    /// Stop node `i` and start it again on its data directory, as a restart
    /// (or a rolling upgrade of its binary) does.
    pub(crate) async fn restart(&mut self, i: usize) {
        self.stop(i).await;
        self.start_again(i).await;
    }

    /// Start stopped node `i` again on its data directory.
    async fn start_again(&mut self, i: usize) {
        let peers: BTreeMap<u64, String> = self
            .urls
            .iter()
            .enumerate()
            .map(|(i, u)| (i as u64 + 1, u.clone()))
            .collect();
        let mut config = node_config(i as u64 + 1, &peers, self._dirs[i].path());
        config.cluster.clone_from(&self.name);
        self.start_again_as(i, config).await;
    }

    /// Start stopped node `i` again with `config`.
    pub(crate) async fn start_again_as(&mut self, i: usize, mut config: calimero_node::Config) {
        config.bootstrap = false;
        // The stopped node's tasks may hold its store for a moment, longer on a loaded runner
        // or a sparse cluster's six nodes.
        let mut last = None;
        for _ in 0..100 {
            match run(config.clone()).await {
                Ok(r) => {
                    self.nodes[i] = Some(r);
                    return;
                }
                Err(e) => last = Some(e),
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("node {} did not restart: {last:?}", i + 1);
    }
}

/// `session` without its refresh token: a client holding it cannot refresh,
/// so what it is answered is what the node judged of the session itself.
fn without_refresh(session: calimero_client::Session) -> calimero_client::Session {
    calimero_client::Session {
        refresh_token: String::new(),
        ..session
    }
}

/// Sends `set key=value` through `cl` until it commits, a node answers 401,
/// or about 10 s pass (an election, a forward to a stopped node).
async fn set_through(cl: &Client, app: &str, key: &str, value: &str) -> Result<(), String> {
    let mut wrote = Err(String::new());
    for _ in 0..100 {
        wrote = cl
            .apps()
            .call(
                app,
                "set",
                Some(json!({ "key": key, "value": value })),
                None,
                None,
                None,
            )
            .await
            .map(|_| ())
            .map_err(|e| e.to_string());
        match &wrote {
            Ok(()) => break,
            Err(e) if e.starts_with("401") => break,
            Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
    wrote
}

async fn deploy(cl: &Client, name: &str, wasm: Vec<u8>, options: Value) -> (String, String) {
    let bundle = cl
        .packages()
        .bundle_put(wasm)
        .await
        .map(|b| b.hash)
        .unwrap();
    let created = cl
        .apps()
        .create(AppCreateRequest {
            name: Some(name.to_owned()),
            bundle: Some(bundle),
            ..typed(options)
        })
        .await
        .unwrap();
    // The context id is derived from the app id (the API accepts either).
    let ctx = hex::encode(calimero_identity::sha256(created.app_id.as_bytes()));
    (created.app_id, ctx)
}

/// Poll a strong view until `done` holds (follow-ups run after their entry).
async fn eventually(
    cl: &Client,
    app: &str,
    method: &str,
    args: Value,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let (args, done) = (&args, &done);
    harness::poll::eventually(EVENTUALLY_DEADLINE, method, move || async move {
        match cl
            .apps()
            .view(
                app,
                method,
                Some(args.clone()),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
        {
            Ok(v) if done(&v.result) => Ok(v.result),
            Ok(v) => Err(format!("last answer {}", v.result)),
            Err(e) => Err(format!("last error {e}")),
        }
    })
    .await
}

/// A signed single-service `.mpk`, the shape `meroctl app pack` signs.
pub(crate) fn mpk(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
) -> Vec<u8> {
    mpk_declaring(package, version, wasm, key, &[])
}

/// [`mpk`] whose manifest declares `outbound` URL prefixes.
fn mpk_declaring(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
) -> Vec<u8> {
    mpk_full(package, version, wasm, key, outbound, &[], None)
}

/// [`mpk`] declaring `outbound` and shipping `frontend` files (paths under
/// `frontend/`, the first is the entry).
fn mpk_full(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
    frontend: &[(&str, &[u8])],
    upgrades: Option<calimero_bundle::UpgradeAuthority>,
) -> Vec<u8> {
    mpk_edited(package, version, wasm, key, outbound, frontend, |m| {
        m.upgrades = upgrades;
    })
}

/// [`mpk_full`] with its manifest changed by `edit` before it is signed.
fn mpk_edited(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    outbound: &[&str],
    frontend: &[(&str, &[u8])],
    edit: impl FnOnce(&mut calimero_bundle::BundleManifest),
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
        min_runtime_version: "0.1.0".to_owned(),
        metadata: None,
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: Some(artifact("app.wasm", wasm)),
        abi: None,
        compute: None,
        links: None,
        frontend: (!frontend.is_empty()).then(|| calimero_bundle::BundleFrontend {
            entry: frontend[0].0.to_owned(),
            files: frontend.iter().map(|(p, b)| artifact(p, b)).collect(),
            connect: Vec::new(),
            embed: Vec::new(),
        }),
        frontend_aliases: Vec::new(),
        upgrades: None,
        instance_org: None,
        guests: None,
        files: None,
        bytes: None,
        visitors: None,
        lineage: None,
        outbound: outbound.iter().map(|u| (*u).to_owned()).collect(),
        secrets: None,
        uses: None,
        services: None,
        recipes: Vec::new(),
        signature: None,
    };
    edit(&mut manifest);
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, key).unwrap();
    let mut entries = vec![
        (
            "manifest.json".to_owned(),
            serde_json::to_vec(&manifest).unwrap(),
        ),
        ("app.wasm".to_owned(), wasm.to_vec()),
    ];
    entries.extend(frontend.iter().map(|(p, b)| ((*p).to_owned(), b.to_vec())));
    let refs: Vec<(&str, Vec<u8>)> = entries
        .iter()
        .map(|(p, b)| (p.as_str(), b.clone()))
        .collect();
    pack(&refs)
}

fn pack(entries: &[(&str, Vec<u8>)]) -> Vec<u8> {
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        tar.append_data(&mut header, name, bytes.as_slice())
            .unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// `wasm` with a custom section named `tag`: another module that runs the same.
fn variant(wasm: &[u8], tag: &str) -> Vec<u8> {
    let mut out = wasm.to_vec();
    let body_len = 1 + tag.len();
    out.push(0);
    out.push(u8::try_from(body_len).unwrap());
    out.push(u8::try_from(tag.len()).unwrap());
    out.extend_from_slice(tag.as_bytes());
    out
}

/// A registry serving `{base}/artifacts/{package}/{version}/{package}-{version}.mpk`,
/// counting what it is asked for.
#[derive(Clone, Default)]
struct FakeRegistry {
    files: std::sync::Arc<std::sync::Mutex<BTreeMap<String, Vec<u8>>>>,
    hits: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
}

impl FakeRegistry {
    fn publish(&self, package: &str, version: &str, mpk: Vec<u8>) {
        let _prev = self
            .files
            .lock()
            .unwrap()
            .insert(format!("{package}@{version}"), mpk);
    }

    fn hits(&self, release: &str) -> usize {
        self.hits
            .lock()
            .unwrap()
            .iter()
            .filter(|h| *h == release)
            .count()
    }

    async fn serve(&self) -> String {
        use axum::extract::Path;
        use axum::http::StatusCode;
        use axum::response::IntoResponse;
        let reg = self.clone();
        let app = axum::Router::new().route(
            "/artifacts/{package}/{version}/{file}",
            axum::routing::get(
                move |Path((package, version, _file)): Path<(String, String, String)>| {
                    let reg = reg.clone();
                    async move {
                        let key = format!("{package}@{version}");
                        reg.hits.lock().unwrap().push(key.clone());
                        match reg.files.lock().unwrap().get(&key) {
                            Some(b) => (StatusCode::OK, b.clone()).into_response(),
                            None => StatusCode::NOT_FOUND.into_response(),
                        }
                    }
                },
            ),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let _serving = tokio::spawn(async move { axum::serve(listener, app).await });
        format!("http://{addr}/")
    }
}

/// The names of the packages `cl` lists, with the newest version it sees of each.
async fn listed(cl: &Client) -> BTreeMap<String, Vec<String>> {
    cl.packages()
        .list(None, None)
        .await
        .unwrap()
        .items
        .into_iter()
        .map(|p| (p.package, vec![p.latest_release.version]))
        .collect()
}

async fn account_id(cl: &Client) -> String {
    cl.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A client of node `i` holding the operator's token.
async fn ops_at(c: &Cluster, i: usize) -> Client {
    let cl = c.client(i);
    cl.use_api_key("ops-secret").await;
    cl
}

/// The index of the running node that leads the system group, waiting for an election.
async fn system_leader(c: &Cluster) -> usize {
    harness::poll::found(harness::poll::EVENTUALLY, "a system leader", || {
        c.nodes
            .iter()
            .position(|r| r.as_ref().is_some_and(|r| r.node.system.status().is_leader))
    })
    .await
}

/// `who` joins `org` at `role` through an invite `inviter` mints with its
/// passkey `pk`.
async fn join(
    (inviter, pk): (&Client, &mut SoftAuthenticator),
    who: &Client,
    org: &str,
    role: &str,
) {
    let token = inviter
        .orgs()
        .invite_create(org, typed(json!({ "role": role })), Some(&mut *pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = who.orgs().invite_redeem(&token).await.unwrap();
}

async fn new_org(cl: &Client, name: &str) -> String {
    cl.orgs().create(name, None, None).await.map(wire).unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn ops(c: &Cluster) -> Client {
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    ops
}

/// The binding of `key` to `org`: the key's signature over
/// `calimero-publisher-binding/v1\n{cluster}\n{org}\n{signer}\n{generation}`,
/// with the cluster's name and the key's generation as the node names them.
pub(crate) async fn publisher_binding(
    cl: &Client,
    key: &ed25519_dalek::SigningKey,
    org: &str,
) -> Value {
    use ed25519_dalek::Signer as _;
    let signer = calimero_bundle::derive_signer_id_did_key(key.verifying_key().as_bytes());
    let next = cl
        .public()
        .publisher_binding(&signer)
        .await
        .map(wire)
        .unwrap();
    let message = format!(
        "calimero-publisher-binding/v1\n{}\n{org}\n{signer}\n{}",
        next["cluster"].as_str().unwrap(),
        next["generation"]
    );
    json!({
        "signerId": signer,
        "publicKey": calimero_identity::b64url(key.verifying_key().as_bytes()),
        "signature": calimero_identity::b64url(&key.sign(message.as_bytes()).to_bytes()),
    })
}

/// The organization `app` is in.
async fn org_of(cl: &Client, app: &str) -> String {
    cl.apps().get(app).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap_or_else(|| panic!("{app} is in no organization"))
        .to_owned()
}

/// The entry for `app` in a paged app report (`ops/apps`, `orgs/{org}/apps`,
/// `auth/apps`), reading every page.
async fn reported_app(cl: &Client, route: &str, app: &str) -> Value {
    let mut cursor = String::new();
    for _ in 0..100 {
        let sep = if route.contains('?') { '&' } else { '?' };
        let page = cl
            .transport()
            .json(Request::new(
                Method::GET,
                format!("{route}{sep}limit=1{cursor}"),
            ))
            .await
            .unwrap_or_else(|e| panic!("{route}: {e}"));
        let apps = page["items"].as_array().unwrap();
        assert!(apps.len() <= 1, "limit=1 answers one at most: {page}");
        if let Some(a) = apps.iter().find(|a| a["app"] == json!(app)) {
            return a.clone();
        }
        match page["next"].as_str() {
            Some(next) => cursor = format!("&cursor={next}"),
            None => panic!("{app} not in {route}"),
        }
    }
    panic!("{route} never ended");
}
