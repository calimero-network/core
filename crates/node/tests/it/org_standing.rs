//! A replica judges a caller on its organization (roles, teams, membership) only once it holds
//! that organization at least as fresh as the node the request entered: it waits to catch up,
//! and answers `503` when it cannot in time.
//! Spec: [Access is judged fresh](https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh)

#![allow(
    clippy::result_large_err,
    reason = "a refusal is what most of these tests read"
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::visitor::Visitor;
use calimero_client::{Client, Error, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::node::{CallRequest, OrgIndex, SYSTEM_GROUP};
use calimero_node::system::cluster_version::Feature;
use calimero_node::system::shard::{refresh_shard, session_group};
use calimero_node::types::{Caller, Org, OrgRole};
use calimero_node::Node;
use reqwest::Method;
use serde_json::{json, Value};

use crate::access_gate::{join, org_of, rounds, shared_org, signed_up, ProxiedCluster};
use crate::common::egress::{Lag, LaggingMove};
use crate::harness::poll::{eventually, found, until, EVENTUALLY};
use crate::harness::{typed, wire};

mod changes;
mod grants;
pub(crate) mod streams;

const NOT_CAUGHT_UP: &str = "NOT_CAUGHT_UP";
/// How long a replica is held before it catches up: well within its read wait.
const HELD: Duration = Duration::from_millis(300);
/// Longer than any step between two requests of a test.
const LONG_LEASE: u64 = 3_000;
/// A read wait for a test that only needs it to end.
const BRIEF_WAIT: Duration = Duration::from_millis(500);
/// Longer than the pause before any of an action's five attempts.
const PAST_A_PAUSE_MS: i64 = 16_000;
/// How often the fixture's timer is due.
const BEAT_MS: i64 = 3_600_000;

/// Three nodes with Alice's organization, Bob in it, and an app: node `through` leads root and
/// the organization's group and takes Alice's changes, `behind` leads the app and neither
/// group, and `entry` leads nothing and takes Bob's requests.
struct Placed {
    c: ProxiedCluster,
    alice: Client,
    a: SoftAuthenticator,
    b: SoftAuthenticator,
    bob: Client,
    bob_id: String,
    org: String,
    team: String,
    bundle: String,
    app: String,
    behind: usize,
    entry: usize,
}

/// Which grant the app starts with.
#[derive(Clone, Copy, PartialEq)]
enum Reach {
    Team,
    Org,
    Anyone,
    Nobody,
}

fn id_of(v: &Value, field: &str) -> String {
    v[field].as_str().unwrap().to_owned()
}

impl Placed {
    async fn start(lease_ms: u64, component: &str, reach: Reach, bob_role: &str) -> Self {
        Self::start_with(|_| {}, lease_ms, component, reach, bob_role).await
    }

    /// [`Self::start`] on nodes that advertise cluster version `version`, as an earlier release's.
    async fn start_at(
        version: Option<&str>,
        lease_ms: u64,
        component: &str,
        reach: Reach,
        bob_role: &str,
    ) -> Self {
        let advertise = |cfg: &mut calimero_node::Config| {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, version);
        };
        Self::start_with(advertise, lease_ms, component, reach, bob_role).await
    }

    /// [`Self::start`] on nodes set up by `configure` too.
    async fn start_with(
        configure: impl Fn(&mut calimero_node::Config),
        lease_ms: u64,
        component: &str,
        reach: Reach,
        bob_role: &str,
    ) -> Self {
        let c = ProxiedCluster::start_with(|cfg| {
            // Only applies are held here, never heartbeats, so an election may be short: no
            // shorter than the lease, or the node refuses it.
            cfg.raft.election_min_ms = lease_ms.max(1_000);
            cfg.raft.election_max_ms = cfg.raft.election_min_ms + 1_000;
            cfg.sys_read_lease = Duration::from_millis(lease_ms);
            cfg.allow_unsigned_bundles = true;
            configure(cfg);
        })
        .await;
        let through = c.system_leader();
        let (alice, mut a) = signed_up(&c, through, "alice").await;
        let (bob, mut b) = signed_up(&c, through, "bob").await;
        let bob_id = id_of(&bob.auth().me().await.map(wire).unwrap(), "accountId");
        let mut org = String::new();
        for _ in 0..12 {
            // Three at once: their leaders spread over the nodes.
            let made = [org_of(&alice), org_of(&alice), org_of(&alice)];
            for made in futures_util::future::join_all(made).await {
                let _placed = c.follower_of(&made).await;
                if c.nodes[through].node.leads_org(&made) {
                    org = made;
                }
            }
            if !org.is_empty() {
                break;
            }
        }
        assert!(c.nodes[through].node.leads_org(&org));
        join(&alice, &mut a, &bob, &org).await;
        let made = alice
            .orgs()
            .team_create(&org, "Team", calimero_client::types::TeamJoin::Invite, None)
            .await
            .map(wire)
            .unwrap();
        let bundle = alice
            .packages()
            .bundle_put(crate::common::component(component))
            .await
            .map(|b| b.hash)
            .unwrap();
        let mut p = Self {
            entry: through,
            team: id_of(&made, "teamId"),
            app: String::new(),
            alice,
            c,
            a,
            bob,
            bob_id,
            org,
            bundle,
            behind: through,
            b: SoftAuthenticator::new("localhost", crate::harness::ORIGIN),
        };
        if bob_role != "member" {
            p.role(bob_role).await;
        }
        p.team_row("member").await;
        (p.app, p.behind) = p.app_led_by(|n| n != through, reach).await;
        p.entry = 3 - p.behind - through;
        p.bob = p.c.client(p.entry);
        let _s = p.bob.sign_in(&mut b).await.unwrap();
        p.b = b;
        until(EVENTUALLY, "every node holds Bob's standing", || {
            (0..3).all(|i| {
                let o = p.c.nodes[i].node.org_of(&p.org);
                o.is_some_and(|o| o.role(&p.bob_id).is_some() && o.writes_team(&p.bob_id, &p.team))
            })
        })
        .await;
        p
    }

    /// An app of the organization led by a node that `suits`, and that node: placement spreads the
    /// leaders, so some are.
    async fn app_led_by(&self, suits: impl Fn(usize) -> bool, reach: Reach) -> (String, usize) {
        let grants = match reach {
            Reach::Team => json!([{ "kind": "team", "team": self.team }]),
            Reach::Org => json!([{ "kind": "org" }]),
            Reach::Anyone => json!([{ "kind": "anyone" }]),
            Reach::Nobody => json!([]),
        };
        for _ in 0..12 {
            let app = self
                .alice
                .apps()
                .create(typed(json!({
                    "name": "app", "bundle": self.bundle, "org": self.org, "grants": grants,
                })))
                .await
                .map(|a| a.app_id)
                .unwrap();
            let leader = found(EVENTUALLY, "the app has a leader", || {
                (0..3).find(|n| {
                    let g = self.c.nodes[*n].node.hosted(&app);
                    g.is_some_and(|g| g.status().is_leader)
                })
            })
            .await;
            if suits(leader) {
                return (app, leader);
            }
        }
        panic!("no app was led by a node that suits");
    }

    fn node(&self, i: usize) -> &Arc<Node> {
        &self.c.nodes[i].node
    }

    /// Stop node `i` applying the organization's group; root and the apps go on.
    fn hold_org(&self, i: usize) -> Held {
        let node = self.node(i);
        assert!(!node.leads_org(&self.org));
        Held::new(node, node.sys(|s| s.tenant_groups[&self.org]))
    }

    async fn team_row(&mut self, role: &str) {
        let row = typed(json!({ "account": self.bob_id, "role": role }));
        let _ok = self
            .alice
            .orgs()
            .team_set_member(&self.org, &self.team, row, Some(&mut self.a))
            .await
            .unwrap();
    }

    async fn role(&mut self, role: &str) {
        let role = typed(json!(role));
        let _ok = self
            .alice
            .orgs()
            .set_member(&self.org, &self.bob_id, role, Some(&mut self.a))
            .await
            .unwrap();
    }

    async fn remove(&mut self) {
        let _ok = self
            .alice
            .orgs()
            .remove_member(&self.org, &self.bob_id, Some(&mut self.a))
            .await
            .unwrap();
    }

    fn caller(&self) -> Caller {
        let account = self.bob_id.clone();
        Caller::Account { account }
    }

    async fn strong(
        &self,
        by: &Client,
        app: &str,
        view: &str,
        args: Value,
    ) -> Result<Value, Error> {
        let strong = Some(ViewsRequestConsistency::Strong);
        let answer = by.apps().view(app, view, Some(args), strong, None).await?;
        Ok(answer.result)
    }

    /// What an action wrote under `key`, null before.
    async fn enrichment(&self, key: &str) -> Value {
        let args = json!({ "key": key });
        self.strong(&self.alice, &self.app, "enrichment", args)
            .await
            .unwrap()
    }

    /// A call of the app itself, as an entry node that names no index sends it on.
    fn as_app(&self, method: &str, args: Value) -> CallRequest {
        let app = self.app.clone();
        CallRequest::new(self.app.clone(), method.into(), args, Caller::App { app })
    }

    /// The index of organization `org` a node that applied all of it sends with a request.
    fn latest(&self, org: &str) -> OrgIndex {
        let leader = (0..3).find(|i| self.node(*i).leads_org(org)).unwrap();
        let node = self.node(leader);
        OrgIndex {
            group: node.sys(|s| s.tenant_groups[org]),
            index: node.tenant_status(org).unwrap().applied,
        }
    }

    fn hold_mirrors(&self, hold: bool) {
        for n in &self.c.nodes {
            calimero_node::testing::hold_mirror(&n.node.config.public_url, hold);
        }
    }

    /// The app on its way to `org`, up to where `lag` says.
    async fn lagging(&mut self, org: &str, lag: Lag) -> LaggingMove {
        let by = self.alice_at(self.c.system_leader()).await;
        let nodes = self.c.nodes.iter().map(|n| Arc::clone(&n.node)).collect();
        let pk = self.a.split();
        lag.reach(nodes, by, pk, (&self.app, org), 0).await
    }

    /// The app moved to `org`.
    async fn move_to(&mut self, org: &str) {
        let _moved = self
            .alice
            .apps()
            .app_move(&self.app, org, Some(false), Some(&mut self.a))
            .await
            .unwrap();
    }

    async fn enriched(&self, key: &str) -> Value {
        eventually(EVENTUALLY, "the action wrote", || async {
            let wrote = self.enrichment(key).await;
            Some(wrote).filter(|w| !w.is_null()).ok_or("nothing yet")
        })
        .await
    }
}

