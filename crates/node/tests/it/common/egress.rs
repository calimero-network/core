//! The world of the bytes egress tests: a three-node cluster, an organization, an app of a
//! release that declares `bytes.egress` or not, and one file in it.

use std::sync::Arc;
use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::cluster_version::{check, FEATURES};
use calimero_node::{Node, Running};
use reqwest::Method;
use serde_json::{json, Value};

use crate::harness::poll::{eventually, until, EVENTUALLY};

use super::{self as common, code, sha256_hex, signed_up, typed, wire, Cluster};

pub const PACKAGE: &str = "com.test.egress-files";
pub const GUEST_PACKAGE: &str = "com.test.egress-guests";
pub const FILE_LEN: usize = 5000; // one small file, streamed whole
pub const SHORT_READ_WAIT: Duration = Duration::from_millis(500); // a lagging node's answer, not the 2 s default
pub const BIG_LEN: usize = 8 << 20; // a file that cannot sit in the socket buffers
pub const BIG_PARTS: usize = 6; // times the stream names it

pub fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

pub fn file_bytes() -> Vec<u8> {
    (0..FILE_LEN).map(|n| (n % 251) as u8).collect()
}

pub struct World {
    pub c: Cluster,
    pub alice: Client,
    pub alice_pk: SoftAuthenticator,
    pub org: String,
    pub app: String,
    pub file: String,
    /// Bob is a member of alice's organization.
    pub bob: Client,
    pub bob_id: String,
    /// Carol is signed in on every node and is no member.
    pub carol: Vec<Client>,
    pub carol_pk: SoftAuthenticator,
}

pub async fn applied_everywhere(c: &Cluster, app: &str, index: u64) {
    for _ in 0..100 {
        let hosting = |i: usize| c.nodes[i].as_ref().unwrap().node.hosted(app);
        if (0..c.nodes.len()).all(|i| hosting(i).is_none_or(|g| g.applied() >= index)) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("not every replica applied entry {index}");
}

/// [`common::ops_signed`] for a restore sent right after an undo, sent again while the node that
/// filled the group still holds the app: it lets go a moment after the undo answers.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error type, as its `post` returns it"
)]
pub async fn restore_undone(
    ops: &Client,
    path: &str,
    body: Value,
) -> Result<Value, calimero_client::Error> {
    eventually(EVENTUALLY, "the undo let go of the app", || async {
        match common::ops_signed(ops, path, body.clone()).await {
            Err(e) if e.code() == Some("MOVE_IN_PROGRESS") => Err(e),
            answer => Ok(answer),
        }
    })
    .await
}