/// Holds one group's applies on one node until dropped.
struct Held {
    dir: std::path::PathBuf,
    group: calimero_log::GroupId,
}

impl Held {
    fn new(node: &Node, group: calimero_log::GroupId) -> Self {
        let dir = node.config.data_dir.clone();
        calimero_log::testing::hold_apply(&dir, group);
        Self { dir, group }
    }

    /// Catches up after [`HELD`], while the test goes on.
    fn release_soon(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(async move {
            tokio::time::sleep(HELD).await;
            drop(self);
        })
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        calimero_log::testing::release_apply(&self.dir, self.group);
    }
}

/// One call, not sent again on a `503` as the client's own `call` is.
pub async fn call_once(by: &Client, app: &str, method: &str, args: Value) -> Result<Value, Error> {
    let req = Request::new(Method::POST, format!("apps/{app}/intents"))
        .json(json!({ "method": method, "args": args }));
    by.transport().json(req).await
}

async fn call(by: &Client, app: &str, method: &str, args: Value) -> Result<Value, Error> {
    by.apps()
        .call(app, method, Some(args), None, None, None)
        .await
        .map(|r| r.result)
}

/// A change to Bob's standing, and the call and view that show whether it holds.
#[derive(Clone, Copy)]
enum Change {
    ReadOnlyInTeam,
    AdminToMember,
    RemovedFromOrg,
}

impl Change {
    /// The app, the grant, Bob's role, the method, and the text its argument carries.
    fn setup(self) -> (&'static str, Reach, &'static str, &'static str) {
        match self {
            Self::ReadOnlyInTeam => ("fixture-kv", Reach::Team, "member", "set"),
            Self::AdminToMember => ("team-space", Reach::Org, "admin", "setPinned"),
            Self::RemovedFromOrg => ("team-space", Reach::Anyone, "member", "announce"),
        }
    }

    fn args(self, text: &str) -> Value {
        match self {
            Self::ReadOnlyInTeam => json!({ "key": "k", "value": text }),
            _ => json!({ "text": text }),
        }
    }

    async fn make(self, p: &mut Placed) {
        match self {
            Self::ReadOnlyInTeam => p.team_row("readOnly").await,
            Self::AdminToMember => p.role("member").await,
            Self::RemovedFromOrg => p.remove().await,
        }
    }

    /// What Alice reads of what the calls wrote; an announcement leaves nothing to read.
    async fn stored(self, p: &Placed) -> Value {
        match self {
            Self::ReadOnlyInTeam => {
                p.strong(&p.alice, &p.app, "get", json!({ "key": "k" }))
                    .await
            }
            Self::AdminToMember => p.strong(&p.alice, &p.app, "pinned", json!({})).await,
            Self::RemovedFromOrg => Ok(json!("before")),
        }
        .unwrap()
    }
}

/// A change to a caller's standing holds on the app's leader though it has not applied it: the
/// call answers `503` while the leader is behind, is refused once it caught up, and a request
/// entering at the node behind is judged no earlier.
async fn a_change_of_standing_holds(lease_ms: u64, change: Change) {
    let (component, reach, role, method) = change.setup();
    let mut p = Placed::start(lease_ms, component, reach, role).await;
    let app = p.app.clone();
    let on_behind = p.c.client(p.behind);
    let _s = on_behind.sign_in(&mut p.b).await.unwrap();
    for by in [&p.bob, &on_behind] {
        let ok = call_once(by, &app, method, change.args("before")).await;
        assert!(ok.is_ok(), "nothing held back: {ok:?}");
    }

    let held = p.hold_org(p.behind);
    change.make(&mut p).await;
    // Past the lease: only a grant may be judged late, and only within it.
    tokio::time::sleep(Duration::from_millis(100)).await;
    // The leader refuses what another node admitted, and as an entry node admits nothing.
    let (reads, gate) = {
        let config = &p.node(p.behind).config;
        (config.read_wait, config.gate_wait())
    };
    for (code, by, wait) in [
        (NOT_CAUGHT_UP, &p.bob, reads),
        ("UNAVAILABLE", &on_behind, gate),
    ] {
        let began = Instant::now();
        let e = call_once(by, &app, method, change.args("after"))
            .await
            .expect_err("judged on the standing before the change");
        assert_eq!(e.code(), Some(code), "{e}");
        assert!(matches!(e, Error::Api { status: 503, .. }), "{e}");
        assert!(
            began.elapsed() < wait + Duration::from_secs(2),
            "{:?}",
            began.elapsed()
        );
    }
    let release = held.release_soon();
    for by in [&p.bob, &on_behind] {
        let e = call(by, &app, method, change.args("after"))
            .await
            .expect_err("the change holds");
        assert!(!e.is_unavailable(), "refused once caught up: {e}");
    }
    release.await.unwrap();
    assert_eq!(change.stored(&p).await, json!("before"));

    // The caller's rights given back count at once.
    match change {
        Change::ReadOnlyInTeam => p.team_row("member").await,
        Change::AdminToMember => p.role("admin").await,
        Change::RemovedFromOrg => return,
    }
    let ok = call_once(&p.bob, &app, method, change.args("again")).await;
    assert!(ok.is_ok(), "given back: {ok:?}");
    assert_eq!(change.stored(&p).await, json!("again"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_read_only_row_holds_on_a_leader_behind() {
    a_change_of_standing_holds(0, Change::ReadOnlyInTeam).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_read_only_row_holds_on_a_leader_behind_under_a_lease() {
    a_change_of_standing_holds(50, Change::ReadOnlyInTeam).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_role_change_holds_on_a_leader_behind() {
    a_change_of_standing_holds(0, Change::AdminToMember).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_role_change_holds_on_a_leader_behind_under_a_lease() {
    a_change_of_standing_holds(50, Change::AdminToMember).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_holds_in_an_open_app_on_a_leader_behind() {
    a_change_of_standing_holds(0, Change::RemovedFromOrg).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removal_holds_in_an_open_app_on_a_leader_behind_under_a_lease() {
    a_change_of_standing_holds(50, Change::RemovedFromOrg).await;
}

/// An access grant the entry node applied and the app's leader has not is honoured within the
/// lease: the call carries what the entry node applied, not only its round's older index.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_within_the_lease_is_honoured_by_a_leader_behind() {
    let p = Placed::start(LONG_LEASE, "fixture-kv", Reach::Nobody, "member").await;
    let holds = |i: usize| {
        let node = p.node(i);
        node.sys(|s| s.may_reach_self(&s.apps.records[&p.app], Some(&p.bob_id)))
    };
    // A round of a background task between the grant and the call hides what is tested: more
    // than one try meets it with none.
    for _ in 0..5 {
        // The round the call below reuses.
        let _me = p.bob.auth().me().await.unwrap();
        let held = Held::new(p.node(p.behind), SYSTEM_GROUP);
        let grant = typed(json!({ "kind": "account", "account": p.bob_id }));
        let _ok = p.alice.apps().access(&p.app, vec![grant]).await.unwrap();
        while !holds(p.entry) {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        let release = held.release_soon();
        let set = json!({ "key": "k", "value": "v" });
        let ok = call_once(&p.bob, &p.app, "set", set).await;
        assert!(ok.is_ok(), "granted: {ok:?}");
        release.await.unwrap();
        let _ok = p.alice.apps().access(&p.app, vec![]).await.unwrap();
        until(EVENTUALLY, "the grant is gone everywhere", || {
            (0..3).all(|i| !holds(i))
        })
        .await;
    }
}

/// The lease reuses a round, never an answer: a node that applied a revocation or a removal refuses
/// at once, though the round that let the key and the member in is still leased.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_up_to_date_replica_refuses_a_removed_member_within_the_lease() {
    let mut p = Placed::start(LONG_LEASE, "fixture-kv", Reach::Org, "member").await;
    let (closed, _) = p.app_led_by(|_| true, Reach::Nobody).await;
    let node = Arc::clone(p.node(p.entry));
    for _ in 0..5 {
        let label = typed(json!({ "label": "ci" }));
        let made = p.bob.auth().apikey_create(label, Some(&mut p.b)).await;
        let made = made.unwrap();
        let machine = p.c.client(p.entry);
        machine.use_api_key(&made.key).await;
        let primed = Instant::now();
        // A refusal takes rounds of its own on both groups, which begins their leases.
        let e = p.bob.apps().presence_get(&closed).await.unwrap_err();
        assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
        for by in [&p.bob, &machine] {
            let _let_in = by.apps().presence_get(&p.app).await.unwrap();
        }

        let revoked = p.bob.auth().apikey_revoke(&made.key_id, Some(&mut p.b));
        let _revoked = revoked.await.unwrap();
        until(EVENTUALLY, "the node applied the revocation", || {
            node.sys(|s| (s.accounts.api_keys.values()).all(|k| k.key_id != made.key_id))
        })
        .await;
        let e = machine.apps().presence_get(&p.app).await.unwrap_err();
        assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");

        p.remove().await;
        let member = || {
            node.org_of(&p.org)
                .is_some_and(|o| o.role(&p.bob_id).is_some())
        };
        until(EVENTUALLY, "the node applied the removal", || !member()).await;
        let e = p.bob.apps().presence_get(&p.app).await.unwrap_err();
        assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
        if primed.elapsed() < Duration::from_millis(LONG_LEASE) {
            return;
        }
        join(&p.alice, &mut p.a, &p.bob, &p.org).await;
        until(EVENTUALLY, "Bob is a member again", member).await;
    }
    panic!("the lease ran out before both refusals five times");
}

/// A member added to the app's team a moment ago is served by a leader that has not applied it.
async fn a_member_just_added_is_served(lease: u64) {
    let mut p = Placed::start(lease, "fixture-kv", Reach::Team, "member").await;
    let _ok = p
        .alice
        .orgs()
        .team_remove_member(&p.org, &p.team, &p.bob_id, Some(&mut p.a))
        .await
        .unwrap();
    until(EVENTUALLY, "Bob is out of the team everywhere", || {
        (0..3).all(|i| {
            let o = p.node(i).org_of(&p.org);
            o.is_some_and(|o| !o.in_team(&p.bob_id, &p.team))
        })
    })
    .await;
    let held = p.hold_org(p.behind);
    p.team_row("member").await;
    let release = held.release_soon();
    let set = json!({ "key": "k", "value": "v" });
    let ok = call_once(&p.bob, &p.app, "set", set).await;
    assert!(ok.is_ok(), "added, lease {lease}: {ok:?}");
    release.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_just_added_is_served_by_a_leader_behind() {
    a_member_just_added_is_served(0).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_just_added_is_served_by_a_leader_behind_under_a_lease() {
    a_member_just_added_is_served(50).await;
}

/// A right to write given a moment ago is not refused for the lease: the entry node judges the
/// read-only row again on rounds of its own before the leader refuses on it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_right_to_write_given_within_the_lease_is_honoured() {
    let mut p = Placed::start(LONG_LEASE, "fixture-kv", Reach::Team, "member").await;
    p.team_row("readOnly").await;
    until(EVENTUALLY, "Bob is read-only everywhere", || {
        (0..3).all(|i| {
            let o = p.node(i).org_of(&p.org);
            o.is_some_and(|o| !o.writes_team(&p.bob_id, &p.team))
        })
    })
    .await;
    let set = json!({ "key": "k", "value": "v" });
    let e = call_once(&p.bob, &p.app, "set", set.clone())
        .await
        .unwrap_err();
    assert!(matches!(e, Error::Api { status: 403, .. }), "{e}");
    let held = [p.hold_org(p.entry), p.hold_org(p.behind)];
    p.team_row("member").await;
    let releases = held.map(Held::release_soon);
    let ok = call_once(&p.bob, &p.app, "set", set).await;
    assert!(ok.is_ok(), "given within the lease: {ok:?}");
    for r in releases {
        r.await.unwrap();
    }
}

/// Routes that judge the app's owner after a warm round see a transfer committed within the
/// lease, and those that judge an admin a role given within it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_owner_or_admin_is_honoured_within_the_lease() {
    let mut p = Placed::start(LONG_LEASE, "fixture-kv", Reach::Org, "member").await;
    let app = p.app.clone();
    // Of its own, as `p` changes below.
    let bob = p.c.client(p.entry);
    let _s = bob.sign_in(&mut p.b).await.unwrap();
    let get = |path: &str| {
        let req = Request::new(Method::GET, format!("apps/{app}/{path}"));
        async { bob.transport().json(req).await }
    };
    // Each refuses Bob, and leaves its round warm.
    for path in ["xcalls", "usage", "outbound-log", "secrets", "invites"] {
        let _refused = get(path).await;
    }
    let held = p.hold_org(p.entry);
    let role = typed(json!("admin"));
    let _ok = p
        .alice
        .orgs()
        .set_member(&p.org, &p.bob_id, role, Some(&mut p.a))
        .await
        .unwrap();
    let release = held.release_soon();
    let answers = futures_util::future::join_all(
        ["xcalls", "usage", "outbound-log", "secrets", "invites"].map(&get),
    )
    .await;
    release.await.unwrap();
    for a in &answers {
        assert!(a.is_ok(), "{a:?} of {answers:?}");
    }

    let cancel = || {
        let req = Request::new(Method::POST, format!("apps/{app}/jobs/none/cancel"));
        async { bob.transport().json(req).await.unwrap_err() }
    };
    let e = cancel().await;
    assert!(
        matches!(e, Error::Api { status: 403, .. }),
        "not yet the owner: {e}"
    );
    let held = Held::new(p.node(p.entry), SYSTEM_GROUP);
    p.alice
        .apps()
        .transfer(&app, &p.bob_id, None, Some(&mut p.a))
        .await
        .unwrap();
    let release = held.release_soon();
    let e = cancel().await;
    assert!(
        matches!(e, Error::Api { status: 404, .. }),
        "its owner, and no such job: {e}"
    );
    release.await.unwrap();
}

/// A request naming no index of the organization, or one of another group's, is judged after a
/// round the leader runs itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_told_no_index_catches_up_on_its_own_round() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Team, "member").await;
    let leader = Arc::clone(p.node(p.behind));
    let request = |org_index: Option<OrgIndex>| CallRequest {
        sys_index: Some(leader.system.applied()),
        org_index,
        ..CallRequest::new(
            p.app.clone(),
            "set".into(),
            json!({ "key": "k", "value": "v" }),
            p.caller(),
        )
    };
    // Another group's index names nothing this group could be waited for.
    let other = OrgIndex {
        group: p.node(p.entry).hosted(&p.app).unwrap().id(),
        index: u64::MAX,
    };
    let requests = [request(None), request(Some(other))];
    for r in &requests {
        // The fewest of several: a round of a background task may fall into one.
        let mut fewest = u64::MAX;
        for _ in 0..5 {
            let before = leader.tenant_rounds(&p.org);
            let out = leader.call_component(r).await.unwrap();
            assert!(out.error.is_null(), "{:?}", out.error);
            fewest = fewest.min(leader.tenant_rounds(&p.org) - before);
        }
        assert_eq!(fewest, 1);
    }
    let held = p.hold_org(p.behind);
    p.team_row("readOnly").await;
    for r in &requests {
        let e = leader.call_component(r).await.unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (503, NOT_CAUGHT_UP), "{e}");
    }
    let release = held.release_soon();
    let out = leader.call_component(&requests[0]).await;
    assert!(
        out.as_ref().is_ok_and(|a| !a.error.is_null())
            || out.as_ref().is_err_and(|e| e.status == 403),
        "read-only: {out:?}"
    );
    release.await.unwrap();
}

/// A strong view the entry node hands to the app's leader is judged there on an organization no
/// older than the entry node's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_handed_to_a_leader_behind_waits_for_the_organization() {
    let mut p = Placed::start(0, "team-space", Reach::Anyone, "member").await;
    let ok = p.strong(&p.bob, &p.app, "pinned", json!({})).await;
    assert!(ok.is_ok(), "nothing held back: {ok:?}");
    // The entry node cannot answer from its own replica of the app, so it hands the view on.
    let app_group = p.node(p.entry).hosted(&p.app).unwrap().id();
    let entry_app = Held::new(p.node(p.entry), app_group);
    let _ok = call(&p.alice, &p.app, "setPinned", json!({ "text": "note" }))
        .await
        .unwrap();
    let ok = p.strong(&p.bob, &p.app, "pinned", json!({})).await.unwrap();
    assert_eq!(ok, json!("note"), "handed to the leader");
    let held = p.hold_org(p.behind);
    p.remove().await;
    let e = p
        .strong(&p.bob, &p.app, "pinned", json!({}))
        .await
        .expect_err("judged on the standing before the change");
    // The third replica is caught up, so it answers for the leader that is not.
    assert!(!e.is_unavailable(), "refused by another replica: {e}");
    let release = held.release_soon();
    let e = p.strong(&p.bob, &p.app, "pinned", json!({})).await;
    let e = e.expect_err("the change holds");
    assert!(!e.is_unavailable(), "refused once caught up: {e}");
    release.await.unwrap();
    drop(entry_app);
}

/// A synchronous call to another app sees the organization no older than the calling app's
/// leader holds it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_synchronous_call_sees_the_organization_as_its_caller_does() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let (source, _) = p.app_led_by(|n| n == p.entry, Reach::Org).await;
    let ask = json!({ "app": p.app, "account": p.bob_id });
    let seen = call(&p.bob, &source, "askRole", ask.clone()).await.unwrap();
    assert_eq!(seen, json!("admin"));
    let held = p.hold_org(p.behind);
    p.role("member").await;
    until(
        EVENTUALLY,
        "the calling app's leader applied the change",
        || {
            let o = p.node(p.entry).org_of(&p.org);
            o.and_then(|o| o.role(&p.bob_id)) == Some(OrgRole::Member)
        },
    )
    .await;
    let seen = call_once(&p.bob, &source, "askRole", ask.clone()).await;
    assert!(seen.is_err(), "the target is behind: {seen:?}");
    let release = held.release_soon();
    let seen = call(&p.bob, &source, "askRole", ask).await.unwrap();
    assert_eq!(seen, json!("member"));
    release.await.unwrap();
}

/// An action reads its starter's standing as of when it runs, and the app's own handlers anyone's:
/// a replica behind runs neither, and both run once it caught up, however long that took.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_nodes_own_work_waits_out_a_long_lag() {
    let brief = |cfg: &mut calimero_node::Config| cfg.read_wait = BRIEF_WAIT;
    let mut p = Placed::start_with(brief, 0, "fixture-kv", Reach::Org, "admin").await;
    let leader = Arc::clone(p.node(p.behind));
    let start = |method: &str, args: Value| {
        // As a gate that judged the caller just before the change hands it over.
        CallRequest {
            sys_index: Some(leader.system.applied()),
            org_index: Some(OrgIndex {
                group: leader.sys(|s| s.tenant_groups[&p.org]),
                index: 0,
            }),
            ..CallRequest::new(p.app.clone(), method.into(), args, p.caller())
        }
    };
    let start_role = |key: &str| start("startRole", json!({ "key": key }));
    let (first, second) = (start_role("first"), start_role("second"));
    let lost = json!({ "app": "nowhere", "key": "k", "value": "v" });
    let relay = start("relay", lost);
    let out = leader.call_component(&first).await.unwrap();
    assert!(out.error.is_null(), "{:?}", out.error);
    assert_eq!(
        p.enriched("first").await,
        json!("admin"),
        "nothing held back"
    );

    let held = p.hold_org(p.behind);
    p.role("member").await;
    for req in [&second, &relay] {
        let out = leader.call_component(req).await.unwrap();
        assert!(out.error.is_null(), "{:?}", out.error);
    }
    let told = |view: &'static str| p.strong(&p.alice, &p.app, view, json!({}));
    leader.set_request_wait(BRIEF_WAIT);
    let ask = p.as_app("roleOf", json!({ "account": p.bob_id }));
    let e = leader.call_component(&ask).await.unwrap_err();
    assert!(e.message.contains("caught up"), "the cause: {}", e.message);
    leader.set_request_wait(calimero_node::node::APP_WRITE_TIMEOUT);
    // Each round one more attempt is due, and finds the node behind for a whole read wait.
    for _ in 0..5 {
        leader.advance_clock(PAST_A_PAUSE_MS);
        tokio::time::sleep(BRIEF_WAIT * 3 / 2).await;
    }
    assert_eq!(
        p.enrichment("second").await,
        Value::Null,
        "not judged while behind"
    );
    let failures = told("xcallFailures").await.unwrap();
    assert_eq!(failures, json!({}), "no handler ran while behind");
    drop(held);
    assert_eq!(p.enriched("second").await, json!("member"));
    let failures = eventually(EVENTUALLY, "onXcallFailed ran", || async {
        let told = told("xcallFailures").await.unwrap();
        Some(told).filter(|t| *t != json!({})).ok_or("nothing yet")
    })
    .await;
    assert!(failures["setFromApp"].is_string(), "{failures}");
    let failures = told("actionFailures").await.unwrap();
    assert_eq!(failures, json!({}), "waiting is no failed attempt");
}

/// A timer's tick, a message another app sent and a call as an app read the organization too: on
/// a leader behind none runs before it caught up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn runs_that_serve_nobody_wait_for_the_organization() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let (source, _) = p.app_led_by(|n| n == p.entry, Reach::Org).await;
    let leader = Arc::clone(p.node(p.behind));
    let ask = p.as_app("roleOf", json!({ "account": p.bob_id }));
    let out = leader.call_component(&ask).await.unwrap();
    assert_eq!(out.result, json!("admin"), "nothing held back");

    let held = p.hold_org(p.behind);
    p.role("member").await;
    leader.advance_clock(BEAT_MS);
    let send = json!({ "app": p.app, "key": "sent", "value": "v" });
    let _sent = call(&p.alice, &source, "relay", send).await.unwrap();
    let asked = tokio::spawn({
        let leader = Arc::clone(&leader);
        async move { leader.call_component(&ask).await }
    });
    let read = |view: &'static str, args: Value| p.strong(&p.alice, &p.app, view, args);
    let sent = || read("get", json!({ "key": "sent" }));
    let beats = || read("beats", json!({}));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        (
            beats().await.unwrap(),
            sent().await.unwrap(),
            asked.is_finished()
        ),
        (json!([]), Value::Null, false),
        "a tick, a delivery and a call as the app, on a leader behind"
    );
    drop(held);
    assert_eq!(asked.await.unwrap().unwrap().result, json!("member"));
    eventually(EVENTUALLY, "the tick and the delivery ran", || async {
        let ran = (beats().await.unwrap(), sent().await.unwrap());
        let done = ran.0 != json!([]) && ran.1 == json!("v");
        done.then_some(()).ok_or(ran)
    })
    .await;
}