/// Makes `who` a member of `org` at `role`, invited by `alice`.
pub async fn join(alice: &Client, pk: &mut SoftAuthenticator, org: &str, role: &str, who: &Client) {
    let token = alice
        .orgs()
        .invite_create(org, typed(json!({ "role": role })), Some(&mut *pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = who.orgs().invite_redeem(&token).await.unwrap();
}

/// `who`'s POST of `body` to `path`, approved with `pk` where it asks.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
pub async fn post(
    who: &Client,
    pk: &mut SoftAuthenticator,
    path: &str,
    body: Value,
) -> Result<Value, calimero_client::Error> {
    let req = Request::new(Method::POST, path.to_owned()).json(body);
    who.transport().approved(req, Some(pk), None).await
}

/// Whether the cluster version node `i` logged brings the features of this release.
pub fn logged_on(c: &Cluster, i: usize) -> bool {
    logged(c.nodes[i].as_ref().unwrap())
}

fn logged(n: &Running) -> bool {
    let logged = n.node.sys(|s| s.cluster_version.clone());
    check(logged.as_deref(), FEATURES).is_ok()
}

/// Has the cluster version logged on every node, as the system leader's background pass does
/// within seconds, so a test does not race it. Every node advertises this build's version.
pub async fn activate(c: &Cluster) {
    activate_nodes(&c.urls, &c.nodes).await;
}

/// [`activate`] for the nodes of another harness.
pub async fn activate_nodes(urls: &[String], nodes: &[Option<Running>]) {
    for url in urls {
        calimero_node::testing::advertise_cluster_version(url, None);
    }
    for _ in 0..200 {
        for n in nodes.iter().flatten() {
            let _pass = n.node.raise_cluster_version_once().await;
        }
        if nodes.iter().all(|n| logged(n.as_ref().unwrap())) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the cluster version was not logged");
}

/// Has the cluster log the version its nodes advertise.
async fn raise(c: &Cluster) {
    let versions = c
        .configs
        .iter()
        .map(|cfg| calimero_node::testing::advertised_cluster_version(&cfg.public_url));
    let Some(version) = versions.flatten().min() else {
        return;
    };
    let nodes = || c.nodes.iter().flatten();
    for _ in 0..200 {
        for n in nodes() {
            let _pass = n.node.raise_cluster_version_once().await;
        }
        if nodes().all(|n| {
            let logged = n.node.sys(|s| s.cluster_version.clone());
            logged.as_deref() == Some(version.as_str())
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("cluster version {version} was not logged");
}

/// Raises a cluster held at an older version ([`calimero_node::testing::advertise_cluster_version`])
/// to this build's, on every node but the `behind` whose root a test holds.
pub async fn raise_to_this_build(nodes: &[Arc<Node>], behind: usize) {
    raise_to(nodes, behind, None).await;
}

/// [`raise_to_this_build`], or to the older version `to`.
async fn raise_to(nodes: &[Arc<Node>], behind: usize, to: Option<&'static str>) {
    for n in nodes {
        calimero_node::testing::advertise_cluster_version(&n.config.public_url, to);
    }
    let to = to.unwrap_or(calimero_node::system::cluster_version::supported());
    for _ in 0..200 {
        for n in nodes {
            let pass = n.raise_cluster_version_once();
            let _pass = tokio::time::timeout(Duration::from_secs(1), pass).await;
        }
        let at = |n: &&Arc<Node>| n.sys(|s| s.cluster_version.as_deref() == Some(to));
        if nodes.iter().filter(at).count() + behind >= nodes.len() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("cluster version {to} was not logged");
}

/// Raises the cluster of `nodes`, which moves an app the way of 1.0.13, between the two writes of the
/// move held at step 1, to `to` or this build's version.
pub async fn raise_between_the_writes(nodes: &[Arc<Node>], to: Option<&'static str>) {
    use calimero_node::testing::{hold_org_moves, parked_org_moves};
    let at = |n: &Arc<Node>| parked_org_moves(&n.config.data_dir, 1) == 1;
    until(EVENTUALLY, "the target has the app", || {
        nodes.iter().any(at)
    })
    .await;
    raise_to(nodes, 0, to).await;
    for n in nodes {
        hold_org_moves(&n.config.data_dir, 1, false);
    }
}

/// The nodes of `c` that run.
pub fn nodes_of(c: &Cluster) -> Vec<Arc<Node>> {
    let nodes = c.nodes.iter().flatten();
    nodes.map(|n| Arc::clone(&n.node)).collect()
}

/// Has a node advertise the last cluster version where a moved app is in its target at once, and
/// move apps as a node of an earlier release does: root may name the source still.
pub fn lands_before_root_knows(cfg: &mut calimero_node::Config) {
    calimero_node::testing::move_at_once(&cfg.data_dir);
    calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.13"));
}

/// Where an app is while root's mirror still names the organization it left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Lag {
    /// In its target: moved below 1.0.14, and the cluster raised to this build's version since.
    Landed,
    /// Let go by its source and not landed: where every move is for a moment.
    LetGo,
}

/// A move whose reports to root are held ([`Lag::reach`]).
pub struct LaggingMove {
    nodes: Vec<Arc<Node>>,
    moving: Option<tokio::task::JoinHandle<Result<(), calimero_client::Error>>>,
}

impl Lag {
    /// Has the nodes start at the version that moves an app this way.
    pub fn configure(self, cfg: &mut calimero_node::Config) {
        if self == Self::Landed {
            lands_before_root_knows(cfg);
        }
    }

    /// Whether `status` tells whoever had the app that it is not theirs, or not to be judged yet.
    pub fn unserved(self, status: u16) -> bool {
        status == 404 || (self == Self::LetGo && status == 503)
    }

    /// Moves `app` to `to` as `by` does, up to where this is so. A test may hold the root of
    /// `behind` nodes.
    pub async fn reach(
        self,
        nodes: Vec<Arc<Node>>,
        by: Client,
        mut pk: SoftAuthenticator,
        (app, to): (&str, &str),
        behind: usize,
    ) -> LaggingMove {
        use calimero_node::testing::{hold_org_moves, parked_org_moves};
        let hold =
            |step, on| (nodes.iter()).for_each(|n| hold_org_moves(&n.config.data_dir, step, on));
        let parked = async |step| {
            let at = |n: &Arc<Node>| parked_org_moves(&n.config.data_dir, step) == 1;
            until(EVENTUALLY, "the move is held", || nodes.iter().any(at)).await;
        };
        let lands = self == Self::Landed;
        hold_reports(&nodes, lands);
        for step in [1, 2] {
            hold(step, !lands);
        }
        let (app, to) = (app.to_owned(), to.to_owned());
        let moving = tokio::spawn(async move {
            let moved = by
                .apps()
                .app_move(&app, &to, Some(false), Some(&mut pk))
                .await;
            moved.map(|_| ())
        });
        let moving = if lands {
            moving.await.unwrap().unwrap();
            raise_to_this_build(&nodes, behind).await;
            None
        } else {
            // The source lets go only once root names the move.
            parked(1).await;
            hold_reports(&nodes, true);
            hold(1, false);
            parked(2).await;
            Some(moving)
        };
        LaggingMove { nodes, moving }
    }
}

impl LaggingMove {
    /// Root learns of the move, and it ends.
    pub async fn ends(self) {
        hold_reports(&self.nodes, false);
        for n in &self.nodes {
            calimero_node::testing::hold_org_moves(&n.config.data_dir, 2, false);
        }
        if let Some(moving) = self.moving {
            moving.await.unwrap().unwrap();
        }
    }
}

fn hold_reports(nodes: &[Arc<Node>], hold: bool) {
    for n in nodes {
        calimero_node::testing::hold_mirror(&n.config.public_url, hold);
    }
}

/// Alice's move of the app to `to`, up to where `lag` says.
pub async fn lagging(w: &mut World, to: &str, lag: Lag) -> LaggingMove {
    lagging_behind(w, to, lag, 0).await
}

/// [`lagging`] where the test holds the root of `behind` nodes.
pub async fn lagging_behind(w: &mut World, to: &str, lag: Lag, behind: usize) -> LaggingMove {
    let by = w.c.client(0);
    by.use_session(w.alice.session().await.unwrap()).await;
    let pk = w.alice_pk.split();
    lag.reach(nodes_of(&w.c), by, pk, (&w.app, to), behind)
        .await
}

/// Moves the app to `to` as far as `lag` says, as `by` asks once signed in with `pk`.
pub async fn moves(
    nodes: &[Option<calimero_node::Running>],
    by: Client,
    pk: &mut SoftAuthenticator,
    (app, to): (&str, &str),
    lag: Lag,
) -> LaggingMove {
    let _s = by.sign_in(pk).await.unwrap();
    let nodes = nodes.iter().flatten().map(|n| Arc::clone(&n.node));
    let pk = pk.split();
    (lag.reach(nodes.collect(), by, pk, (app, to), 0)).await
}

/// An app of alice's organization anyone signed in reaches, from a release that declares
/// `bytes.egress` when `declared`, holding one file.
pub async fn open(declared: bool) -> World {
    open_with(declared, |_| {}).await
}

/// [`open`] on a cluster whose nodes `configure` changes.
pub async fn open_with(declared: bool, configure: impl Fn(&mut calimero_node::Config)) -> World {
    open_in(Cluster::start_with(3, configure).await, declared).await
}

/// [`open`] on cluster `c`; on one of fewer than three nodes some of the accounts share a node.
pub async fn open_in(c: Cluster, declared: bool) -> World {
    let mut w = open_inside_in(c, declared).await;
    w.outside_grants();
    w
}

/// [`open`] where a signed-in account the grants reach is inside, as on a live cluster.
pub async fn open_inside(declared: bool) -> World {
    open_inside_with(declared, |_| {}).await
}

/// [`open_inside`] on a cluster whose nodes `configure` changes.
pub async fn open_inside_with(
    declared: bool,
    configure: impl Fn(&mut calimero_node::Config),
) -> World {
    open_inside_in(Cluster::start_with(3, configure).await, declared).await
}

async fn open_inside_in(c: Cluster, declared: bool) -> World {
    let held = |cfg: &calimero_node::Config| {
        calimero_node::testing::advertised_cluster_version(&cfg.public_url).is_some()
    };
    if c.configs.iter().any(held) {
        raise(&c).await;
    } else {
        activate(&c).await;
    }
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1 % c.nodes.len(), "bob").await;
    let (carol0, mut carol_pk) = signed_up(&c, 2 % c.nodes.len(), "carol").await;
    let mut carol = vec![];
    for i in 0..2 {
        let client = c.client(i % c.nodes.len());
        let _s = client.sign_in(&mut carol_pk).await;
        carol.push(client);
    }
    carol.push(carol0);
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    join(&alice, &mut alice_pk, &org, "member", &bob).await;
    let _s = bob.sign_in(&mut bob_pk).await;
    let bob_id = s(&bob.auth().me().await.map(wire).unwrap()["accountId"]);
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let mpk = if declared {
        let wasm = common::component("fixture-files");
        common::mpk_with_bytes_egress(PACKAGE, "1.0.0", &wasm, &key)
    } else {
        let wasm = common::component_without_public_views("fixture-files");
        common::mpk_parts(PACKAGE, "1.0.0", Some(&wasm), None, "0.1.0", &key)
    };
    let _ok = alice.packages().upload(mpk, Some(&org)).await.unwrap();
    let app = s(&alice
        .apps()
        .create(typed(json!({
            "name": "files", "org": org, "package": PACKAGE, "version": "1.0.0",
            "grants": [{ "kind": "anyone" }]
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let put = alice
        .call_with_body(&app, "putBody", &json!({}), None, file_bytes())
        .await
        .unwrap();
    applied_everywhere(&c, &app, put.index).await;
    World {
        c,
        alice,
        alice_pk,
        org,
        app,
        file: s(&put.result),
        bob,
        bob_id,
        carol,
        carol_pk,
    }
}

impl World {
    /// Judges every signed-in account the grants reach as outside, like a link visitor, so the
    /// tests of the outside path (declaration, switch, log) can use carol.
    fn outside_grants(&mut self) {
        for cfg in &self.c.configs {
            calimero_node::testing::grants_inside(&cfg.data_dir, false);
        }
    }
}

/// What `client` receives streaming the world's file whole.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error type, as its calls return it"
)]
pub async fn stream(w: &World, client: &Client) -> Result<Vec<u8>, calimero_client::Error> {
    let mut out = Vec::new();
    client
        .view_stream_to(
            &w.app,
            "streamParts",
            &json!({ "parts": [{ "id": w.file }] }),
            None,
            &mut out,
        )
        .await
        .map(|_done| out)
}

pub async fn set(w: &mut World, on: bool) {
    let _logged = write_switch(w, on).await;
}

/// [`set`], then waits until every node applied it: the switch is a replicated write, so a read
/// on another node answers by the old setting until its replica applies the entry.
pub async fn set_everywhere(w: &mut World, on: bool) {
    let index = write_switch(w, on).await;
    applied_everywhere(&w.c, &w.app, index).await;
}

async fn write_switch(w: &mut World, on: bool) -> u64 {
    w.alice
        .apps()
        .bytes_egress_set(&w.app, on, Some(&mut w.alice_pk))
        .await
        .unwrap()
        .index
}

pub async fn log(w: &World) -> Vec<calimero_client::types::BytesEgressLogItemsItem> {
    w.alice
        .apps()
        .bytes_egress_log(&w.app, None, None)
        .await
        .unwrap()
        .items
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
pub fn not_found(got: Result<Vec<u8>, calimero_client::Error>, who: &str) {
    let e = got.expect_err(who);
    assert_eq!(code(&e), (404, "NOT_FOUND".to_owned()), "{who}: {e}");
    assert!(e.to_string().contains("no such stream"), "{who}: {e}");
}

/// Keeps every node from mirroring a tenant to root, or lets them again.
pub fn hold_mirrors(c: &Cluster, hold: bool) {
    for config in &c.configs {
        calimero_node::testing::hold_mirror(&config.public_url, hold);
    }
}

/// A client of node `i` signed in with `pk` on the package's own page, the frontend the
/// cluster serves (nodes started with `apps_domain` `localhost`).
pub async fn on_own_page(c: &Cluster, i: usize, pk: &SoftAuthenticator) -> Client {
    on_page_of(c, i, pk, PACKAGE).await
}

/// [`on_own_page`] of `package`'s page.
pub async fn on_page_of(c: &Cluster, i: usize, pk: &SoftAuthenticator, package: &str) -> Client {
    let port = url::Url::parse(&c.urls[i]).unwrap().port().unwrap();
    let page = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(package)
    );
    let client = c.client(i);
    let mut there = SoftAuthenticator::with_key(pk, "localhost", &page);
    let _s = client.sign_in_at(&mut there, Some(&page)).await.unwrap();
    let me = client.auth().me().await.map(wire).unwrap();
    assert_eq!(me["app"], package, "bound to the app's page: {me}");
    client
}

pub async fn set_role(
    alice: &Client,
    pk: &mut SoftAuthenticator,
    org: &str,
    account: &str,
    role: &str,
) {
    let _ok = alice
        .orgs()
        .set_member(org, account, typed(json!(role)), Some(&mut *pk))
        .await
        .unwrap();
}

pub const EGRESS_OFF: &str = "EGRESS_OFF";

/// What `client`'s view `readFile` answers for the world's file, read on its own node.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
pub async fn read_view(w: &World, client: &Client) -> Result<Value, calimero_client::Error> {
    let got = client
        .apps()
        .view(
            &w.app,
            "readFile",
            Some(json!({ "id": w.file })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await;
    got.map(|v| v.result)
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
pub async fn read_call(w: &World, client: &Client) -> Result<Value, calimero_client::Error> {
    let got = client
        .apps()
        .call(
            &w.app,
            "touchFile",
            Some(json!({ "id": w.file })),
            None,
            None,
            None,
        )
        .await;
    got.map(|v| v.result)
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
pub fn egress_off(got: Result<Value, calimero_client::Error>, who: &str) {
    let e = got.expect_err(who);
    assert_eq!(e.code(), Some("APP_ERROR"), "{who}: {e}");
    assert!(
        format!("{:?}", e.details()).contains(EGRESS_OFF),
        "{who}: {e}"
    );
}

pub fn read_ok() -> Value {
    json!({ "size": FILE_LEN.to_string(), "sha256": sha256_hex(&file_bytes()) })
}

pub async fn log_switch_off(w: &World) -> bool {
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    state.switch.is_none_or(|sw| !sw.on)
}

/// The status `client` gets for `method` `path`.
pub async fn status_of(client: &Client, method: reqwest::Method, path: String) -> u16 {
    let req = calimero_client::Request::new(method, path);
    client
        .transport()
        .send(req)
        .await
        .unwrap()
        .status()
        .as_u16()
}

/// A member's client on the app's own page, and the same member's on the console.
pub async fn member_on_page(w: &mut World) -> (Client, Client) {
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    (on_own_page(&w.c, 0, &dave_pk).await, dave)
}

/// A guest of the world's organization, signed in on node 0, with its passkey and account id.
pub async fn guest(w: &mut World, name: &str) -> (Client, SoftAuthenticator, String) {
    let (who, mut pk) = signed_up(&w.c, 0, name).await;
    join(&w.alice, &mut w.alice_pk, &w.org, "guest", &who).await;
    let _s = who.sign_in(&mut pk).await;
    let id = s(&who.auth().me().await.map(wire).unwrap()["accountId"]);
    (who, pk, id)
}

/// Points the world at a new app of its package open to `grants`, holding the same file.
pub async fn with_grants(w: &mut World, grants: Value) {
    with_app_of(w, PACKAGE, grants).await;
}

/// [`with_grants`] of a release that also says `guests: allowed`, which the world's org must
/// allow too (`orgs().settings`) for a guest outside it to reach the app.
pub async fn with_guest_release(w: &mut World, grants: Value) {
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let mpk = common::mpk_with_bytes_egress_for_guests(GUEST_PACKAGE, "1.0.0", &wasm, &key);
    let _ok = w.alice.packages().upload(mpk, Some(&w.org)).await.unwrap();
    with_app_of(w, GUEST_PACKAGE, grants).await;
}

async fn with_app_of(w: &mut World, package: &str, grants: Value) {
    let body = json!({
        "name": "granted", "org": w.org, "package": package, "version": "1.0.0", "grants": grants
    });
    let app = s(&w.alice.apps().create(typed(body)).await.map(wire).unwrap()["appId"]);
    let put = w
        .alice
        .call_with_body(&app, "putBody", &json!({}), None, file_bytes())
        .await
        .unwrap();
    applied_everywhere(&w.c, &app, put.index).await;
    (w.app, w.file) = (app, s(&put.result));
}

pub async fn big_file(w: &World) -> String {
    let body: Vec<u8> = (0..BIG_LEN).map(|n| (n % 253) as u8).collect();
    let put = w
        .alice
        .call_with_body(&w.app, "putBody", &json!({}), None, body)
        .await
        .unwrap();
    applied_everywhere(&w.c, &w.app, put.index).await;
    s(&put.result)
}

/// Makes every node hold the call answers that reach their post-commit egress check, or not.
pub fn hold_answers(w: &World, hold: bool) {
    for cfg in &w.c.configs {
        calimero_node::testing::hold_call_answers(&cfg.data_dir, hold);
    }
}

/// Waits until a call answer is parked after its entry committed.
pub async fn wait_parked(w: &World) {
    for _ in 0..200 {
        if w.c
            .configs
            .iter()
            .any(|c| calimero_node::testing::parked_call_answers(&c.data_dir) > 0)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("the call's answer was never parked");
}

/// Starts `client`'s call of `method` on the world's file under `key`, and returns once its
/// answer is parked after the call's entry committed.
pub async fn parked_call(
    w: &World,
    client: &Arc<Client>,
    (method, key): (&'static str, Option<&'static str>),
) -> tokio::task::JoinHandle<Result<Value, calimero_client::Error>> {
    hold_answers(w, true);
    let (client, app, file) = (Arc::clone(client), w.app.clone(), w.file.clone());
    let call = tokio::spawn(async move {
        let got = client
            .apps()
            .call(&app, method, Some(json!({ "id": file })), key, None, None)
            .await;
        got.map(|a| a.result)
    });
    wait_parked(w).await;
    call
}