/// An action that has run for a while asks another app: the node it runs on may have stopped
/// catching up since it started, so the other app's leader does not go by that node's copy.
/// Started by an app: for a person the calling node waits for the organization on each call.
async fn an_actions_question_waits(viewed: bool, wrote: &str) {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let (target, _) = p.app_led_by(|n| n == p.entry, Reach::Org).await;
    let leader = Arc::clone(p.node(p.behind));
    let asked = Arc::clone(p.node(p.entry));
    let group = |app: &str| leader.sys(|s| s.apps.records[app].group);
    let logged = || asked.hosted(&target).unwrap().status().last_log;
    let before = logged();
    // Its first question is answered once the target's group is released.
    let first = Held::new(&asked, group(&target));
    let late = json!({ "app": target, "account": p.bob_id, "key": "late", "viewed": viewed });
    let start = p.as_app("startAskRoleTwice", late);
    let started = leader.call_component(&start).await.unwrap();
    assert!(started.error.is_null(), "{:?}", started.error);
    until(EVENTUALLY, "the first question is in its log", || {
        logged() > before
    })
    .await;

    let (caller, target) = (p.hold_org(p.behind), p.hold_org(p.entry));
    p.role("member").await;
    drop(first);
    tokio::time::sleep(Duration::from_millis(500)).await;
    let (caller, target) = (caller.release_soon(), target.release_soon());
    assert_eq!(p.enriched("late").await, json!(wrote));
    caller.await.unwrap();
    target.await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_synchronous_call_of_an_action_waits_for_the_organization_itself() {
    an_actions_question_waits(false, "member").await;
}

/// Its views too, of its own app and of another, where its node runs them itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_of_an_action_waits_for_the_organization_itself() {
    an_actions_question_waits(true, "member,member").await;
}

/// A replica that does not lead the app sends a call on to its leader though it is itself
/// behind: it judges nobody.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_behind_sends_a_call_on_to_the_leader() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Team, "member").await;
    let follower = Arc::clone(p.node(p.entry));
    let held = p.hold_org(p.entry);
    p.role("admin").await;
    let req = CallRequest {
        sys_index: Some(follower.system.applied()),
        org_index: Some(p.latest(&p.org)),
        ..CallRequest::new(
            p.app.clone(),
            "set".into(),
            json!({ "key": "k", "value": "v" }),
            p.caller(),
        )
    };
    let out = follower.call_component(&req).await;
    assert!(out.as_ref().is_ok_and(|a| a.error.is_null()), "{out:?}");
    drop(held);
}

/// A run that waited for its app's organization and finds the app in another one waits for that
/// one too.
async fn a_run_waits_for_the_organization_its_app_moved_to_in(lag: Lag) {
    let mut p = Placed::start_with(
        |cfg| lag.configure(cfg),
        0,
        "fixture-kv",
        Reach::Org,
        "member",
    )
    .await;
    let leader = Arc::clone(p.node(p.behind));
    let joining = p.c.client(p.entry);
    let _s = joining.sign_in(&mut p.b).await.unwrap();
    let mut target = String::new();
    for _ in 0..12 {
        target = shared_org(&p.alice, &mut p.a, &joining).await;
        let _placed = p.c.follower_of(&target).await;
        if !leader.leads_org(&target) {
            break;
        }
    }
    let from = std::mem::replace(&mut p.org, target.clone());
    p.role("admin").await;
    until(EVENTUALLY, "the leader holds Bob as an admin", || {
        let o = leader.org_of(&target);
        o.and_then(|o| o.role(&p.bob_id)) == Some(OrgRole::Admin)
    })
    .await;

    p.hold_mirrors(true);
    let held_target = p.hold_org(p.behind);
    let held_from = Held::new(&leader, leader.sys(|s| s.tenant_groups[&from]));
    p.role("member").await;
    let moving = p.lagging(&target, lag).await;
    let ask = CallRequest {
        sys_index: Some(0),
        org_index: Some(p.latest(&from)),
        ..p.as_app("roleOf", json!({ "account": p.bob_id }))
    };
    let asked = tokio::spawn({
        let leader = Arc::clone(&leader);
        async move { leader.call_component(&ask).await }
    });
    // Root learns of the move while the run waits for the organization the app left.
    tokio::time::sleep(Duration::from_millis(200)).await;
    p.hold_mirrors(false);
    let ended = tokio::spawn(moving.ends());
    until(EVENTUALLY, "the leader's root names the target", || {
        leader.sys(|s| s.apps.records[&p.app].org == target)
    })
    .await;
    drop(held_from);
    tokio::time::sleep(Duration::from_millis(200)).await;
    drop(held_target);
    ended.await.unwrap();
    assert_eq!(asked.await.unwrap().unwrap().result, json!("member"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_waits_for_the_organization_its_app_moved_to() {
    a_run_waits_for_the_organization_its_app_moved_to_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_waits_for_the_organization_its_app_moved_to_while_it_moves() {
    a_run_waits_for_the_organization_its_app_moved_to_in(Lag::LetGo).await;
}

/// Who may upgrade an app is read from its organization's own group, not from root's mirror of
/// it, and again for each app of a run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_is_judged_on_the_organizations_own_group() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let publish = |version: &'static str| {
        let (packages, bytes, org) = (p.alice.packages(), release(version), p.org.clone());
        async move { packages.upload(bytes, Some(&org)).await.map(wire).unwrap() }
    };
    let _first = publish("0.1.0").await;
    let mut apps = Vec::new();
    for name in ["one", "two", "three"] {
        let app = p.alice.apps().create(typed(
            json!({ "name": name, "package": "com.test.kv", "org": p.org }),
        ));
        apps.push(app.await.unwrap().app_id);
    }
    let _second = publish("0.2.0").await;
    let root = Arc::clone(p.node(p.c.system_leader()));
    let bundle_of = |app: &String| root.running_bundle(&root.sys(|s| s.apps.records[app].clone()));
    let old = bundle_of(&apps[0]);

    p.hold_mirrors(true);
    for n in &p.c.nodes {
        calimero_node::testing::slow_prepares(&n.node.config.public_url, Duration::from_secs(2));
    }
    let to = json!({ "package": "com.test.kv", "version": "0.2.0" });
    let mut b = SoftAuthenticator::new("localhost", crate::harness::ORIGIN);
    std::mem::swap(&mut b, &mut p.b);
    let run = p.bob.orgs().upgrade(&p.org, typed(to), Some(&mut b));
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    let role = typed(json!("member"));
    let _ok = p
        .alice
        .orgs()
        .set_member(&p.org, &p.bob_id, role, Some(&mut p.a))
        .await
        .unwrap();
    let e = p
        .bob
        .apps()
        .upgrade(&apps[2], typed(json!({ "version": "0.2.0" })), Some(&mut b))
        .await;
    // Its progress on root is the mirror's too, so it is read where it is written.
    let done = found(Duration::from_secs(60), "the run finished", || {
        let o = root.org_of(&p.org)?;
        o.upgrade_runs.get(&run).filter(|r| r.finished).cloned()
    })
    .await;
    p.hold_mirrors(false);
    assert!(
        matches!(e, Err(Error::Api { status: 403, .. })),
        "one app, after the change: {e:?}"
    );
    let upgraded = apps.iter().filter(|a| bundle_of(a) != old).count();
    assert!(
        upgraded <= 1,
        "{upgraded} apps moved after the change: {done:?}"
    );

    // Trying the run again is judged on a copy that is not behind either.
    let at = p.c.client(p.behind);
    at.use_session(p.alice.session().await.unwrap()).await;
    let held = p.hold_org(p.behind);
    p.role("admin").await;
    let path = format!("orgs/{}/upgrades/{run}/retry", p.org);
    let retry = Request::new(Method::POST, path).json(json!({}));
    let e: Result<Value, Error> = at.transport().json(retry).await;
    assert!(e.as_ref().is_err_and(Error::is_unavailable), "{e:?}");
    drop(held);
}

/// What a publisher's run finds an app at: the run, once `ready`.
async fn run_when(
    p: &Placed,
    org: &str,
    run: &str,
    what: &str,
    ready: impl Fn(&calimero_node::types::UpgradeRun) -> bool,
) -> calimero_node::types::UpgradeRun {
    found(Duration::from_secs(90), what, || {
        let o = p.node(p.c.system_leader()).org_of(org)?;
        o.upgrade_runs.get(run).filter(|r| ready(r)).cloned()
    })
    .await
}

/// A publisher's run to 0.2.0 on a node behind the app's organization, which goes back to that
/// app for `limit`; an app of the publisher's own is upgraded beside it. The two apps, the
/// publisher, the run once its own app moved, and what holds the node back.
async fn run_beside_own(
    p: &mut Placed,
    limit: Option<Duration>,
) -> (String, String, String, String, Held) {
    let publisher = shared_org(&p.alice, &mut p.a, &p.bob).await;
    for version in ["0.1.0", "0.2.0"] {
        for org in [&publisher, &p.org] {
            let up = p.alice.packages().upload(release(version), Some(org));
            let _package = up.await.unwrap();
        }
    }
    let theirs = p.app_of("0.1.0", &p.org).await;
    let own = p.app_of("0.1.0", &publisher).await;
    bind_publisher(&p.alice, &mut p.a, &publisher).await;
    let at = p.alice_at(p.behind).await;
    if let Some(limit) = limit {
        p.node(p.behind).retry_runs_for(limit);
    }
    let held = p.hold_org(p.behind);
    p.unrelated_change("Late").await;
    let orgs = at.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.2.0",
        None,
        None,
        Some(&mut p.a),
    );
    let run = id_of(&run.await.map(wire).unwrap(), "runId");
    let _own = run_when(p, &publisher, &run, "the publisher's own app moved", |r| {
        r.done.contains(&own)
    })
    .await;
    (theirs, own, publisher, run, held)
}

/// A run that finds this node behind an app's organization goes on with the others and comes
/// back to that app: being behind is no failure of the release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_comes_back_to_an_app_whose_organization_was_behind() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (theirs, _own, publisher, run, held) = run_beside_own(&mut p, None).await;
    let node = p.node(p.behind);
    until(EVENTUALLY, "a pass found this node behind", || {
        node.run_passes() > 0
    })
    .await;
    let noted = || {
        p.node(p.c.system_leader())
            .sys(|s| s.apps.records[&theirs].last_upgrade.is_some())
    };
    assert!(!noted(), "a failure noted while behind");
    drop(held);
    let run = run_when(&p, &publisher, &run, "the run finished", |r| r.finished).await;
    assert!(run.failed.is_empty(), "{run:?}");
    assert!(run.done.contains(&theirs), "{run:?}");
}

/// Past a run's last pass an app whose organization stayed behind fails in the run alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_gives_up_on_an_app_whose_organization_stays_behind() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let (theirs, own, publisher, run, held) = run_beside_own(&mut p, Some(Duration::ZERO)).await;
    let run = run_when(&p, &publisher, &run, "the run gave up", |r| r.finished).await;
    assert_eq!(run.failed[&theirs]["code"], "UNAVAILABLE", "{run:?}");
    assert!(run.done.contains(&own), "{run:?}");
    let root = p.node(p.c.system_leader());
    let noted = root.sys(|s| s.apps.records[&theirs].last_upgrade.is_some());
    assert!(!noted, "the release is marked as failing");
    drop(held);
}

/// An upgrade whose app's group did not answer is answered `503`, and marks no failure of the
/// release on the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_that_could_not_be_served_is_no_failure_of_the_release() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    for version in ["0.1.0", "0.2.0"] {
        let up = p.alice.packages().upload(release(version), Some(&p.org));
        let _package = up.await.unwrap();
    }
    let app = json!({
        "name": "a", "package": "com.test.kv", "version": "0.1.0", "org": p.org,
    });
    let app = p.alice.apps().create(typed(app)).await.unwrap().app_id;
    let root = Arc::clone(p.node(p.c.system_leader()));
    let group = root.sys(|s| s.apps.records[&app].group);
    let held: Vec<Held> = (0..3).map(|i| Held::new(p.node(i), group)).collect();
    for i in 0..3 {
        p.node(i).set_request_wait(BRIEF_WAIT);
    }
    let req = Request::new(Method::POST, format!("apps/{app}/upgrade"))
        .json(json!({ "version": "0.2.0" }));
    let e: Result<Value, Error> = p.alice.transport().confirmed(req, &mut p.a).await;
    let noted = root.sys(|s| s.apps.records[&app].last_upgrade.is_some());
    drop(held);
    assert!(e.as_ref().is_err_and(Error::is_unavailable), "{e:?}");
    assert!(!noted, "a failure was noted");
}

/// A call sent while no leader answers is served once one does, as after an ordinary election.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_waits_for_the_next_leader() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let at = p.c.client(p.behind);
    let _s = at.sign_in(&mut p.b).await.unwrap();
    let node = Arc::clone(p.node(p.behind));
    node.hold_leader_indexes(true);
    let elected = async {
        tokio::time::sleep(node.config.read_wait + Duration::from_secs(1)).await;
        node.hold_leader_indexes(false);
    };
    let set = json!({ "key": "k", "value": "v" });
    let (called, ()) = tokio::join!(call_once(&at, &p.app, "set", set), elected);
    assert!(called.is_ok(), "{called:?}");
}

/// A command of the node for an app whose organization is held elsewhere is refused after one wait
/// where nobody answers for the organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_waits_once_for_an_organization_held_elsewhere() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let leader = p.node(p.behind);
    leader.read_org_remotely(&p.org, true);
    leader.hold_confirmed(true);
    let off = json!({ "on": false, "by": "account:a", "epoch": 0 });
    let switch = CallRequest::host(p.app.clone(), "__bytes_egress", off, p.caller());
    let wait = leader.config.read_wait * 2;
    let answer = tokio::time::timeout(wait, leader.call_here(&switch)).await;
    assert!(leader.holds_confirmed(), "it asked");
    leader.hold_confirmed(false);
    let e = answer.expect("one wait").unwrap_err();
    assert!(e.message.contains("could not catch up"), "{e}");
}

/// A gate whose rounds no leader answers says so within one wait, however many it takes: to a call,
/// and to a member's and a visitor's presence request.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_gate_answers_within_one_wait() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let at = p.c.client(p.behind);
    let _s = at.sign_in(&mut p.b).await.unwrap();
    let link = (p.alice.apps())
        .public_link_create(&p.app, None, None, None, None, Some(&mut p.a))
        .await
        .map(wire)
        .unwrap();
    let visitor = p.c.client(p.behind);
    let token = id_of(&link, "token");
    visitor.use_visitor(Visitor::new(&token, [3; 32])).await;
    let node = Arc::clone(p.node(p.behind));
    assert!(node.sys_fresh().await, "it holds the link");
    node.hold_leader_indexes(true);
    let began = Instant::now();
    // The rest is what the request costs beside its gate.
    let limit = node.config.gate_wait() + Duration::from_millis(700);
    let set = json!({ "key": "k", "value": "v" });
    let present = Request::new(Method::GET, format!("apps/{}/presence", p.app));
    let asked = async {
        tokio::join!(
            call_once(&at, &p.app, "set", set),
            at.transport().json(present.clone()),
            visitor.transport().json(present.clone()),
        )
    };
    let answered = tokio::time::timeout(limit * 2, asked).await;
    let took = began.elapsed();
    node.hold_leader_indexes(false);
    let (called, member, visited) = answered.expect("answered");
    for e in [called, member, visited].map(Result::unwrap_err) {
        assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    }
    assert!(took < limit, "took {took:?}");
}

/// A request is served only once its caller's session is confirmed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_needs_its_callers_session_confirmed() {
    let brief = |cfg: &mut calimero_node::Config| cfg.read_wait = BRIEF_WAIT;
    let p = Placed::start_with(brief, 0, "fixture-kv", Reach::Org, "member").await;
    let session = p.bob.session().await.unwrap();
    let group = session_group(refresh_shard(&session.refresh_token).unwrap());
    let set = || call_once(&p.bob, &p.app, "set", json!({ "key": "k", "value": "v" }));
    let me = || async {
        let me = Request::new(Method::GET, "auth/me".to_owned());
        p.bob.transport().json(me).await
    };
    let silence = |on: bool| {
        for n in &p.c.nodes {
            calimero_node::testing::silence_raft(&n.node.config.public_url, group, on);
        }
    };
    silence(true);
    // The app's gate has a wait of its own, which `auth/me` has not.
    let refused = tokio::join!(set(), me());
    silence(false);
    for refused in [refused.0, refused.1] {
        assert!(
            refused.as_ref().is_err_and(Error::is_unavailable),
            "{refused:?}"
        );
    }
    let served = eventually(EVENTUALLY, "the call is served", || async { set().await });
    let _served = served.await;
}

/// An organization's group whose leader names no index holds up neither root's rounds nor
/// those of another organization led by the same node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stuck_group_holds_up_no_other_group_of_its_leader() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let through = p.c.system_leader();
    let mut other = String::new();
    for _ in 0..12 {
        other = shared_org(&p.alice, &mut p.a, &p.bob).await;
        let _placed = p.c.follower_of(&other).await;
        if p.node(through).leads_org(&other) {
            break;
        }
    }
    assert!(p.node(through).leads_org(&other));
    let _warm = p.bob.orgs().get(&other, None, None).await.unwrap();
    // Its leader cannot serve a read while it has not applied what the group committed.
    let tenant = p.node(through).sys(|s| s.tenant_groups[&p.org]);
    let held = Held::new(p.node(through), tenant);
    let write = tokio::spawn({
        let (alice, org) = (p.c.client(through), p.org.clone());
        alice.use_session(p.alice.session().await.unwrap()).await;
        async move {
            let team = calimero_client::types::TeamJoin::Invite;
            let _made = alice.orgs().team_create(&org, "Other", team, None).await;
        }
    });
    until(EVENTUALLY, "the group committed the write", || {
        calimero_log::testing::apply_waiting(&p.node(through).config.data_dir, tenant)
    })
    .await;
    // Another leader would answer: it has applied the write.
    for i in (0..3).filter(|i| *i != through) {
        let copy = p.node(i).tenant_copy(&p.org).unwrap();
        copy.raft().runtime_config().elect(false);
    }
    let led = || {
        let of = p.node(through).tenant_status(&p.org).unwrap();
        (of.leader, of.term)
    };
    let held_leader = led();
    assert!(p.node(through).leads_org(&p.org), "{held_leader:?}");
    let set = json!({ "key": "k", "value": "v" });
    let mut answers = Vec::new();
    for _ in 0..4 {
        let stuck = call_once(&p.bob, &p.app, "set", set.clone());
        let read = async {
            // Behind the stuck group's round, whose turn it then is.
            tokio::time::sleep(Duration::from_millis(50)).await;
            let began = Instant::now();
            let get = Request::new(Method::GET, format!("orgs/{other}"));
            let got: Result<Value, Error> = p.bob.transport().json(get).await;
            (got.err().map(|e| e.to_string()), began.elapsed())
        };
        tokio::select! {
            read = read => answers.push(read),
            called = stuck => panic!(
                "answered while its group was stuck: {called:?}, leader and term {:?}, held {held_leader:?}",
                led()
            ),
        }
        assert_eq!(led(), held_leader, "its group's leader and term");
    }
    drop(held);
    write.await.unwrap();
    let late = Duration::from_millis(1_800);
    assert!(
        answers.iter().all(|(e, took)| e.is_none() && *took < late),
        "{answers:?}"
    );
    // Its first request named no index: from then on it is asked apart from the others.
    let fastest = answers[1..].iter().map(|(_, took)| *took).min();
    assert!(fastest < Some(Duration::from_millis(300)), "{answers:?}");
}

/// Every route that judges the organization answers `503` on a node behind it, and something
/// else on the same node with nothing held back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn routes_judging_the_organization_answer_503_on_a_node_behind() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    publish(&mut p).await;
    let origin = json!({ "origin": "https://kv.example.com" });
    let (org, app, team) = (&p.org, &p.app, &p.team);
    let post = |path: String, body: Value| Request::new(Method::POST, path).json(body);
    let get = |path: String| Request::new(Method::GET, path);
    let delete = |path: String| Request::new(Method::DELETE, path);
    let requests: Vec<(String, Request)> = vec![
        post(
            format!("orgs/{org}/releases"),
            json!({ "version": "9.9.9" }),
        ),
        post(format!("orgs/{org}/egress"), json!({ "egress": false })),
        post(format!("apps/{app}/egress"), json!({ "egress": false })),
        post(
            format!("orgs/{org}/upgrade-policy"),
            json!({ "policy": null }),
        ),
        get(format!("orgs/{org}/upgrade-policy")),
        get(format!("orgs/{org}/updates")),
        post(
            format!("orgs/{org}/packages/com.test.none/upgrade"),
            json!({ "version": "9.9.9" }),
        ),
        post(
            format!("orgs/{org}/publishers"),
            json!({ "signerId": "s", "publicKey": "p", "signature": "s" }),
        ),
        post(format!("orgs/{org}/invites"), json!({ "role": "member" })),
        post(format!("orgs/{org}/recovery"), json!({ "publicKey": null })),
        post(format!("orgs/{org}/recovery/cancel"), json!({})),
        get(format!("orgs/{org}/apps")),
        delete(format!("orgs/{org}")),
        delete(format!("orgs/{org}/teams/{team}")),
        post(
            format!("apps/{app}/upgrade-policy"),
            json!({ "policy": null }),
        ),
        get(format!("apps/{app}/upgrade-policy")),
        post(
            format!("apps/{app}/upgrade-approvals"),
            json!({ "version": "9.9.9" }),
        ),
        get(format!("apps/{app}/undo")),
        post(format!("apps/{app}/undo"), json!({})),
        get(format!("apps/{app}/public-links")),
        post(format!("apps/{app}/public-links"), json!({})),
        delete(format!("apps/{app}/public-links/none")),
        post(
            format!("apps/{app}/public-links/none"),
            json!({ "maxBodyBytes": 0 }),
        ),
        get(format!("apps/{app}/presence")),
        post(
            format!("apps/{app}/presence"),
            json!({ "seq": 1, "state": "00" }),
        ),
        get(format!("apps/{app}/invites")),
        get(format!("apps/{app}/secrets")),
        post(format!("apps/{app}/jobs/none/cancel"), json!({})),
        get(format!("apps/{app}")),
        get(format!("apps/{app}/usage")),
        get(format!("apps/{app}/attestation?nonce=00")),
        get(format!("apps/{app}/delegations")),
        get(format!("orgs/{org}/backup-key")),
        post(
            format!("orgs/{org}/upgrade"),
            json!({ "package": "com.test.none", "version": "9.9.9" }),
        ),
        get(format!("orgs/{org}/upgrades/none")),
        get("package-origins/com.test.kv".into()),
        post("package-origins/com.test.kv".into(), origin.clone()),
        delete("package-origins/com.test.kv".into()).json(origin.clone()),
        get(format!("apps/{app}/origins")),
        post(format!("apps/{app}/origins"), origin.clone()),
        delete(format!("apps/{app}/origins")).json(origin),
    ]
    .into_iter()
    .map(|r| (format!("{r:?}"), r))
    .collect();
    let bob = p.c.client(p.behind);
    let _s = bob.sign_in(&mut p.b).await.unwrap();
    let ask = || async {
        let sent = requests.iter().map(|(name, req)| {
            let (name, req, bob) = (name.clone(), req.clone(), &bob);
            async move {
                let status = match bob.transport().json(req).await {
                    Err(Error::Api { status, .. }) => status,
                    Err(e) => panic!("{name}: {e}"),
                    Ok(_) => 200,
                };
                (name, status)
            }
        });
        futures_util::future::join_all(sent).await
    };
    let unavailable = |answers: Vec<(String, u16)>, want: bool| -> Vec<(String, u16)> {
        let wrong = answers.into_iter().filter(|(_, s)| (*s == 503) != want);
        wrong.collect()
    };
    let wrong = unavailable(ask().await, false);
    assert!(wrong.is_empty(), "with nothing held back: {wrong:#?}");
    let held = p.hold_org(p.behind);
    p.role("admin").await;
    let wrong = unavailable(ask().await, true);
    assert!(wrong.is_empty(), "judged on a copy behind: {wrong:#?}");
    drop(held);

    // The credential itself is judged on root.
    let held = Held::new(p.node(p.behind), SYSTEM_GROUP);
    let _org = p.alice.orgs().create("Another", None, None).await.unwrap();
    let me = Request::new(Method::GET, "auth/me");
    let me: Result<Value, Error> = bob.transport().json(me).await;
    let e = me.unwrap_err();
    assert!(e.is_unavailable(), "{e}");
    drop(held);
}

/// A change that carries what this node read of the organization is not proposed from a copy
/// behind it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_standing_is_not_read_from_a_copy_behind() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let node = Arc::clone(p.node(p.behind));
    let read = || async {
        let o = node.standing_for_test(&p.org, &[&p.bob_id]).await;
        o.map(|o| o.role(&p.bob_id))
    };
    assert_eq!(read().await, Some(Some(OrgRole::Admin)));
    let held = p.hold_org(p.behind);
    let role = typed(json!("member"));
    let _ok = p
        .alice
        .orgs()
        .set_member(&p.org, &p.bob_id, role, Some(&mut p.a))
        .await
        .unwrap();
    let failures = || calimero_node::metrics::catch_up_failures_of("tenant");
    let before = failures();
    assert_eq!(read().await, None, "behind");
    assert!(failures() > before, "an operator sees which family failed");
    drop(held);
    assert_eq!(read().await, Some(Some(OrgRole::Member)));
}

/// Waiting for the entry node's copy costs a call no round: one on root and one on the
/// organization's group, both at the node it enters.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_costs_one_round_of_each_group() {
    let p = Placed::start(0, "fixture-kv", Reach::Team, "member").await;
    let set = |n: u32| json!({ "key": "k", "value": n.to_string() });
    let org_rounds = || (0..3).map(|i| p.node(i).tenant_rounds(&p.org)).sum::<u64>();
    // The fewest of several: a round of a background task may fall into one.
    let mut fewest = (u64::MAX, u64::MAX);
    for n in 0..5 {
        let before = (rounds(&p.c), org_rounds());
        let ok = call_once(&p.bob, &p.app, "set", set(n)).await;
        assert!(ok.is_ok(), "{ok:?}");
        let used = (rounds(&p.c) - before.0, org_rounds() - before.1);
        fewest = (fewest.0.min(used.0), fewest.1.min(used.1));
    }
    // The organization's leader counts its own confirmation of the entry node's round.
    assert_eq!(fewest, (1, 2));
}

fn publisher_key() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[4; 32])
}

/// `com.test.kv` at `version`: the fixture's code, in a bundle of its own.
pub(crate) fn release(version: &str) -> Vec<u8> {
    let mut wasm = crate::common::component("fixture-kv");
    // An empty custom section named after the version: another bundle, the same code.
    wasm.extend([0, 1 + version.len() as u8, version.len() as u8]);
    wasm.extend(version.as_bytes());
    crate::cluster::mpk("com.test.kv", version, &wasm, &publisher_key())
}

/// Binds the key `com.test.kv` is signed by to `org`, of which `owner` is the owner.
pub(crate) async fn bind_publisher(owner: &Client, pk: &mut SoftAuthenticator, org: &str) {
    let binding = crate::cluster::publisher_binding(owner, &publisher_key(), org).await;
    let bind = Request::new(Method::POST, format!("orgs/{org}/publishers")).json(binding);
    let _bound = owner.transport().confirmed(bind, pk).await.unwrap();
}

/// The code `p.app` runs, published by its organization as `com.test.kv` 0.1.0.
async fn publish(p: &mut Placed) {
    let wasm = crate::common::component("fixture-kv");
    let bundle = crate::cluster::mpk("com.test.kv", "0.1.0", &wasm, &publisher_key());
    let up = p.alice.packages().upload(bundle, Some(&p.org));
    let _package = up.await.unwrap();
    bind_publisher(&p.alice, &mut p.a, &p.org).await;
}

/// What each change to an app's and a package's origins and to the organization's backup key
/// answers `by`: the refusal's status, none when it is made.
async fn changes(p: &Placed, by: &mut SoftAuthenticator) -> Vec<Option<u16>> {
    let (on_app, on_package) = ("https://app.example.com", "https://kv.example.com");
    let (apps, packages, orgs) = (p.bob.apps(), p.bob.packages(), p.bob.orgs());
    let (kv, backup) = ("com.test.kv", "ab".repeat(32));
    let refused = |e: Error| match e {
        Error::Api { status, .. } => status,
        other => panic!("{other:?}"),
    };
    let add = apps.origin_add(&p.app, on_app, None, Some(by)).await;
    let off = apps.origin_remove(&p.app, on_app, Some(by)).await;
    let add_package = packages.origins_add(kv, on_package, None, None, Some(by));
    let add_package = add_package.await;
    let off_package = packages.origins_remove(kv, on_package, Some(by)).await;
    let key = orgs.set_backup_key(&p.org, &backup, Some(by)).await;
    vec![
        add.err().map(refused),
        off.err().map(refused),
        add_package.err().map(refused),
        off_package.err().map(refused),
        key.err().map(refused),
    ]
}

/// The origins of an organization's app and package, and its backup key, are changed by who
/// manages its apps in its own group, whatever root's mirror still says.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn origins_and_the_backup_key_are_judged_on_the_organizations_own_group() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "admin").await;
    let mut b = SoftAuthenticator::new("localhost", crate::harness::ORIGIN);
    std::mem::swap(&mut b, &mut p.b);
    publish(&mut p).await;
    let root = Arc::clone(p.node(p.c.system_leader()));
    let roots_role = |p: &Placed| root.sys(|s| s.orgs.records[&p.org].role(&p.bob_id));

    p.hold_mirrors(true);
    p.role("member").await;
    let made = changes(&p, &mut b).await;
    assert_eq!(roots_role(&p), Some(OrgRole::Admin), "root is behind");
    assert_eq!(made, vec![Some(403); 5], "a member's");

    // The other way about: an admin again, which root's mirror does not know yet.
    p.hold_mirrors(false);
    p.node(p.entry)
        .require_features(&[Feature::CarriedStandings])
        .await
        .unwrap();
    until(EVENTUALLY, "root's mirror has the change", || {
        roots_role(&p) == Some(OrgRole::Member)
    })
    .await;
    p.hold_mirrors(true);
    p.role("admin").await;
    let made = changes(&p, &mut b).await;
    assert_eq!(roots_role(&p), Some(OrgRole::Member), "root is behind");
    p.hold_mirrors(false);
    assert_eq!(made, vec![None; 5], "an admin's");
}

/// With standings carried, a command about an organization that is gone is refused, never sent
/// without one for root's copy to judge.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_about_an_organization_that_is_gone_is_refused() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let node = p.node(p.entry);
    let features = node.require_features(&[Feature::CarriedStandings]);
    features.await.unwrap();
    let answers = [
        node.carries_standing_for_test(&p.org, &p.bob_id).await,
        node.carries_standing_for_test("gone", &p.bob_id).await,
    ];
    assert_eq!(answers, [Ok(true), Err(404)]);
}
