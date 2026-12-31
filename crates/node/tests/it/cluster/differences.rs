//! A difference between an app's replicas is kept in root's log until the operator decides which
//! state was right.

use std::sync::Arc;

use base64::{engine::general_purpose::STANDARD, Engine as _};
use calimero_log::{Comparison, StateDigest};
use calimero_node::node::difference::{Found, Missing};
use calimero_node::node::digests::DigestsAsk;
use calimero_node::node::Node;
use calimero_node::proof::{OperatorProof, Statement, OPERATOR_STATEMENT_SECS};
use calimero_node::system::{DifferenceRecord, Sighting, SystemCmd};
use calimero_node::testing;

use super::raft::write_outside_the_log;
use super::*;
use crate::harness::ops_signed;
use crate::harness::poll::{eventually, until, EVENTUALLY};

const ROW: &[u8] = b"\xffnot-from-the-log";

/// Four nodes, and an app of alice's on three of them.
struct Setup {
    c: Cluster,
    alice: Client,
    pk: SoftAuthenticator,
    app: String,
    group: calimero_log::GroupId,
    leader: usize,
    followers: [usize; 2],
    /// The node the app is not on.
    off: usize,
}

impl Setup {
    /// Dense, never sparse (`CALIMERO_TEST_SPARSE`): it picks the app's replicas and the node off it
    /// among the first nodes.
    async fn new(configure: impl Fn(&mut calimero_node::Config)) -> Self {
        Self::on_nodes(4, configure).await
    }

    /// [`Self::new`] on a cluster of `n` nodes.
    async fn on_nodes(n: usize, configure: impl Fn(&mut calimero_node::Config)) -> Self {
        let c = Cluster::start_dense_with(n as u64, configure).await;
        let (alice, pk) = signed_up(&c, 0, "alice").await;
        let (app, _ctx) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
        // Past the indexes the tests name, where no replica knows its digest any more.
        for i in 0..45 {
            set_through(&alice, &app, "k", &format!("v{i}"))
                .await
                .unwrap();
        }
        let on = |i: &usize| c.nodes[*i].as_ref().unwrap().node.hosted(&app).is_some();
        eventually(
            Duration::from_secs(30),
            "the app is on three nodes",
            || async {
                let on: Vec<usize> = (0..n).filter(on).collect();
                (on.len() == 3 && c.app_leader(&app).is_some())
                    .then_some(())
                    .ok_or(on)
            },
        )
        .await;
        let leader = c.app_leader(&app).unwrap();
        let followers: Vec<usize> = (0..n).filter(on).filter(|i| *i != leader).collect();
        let off = (0..n).find(|i| !on(i)).unwrap();
        let node = &c.nodes[leader].as_ref().unwrap().node;
        let group = node.hosted(&app).unwrap().id();
        Self {
            alice,
            pk,
            group,
            leader,
            followers: followers.try_into().unwrap(),
            off,
            app,
            c,
        }
    }

    fn node(&self, i: usize) -> Arc<Node> {
        Arc::clone(&self.c.nodes[i].as_ref().unwrap().node)
    }

    /// The nodes the app is on, its leader first.
    fn on(&self) -> [usize; 3] {
        [self.leader, self.followers[0], self.followers[1]]
    }

    /// Node `i` notes these digests at `index` and reports them to root.
    async fn noted(&self, i: usize, index: u64, of: &[(usize, u8)]) {
        self.node(i)
            .note_difference(self.group, index, &digests(of));
        let _compared = self.node(i).compare_digests().await;
        assert!(self.unreported(i).is_none(), "node {} reported it", id(i));
    }

    /// What node `i` found and root's log does not have.
    fn unreported(&self, i: usize) -> Option<DifferenceRecord> {
        self.node(i).unreported_differences().remove(&self.group)
    }

    /// What node `i` has on its disk.
    fn stored(&self, i: usize) -> BTreeMap<u64, DifferenceRecord> {
        let rows = (self.node(i).engine).get_node_meta("unreported_differences");
        rows.unwrap().unwrap_or_default()
    }

    /// The open record of the app's group as node `i` applied it, once it caught up.
    async fn open(&self, i: usize) -> Option<DifferenceRecord> {
        assert!(self.node(i).sys_caught_up().await);
        self.node(i).open_differences().remove(&self.group)
    }

    async fn recorded(&self, i: usize) -> Found {
        let node = self.node(i);
        let state = node.recorded_difference(&self.app, self.group, None);
        state.await.found
    }

    async fn state(&self, i: usize) -> Found {
        let node = self.node(i);
        let state = node.difference_state(&self.app, self.group, None);
        state.await.found
    }

    /// The operator's decision sent to node `i`, on the open record as `held` shows it: that the
    /// state of node `right` was right at `index`, or without one that none was.
    #[allow(clippy::result_large_err, reason = "a test reads the refusal")]
    async fn decide_on(
        &self,
        i: usize,
        held: &DifferenceRecord,
        right: Option<(u64, usize)>,
    ) -> Result<Value, calimero_client::Error> {
        let body = self.decision(held, right);
        let path = format!("ops/apps/{}/digest-difference", self.app);
        ops_signed(&ops_at(&self.c, i).await, &path, body).await
    }

    fn decision(&self, held: &DifferenceRecord, right: Option<(u64, usize)>) -> Value {
        match right {
            Some((index, right)) => {
                let of = |s: &&calimero_node::system::Sighting| {
                    s.index == index && s.digest_of(id(right)).is_some()
                };
                let sighting = held.open.iter().find(of).unwrap();
                json!({
                    "group": self.group, "index": index, "seen": sighting.seen(&self.app, self.group),
                    "right": sighting.digest_of(id(right)),
                })
            }
            None => json!({ "group": self.group, "seen": held.seen(self.group) }),
        }
    }

    #[allow(clippy::result_large_err, reason = "a test reads the refusal")]
    async fn decide(
        &self,
        i: usize,
        right: Option<(u64, usize)>,
    ) -> Result<Value, calimero_client::Error> {
        let held = self.open(i).await.unwrap();
        self.decide_on(i, &held, right).await
    }

    /// Node `i` applied a row the others do not have, or has it no more. No call goes between: a
    /// replica takes one made on another state as a conflict, and differs on.
    async fn rows_differ(&mut self, i: usize, differs: bool) {
        self.c.stop(i).await;
        write_outside_the_log(&self.c, i, self.group, |tx| match differs {
            true => tx.put(ROW.to_vec(), b"x".to_vec()),
            false => tx.delete(ROW.to_vec()),
        })
        .await;
        self.c.start_again(i).await;
    }

    async fn moved_to(&self, nodes: &[usize]) {
        self.move_app(&self.app, nodes).await;
    }

    async fn move_app(&self, app: &str, nodes: &[usize]) {
        let target: Vec<u64> = nodes.iter().map(|i| id(*i)).collect();
        let path = format!("ops/apps/{app}/replicas");
        eventually(EVENTUALLY, "the app's leader takes the move", || async {
            let leader = self.c.app_leader(app).ok_or("no leader".to_owned())?;
            let ops = ops_at(&self.c, leader).await;
            let moved = ops_signed(&ops, &path, json!({ "replicas": target })).await;
            moved.map_err(|e| e.to_string())
        })
        .await;
    }

    /// Have the node that leads root among the app's replicas, or not.
    async fn on_roots_leader(&mut self, wanted: bool) {
        let root = system_leader(&self.c).await;
        let on = self.on();
        if on.contains(&root) == wanted {
            return;
        }
        let nodes = if wanted {
            [root, on[0], on[1]]
        } else {
            on.map(|i| if i == root { self.off } else { i })
        };
        self.moved_to(&nodes).await;
        until(EVENTUALLY, "the app moved", || {
            let on = |i: usize| self.node(i).hosted(&self.app).is_some();
            self.c.app_leader(&self.app).is_some()
                && (0..self.c.nodes.len()).all(|i| on(i) == nodes.contains(&i))
        })
        .await;
        let mut all = 0..self.c.nodes.len();
        self.off = all.find(|i| !nodes.contains(i)).unwrap();
        self.leader = self.c.app_leader(&self.app).unwrap();
        let followers: Vec<usize> = nodes.into_iter().filter(|i| *i != self.leader).collect();
        self.followers = followers.try_into().unwrap();
    }

    /// Restore the app from a backup of now, into a new group.
    async fn restored(&self) {
        let ops = ops_at(&self.c, self.c.app_leader(&self.app).unwrap()).await;
        let _backed_up = ops.ops().backup(Some(true)).await.unwrap();
        let path = format!("ops/apps/{}/restore", self.app);
        let _restored = ops_signed(&ops, &path, json!({})).await.unwrap();
        self.left_its_group().await;
    }

    async fn left_its_group(&self) {
        until(EVENTUALLY, "every node knows the app's new group", || {
            let left = |n: &Arc<Node>| n.sys(|s| s.apps.records[&self.app].group) != self.group;
            (0..self.c.nodes.len()).all(|i| left(&self.node(i)))
        })
        .await;
    }

    async fn metric(&self, i: usize, name: &str) -> String {
        let text = ops_at(&self.c, i).await.ops().metrics().await.unwrap();
        let line = text
            .lines()
            .find_map(|l| l.strip_prefix(&format!("{name} ")));
        line.unwrap().to_owned()
    }

    async fn differences(&self, i: usize) -> Value {
        let ops = ops_at(&self.c, i).await;
        ops.ops().differences().await.map(wire).unwrap()
    }

    /// Have every node refuse a report another one forwards to it, or none. For good: a write that
    /// is only unavailable is tried again for ten seconds.
    fn refuse_reports(&self, on: bool) {
        for url in &self.c.urls {
            let refused: testing::WriteFilter = |cmd| {
                let report = matches!(cmd, SystemCmd::ReportDifference { .. });
                report.then(|| calimero_node::error::ApiError::forbidden("the test refuses it"))
            };
            testing::refuse_writes(url, on.then_some(refused));
        }
    }

    /// A node that keeps the app and does not lead root, whose reports go to another node.
    async fn reporter(&self) -> usize {
        let leads = system_leader(&self.c).await;
        self.on().into_iter().find(|i| *i != leads).unwrap()
    }

    /// Compare on the leader until `peer`'s state compares as `differs` says.
    async fn compared(&self, peer: usize, differs: bool) {
        let what = format!("a comparison with node {}: {differs}", peer + 1);
        eventually(Duration::from_secs(30), &what, || async {
            let found = self.node(self.leader).compare_digests().await;
            let of_peer = |x: &&calimero_node::node::digests::Compared| {
                x.group == self.group && x.peer == id(peer)
            };
            let outcome = found.iter().find(of_peer).map(|x| x.outcome);
            match outcome {
                Some(Comparison::Differ { .. }) if differs => Ok(()),
                Some(Comparison::Agree { .. }) if !differs => Ok(()),
                other => Err(other),
            }
        })
        .await;
    }
}

fn id(i: usize) -> u64 {
    i as u64 + 1
}

fn digests(of: &[(usize, u8)]) -> BTreeMap<u64, StateDigest> {
    of.iter()
        .map(|(i, d)| (id(*i), StateDigest::from_bytes(&[*d; 32])))
        .collect()
}

/// A replica whose rows differ is named on every node with the two that agree. The difference
/// outlasts a restart and the replicas agreeing again, and closes everywhere with the operator's
/// decision, which says that it proves nothing. Once the replica agreed again after that, its next
/// difference is a new one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_between_replicas_is_kept_until_the_operator_decides() {
    let mut s = Setup::new(|_| {}).await;
    // Root's leader confirms the difference, so it stays up.
    s.on_roots_leader(true).await;
    let root = system_leader(&s.c).await;
    let [mut wrong, mut other] = s.followers;
    if wrong == root {
        (wrong, other) = (other, wrong);
    }
    for differs in [true, false] {
        s.rows_differ(wrong, differs).await;
        s.compared(wrong, differs).await;
        for i in 0..4 {
            let held = s.open(i).await.unwrap();
            assert_eq!(held.open.len(), 1, "{held:?}");
            let sides: Vec<_> = held.open[0].sides.values().cloned().collect();
            assert_eq!(sides.len(), 2);
            assert!(
                sides.contains(&[id(s.leader), id(other)].into()),
                "{sides:?}"
            );
            assert!(sides.contains(&[id(wrong)].into()), "{sides:?}");
            assert!(s.node(i).differs(s.group));
            assert_eq!(s.recorded(i).await, Found::Open);
            assert!(s.stored(i).is_empty(), "root's log has it");
        }
    }
    s.c.stop(other).await;
    s.c.start_again(other).await;
    assert_eq!(
        s.recorded(other).await,
        Found::Open,
        "it outlasts a restart"
    );

    let shown = s.differences(s.off).await;
    let item = &shown["items"][0];
    assert_eq!(
        (&item["app"], &item["group"]),
        (&json!(s.app), &json!(s.group))
    );
    let flags = ["current", "logged", "full"].map(|f| item[f].clone());
    assert_eq!(flags, [json!(true), json!(true), json!(false)]);
    let sighting = &item["sightings"][0];
    assert_eq!(sighting["sides"][1]["nodes"], json!([id(wrong)]), "{shown}");
    assert_eq!(sighting["reported"][0]["node"], id(s.leader));
    assert_eq!(s.metric(s.off, "calimero_apps_differing").await, "1");

    let index = sighting["index"].as_u64().unwrap();
    let decided = s.decide(s.off, Some((index, s.leader))).await.unwrap();
    assert_eq!(decided["replace"], json!([id(wrong)]), "{decided}");
    assert_eq!(decided["proven"], false);
    for i in 0..4 {
        assert_eq!(s.open(i).await, None);
        assert!(matches!(s.recorded(i).await, Found::Closed { .. }));
    }
    assert_eq!(s.metric(s.off, "calimero_apps_differing").await, "0");

    set_through(&s.alice, &s.app, "later", "v").await.unwrap();
    eventually(EVENTUALLY, "the agreement is logged", || async {
        let _compared = s.node(s.leader).compare_digests().await;
        let settled = s
            .node(s.leader)
            .sys(|r| r.apps.differences[&s.group].settled.clone());
        settled[&id(wrong)].again_after.ok_or(settled)
    })
    .await;
    assert!(s.open(s.leader).await.is_none());
    s.rows_differ(wrong, true).await;
    s.compared(wrong, true).await;
    assert!(s.open(s.leader).await.is_some(), "a new difference");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_outlasts_a_move_off_the_node_that_leads_root() {
    let mut s = Setup::on_nodes(6, |_| {}).await;
    s.on_roots_leader(true).await;
    outlasts_a_move_and_a_restore(s).await;
}

/// Root's leader takes the report of a node that left the app, though it cannot check it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_outlasts_a_move_onto_the_node_that_leads_root() {
    let mut s = Setup::on_nodes(6, |_| {}).await;
    s.on_roots_leader(false).await;
    outlasts_a_move_and_a_restore(s).await;
}

/// A difference outlasts a move of the whole app, also one only the leader it was moved off knew:
/// that node keeps it until root takes it. Then no state can be named right, and that none was
/// right is taken once the app was restored into another group.
async fn outlasts_a_move_and_a_restore(mut s: Setup) {
    let by = s.reporter().await;
    let others: Vec<usize> = s.on().into_iter().filter(|i| *i != by).collect();
    s.refuse_reports(true);
    let three = digests(&[(by, 1), (others[0], 1), (others[1], 9)]);
    s.node(by).note_difference(s.group, 5, &three);
    let _compared = s.node(by).compare_digests().await;
    assert!(s.unreported(by).is_some(), "root did not take it");
    let shown = s.differences(by).await;
    assert_eq!(shown["items"][0]["logged"], false, "{shown}");
    assert_eq!(s.recorded(by).await, Found::Open);
    assert_eq!(
        s.recorded(others[0]).await,
        Found::Never,
        "nobody else knows"
    );

    let new: Vec<usize> = (0..6).filter(|i| !s.on().contains(i)).collect();
    s.moved_to(&new).await;
    until(EVENTUALLY, "the old leader dropped the app", || {
        !s.node(by).engine.hosts(s.group)
    })
    .await;
    let _compared = s.node(by).compare_digests().await;
    assert!(s.unreported(by).is_some(), "it is no replica any more");
    s.c.stop(by).await;
    s.c.start_again(by).await;
    s.refuse_reports(false);
    eventually(EVENTUALLY, "root has it", || async {
        let _compared = s.node(by).compare_digests().await;
        s.open(new[0]).await.ok_or(s.stored(by))
    })
    .await;
    assert!(s.stored(by).is_empty());
    let shown = s.differences(new[0]).await;
    let sighting = &shown["items"][0]["sightings"][0];
    assert_eq!(sighting["confirmed"], json!([]), "{shown}");
    for i in 0..6 {
        assert_eq!(s.recorded(i).await, Found::Open, "node {}", id(i));
    }

    s.leader = s.c.app_leader(&s.app).unwrap();
    let refused = s.decide(new[0], Some((5, by))).await.unwrap_err();
    assert_eq!(refused.code(), Some("RIGHT_SIDE_LEFT"), "{refused}");
    let refused = s.decide(new[0], None).await.unwrap_err();
    assert_eq!(refused.code(), Some("STILL_IN_GROUP"), "{refused}");
    s.restored().await;
    let shown = s.differences(by).await;
    assert_eq!(shown["items"][0]["current"], false, "{shown}");
    assert_eq!(s.metric(by, "calimero_apps_differing").await, "1");
    assert_eq!(s.recorded(by).await, Found::Open);
    let decided = s.decide(by, None).await.unwrap();
    assert_eq!(decided["replace"], json!([]), "{decided}");
    assert!(matches!(s.recorded(by).await, Found::Closed { .. }));
}

/// An undo puts the app into a new group, and a difference in the one it left stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_outlasts_an_undo() {
    let mut s = Setup::new(|_| {}).await;
    let next = s.alice.packages().bundle_put(variant(&kv_wasm(), "v2"));
    let next = next.await.unwrap().hash;
    let to = typed(json!({ "bundle": next }));
    let _up = (s.alice.apps().upgrade(&s.app, to, Some(&mut s.pk)).await).unwrap();
    s.leader = s.c.app_leader(&s.app).unwrap();
    s.group = s.node(s.leader).hosted(&s.app).unwrap().id();
    let other = s.on().into_iter().find(|i| *i != s.leader).unwrap();
    s.noted(s.leader, 5, &[(s.leader, 1), (other, 9)]).await;
    let undone = s
        .alice
        .apps()
        .undo(&s.app, None, None, Some(&mut s.pk))
        .await;
    assert_eq!(undone.map(wire).unwrap()["restored"], true);
    s.left_its_group().await;
    for i in 0..4 {
        assert_eq!(s.recorded(i).await, Found::Open, "node {}", id(i));
    }
    let shown = s.differences(s.off).await;
    assert_eq!(shown["items"][0]["current"], false, "{shown}");
    let decided = s.decide(s.off, Some((5, s.leader))).await.unwrap();
    assert_eq!(decided["replace"], json!([]), "none is left there");
    for i in 0..4 {
        assert!(matches!(s.recorded(i).await, Found::Closed { .. }));
        let shown = s.differences(i).await;
        assert_eq!(shown["items"], json!([]), "of any group of the app");
    }
}

/// What a follower found reaches the leader, and a second difference stays beside the first: each
/// is decided on its own, as the operator saw it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_difference_is_decided_as_the_operator_saw_it() {
    let s = Setup::new(|_| {}).await;
    let ([a, b], l) = (s.followers, s.leader);
    let path = format!("ops/apps/{}/digest-difference", s.app);
    let body = json!({ "group": s.group, "index": 5, "seen": "", "right": "" });
    let ops = ops_at(&s.c, a).await;
    let none = ops_signed(&ops, &path, body).await.unwrap_err();
    assert_eq!(none.code(), Some("NO_DIFFERENCE"), "{none}");

    s.noted(a, 5, &[(a, 1), (b, 9)]).await;
    let first = s.open(l).await.unwrap();
    s.noted(l, 5, &[(l, 1), (b, 9)]).await;
    s.noted(l, 21, &[(l, 1), (a, 9), (b, 1)]).await;
    let refused = s.decide_on(l, &first, Some((5, a))).await.unwrap_err();
    assert_eq!(refused.code(), Some("DIFFERENCE_CHANGED"), "{refused}");

    let held = s.open(l).await.unwrap();
    let real = json!({ "group": s.group, "index": 5, "seen": held.open[0].seen(&s.app, s.group),
        "right": held.open[0].digest_of(id(l)) });
    let mut stale = real.clone();
    stale["seen"] = first.open[0].seen(&s.app, s.group).into();
    let unsigned = Request::new(Method::POST, path.as_str()).json(stale);
    let changed = ops.transport().json(unsigned).await.unwrap_err();
    assert_eq!(
        changed.code(),
        Some("DIFFERENCE_CHANGED"),
        "before a signature: {changed}"
    );
    let unsigned = Request::new(Method::POST, path.as_str()).json(real.clone());
    let unsigned = ops.transport().json(unsigned).await.unwrap_err();
    assert_eq!(unsigned.code(), Some("OPERATOR_SIGNATURE_REQUIRED"));
    let anyone = Request::new(Method::POST, path).json(real);
    let anyone = s.alice.transport().json(anyone).await.unwrap_err();
    assert_eq!(anyone.code(), Some("FORBIDDEN"), "{anyone}");

    let decided = s.decide(l, Some((5, l))).await.unwrap();
    assert_eq!(decided["replace"], json!([id(b)]));
    assert_eq!(s.recorded(l).await, Found::Open, "the second one");
    let decided = s.decide(l, Some((21, l))).await.unwrap();
    assert_eq!(decided["replace"], json!([id(a)]));
    assert!(matches!(s.recorded(l).await, Found::Closed { .. }));

    // Found late at a lower index: root notes from where on.
    s.noted(l, 3, &[(l, 1), (a, 9)]).await;
    assert!(s.node(l).sys_caught_up().await);
    let from = s.node(l).sys(|x| x.apps.differences[&s.group].from);
    assert_eq!(from, Some(3));
}

/// A node reports in its own name what it was a voter for, and a replica that hears it checks the
/// index and its own digest. One that left the app is heard where that replica bears it out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_report_is_checked_by_the_replica_that_hears_it() {
    let s = Setup::new(|_| {}).await;
    let ([a, b], l) = (s.followers, s.leader);
    let ask = DigestsAsk {
        groups: vec![s.group],
        ..DigestsAsk::default()
    };
    let ours = s.node(l).digests_for(id(a), &ask).await.groups[&s.group]
        .digests
        .clone();
    let (index, true_digest) = (ours.applied.index, ours.applied.digest.to_string());
    let (other, false_digest) = ("11".repeat(32), "22".repeat(32));
    let send = |from: usize, by: usize, index: u64, of_l: Option<&str>| {
        let mut digests = BTreeMap::from([(id(by), other.clone()), (id(b), "33".repeat(32))]);
        if let Some(d) = of_l {
            let _new = digests.insert(id(l), d.to_owned());
        }
        let cmd = SystemCmd::ReportDifference {
            app_id: s.app.clone(),
            group: s.group,
            index,
            version: calimero_log::DIGEST_VERSION,
            digests,
            more: false,
            founding: None,
            agreed: BTreeMap::new(),
            confirmed: Some(id(by)),
            by: id(by),
            at: 0,
        };
        let (node, to) = (s.node(from), s.c.urls[l].clone());
        async move {
            let sent = node.peer_post(&to, "internal/system", &cmd).await;
            sent.map_or_else(|e| e.to_string(), |_| "taken".to_owned())
        }
    };
    let truth = Some(true_digest.as_str());
    // Past the checks a node that does not lead root says so.
    let heard = |said: &str| {
        said == "taken"
            || !["own name", "voter", "another state"]
                .iter()
                .any(|w| said.contains(w))
    };
    let said = send(a, b, index, truth).await;
    assert!(said.contains("own name"), "{said}");
    let said = send(a, a, u64::MAX, truth).await;
    assert!(heard(&said), "it may be behind: {said}");
    let said = send(a, a, index, Some(&false_digest)).await;
    assert!(said.contains("another state"), "{said}");
    let said = send(s.off, s.off, index, None).await;
    assert!(said.contains("no voter"), "{said}");
    let said = send(s.off, s.off, index, Some(&false_digest)).await;
    assert!(said.contains("another state"), "{said}");
    let said = send(s.off, s.off, index, truth).await;
    assert!(heard(&said), "{said}");
    let said = send(s.off, s.off, 5, None).await;
    assert!(heard(&said), "nobody here knows that index: {said}");
    let said = send(a, a, index, truth).await;
    assert!(heard(&said), "{said}");

    let agreed = SystemCmd::NoteAgreement {
        group: s.group,
        index,
        nodes: [id(b)].into(),
        by: id(s.off),
    };
    let node = s.node(s.off);
    let said = node.peer_post(&s.c.urls[l], "internal/system", &agreed);
    let said = said.await.unwrap_err().to_string();
    assert!(said.contains("no voter"), "{said}");
}

/// A report root's leader refuses stays with the node that made it and holds up no other app's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_report_holds_up_no_other_apps() {
    let mut s = Setup::new(|_| {}).await;
    s.on_roots_leader(true).await;
    let root = system_leader(&s.c).await;
    let by = s.reporter().await;
    let third = s
        .on()
        .into_iter()
        .find(|i| ![root, by].contains(i))
        .unwrap();
    let (other, _ctx) = deploy(&s.alice, "other", kv_wasm(), json!({})).await;
    let next = s.node(by).sys(|s| s.apps.records[&other].group);
    assert!(next > s.group, "it is reported after the first");
    let hosts = |i: usize| s.node(i).hosted(&other).is_some();
    if !s.on().into_iter().all(hosts) {
        s.move_app(&other, &s.on()).await;
    }
    until(EVENTUALLY, "both apps are on the same nodes", || {
        s.on().into_iter().all(hosts) && !hosts(s.off) && s.c.app_leader(&other).is_some()
    })
    .await;

    let of_root = DigestsAsk {
        groups: vec![s.group],
        ..DigestsAsk::default()
    };
    let ours = s.node(root).digests_for(id(by), &of_root).await.groups[&s.group]
        .digests
        .applied;
    let not_so = digests(&[(by, 1), (root, 9)]);
    s.node(by).note_difference(s.group, ours.index, &not_so);
    s.node(by)
        .note_difference(next, 1, &digests(&[(by, 1), (third, 9)]));
    assert_eq!(s.stored(by).len(), 2);
    let _compared = s.node(by).compare_digests().await;
    let waits: Vec<u64> = s.stored(by).into_keys().collect();
    assert_eq!(waits, [s.group]);

    // What root's leader can bear out it does, whatever the report says of that itself.
    let (one, two, three) = ("44".repeat(32), "99".repeat(32), "55".repeat(32));
    for (index, own, of_root, confirmed) in [
        (5, &one, &one, false),
        (ours.index, &two, &ours.digest.to_string(), true),
        (1_000_000, &one, &three, false),
    ] {
        let cmd = SystemCmd::ReportDifference {
            app_id: s.app.clone(),
            group: s.group,
            index,
            version: calimero_log::DIGEST_VERSION,
            digests: [
                (id(by), own.clone()),
                (id(root), of_root.clone()),
                (id(third), two.clone()),
            ]
            .into(),
            more: false,
            founding: None,
            agreed: BTreeMap::new(),
            confirmed: Some(id(by)),
            by: id(by),
            at: 0,
        };
        let node = s.node(by);
        let sent = node.peer_post(&s.c.urls[root], "internal/system", &cmd);
        let _taken = sent.await.unwrap();
        let open = s.open(root).await.unwrap().open;
        let sighting = open.iter().find(|o| o.index == index).unwrap();
        let by_root = confirmed.then(|| id(root)).into_iter().collect();
        assert_eq!(sighting.confirmed, by_root, "at index {index}");
    }
}

/// Below the cluster version that records differences the node that found one keeps it and nothing
/// is known of the others; it is recorded once the last node runs the release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_is_recorded_from_its_cluster_version_on() {
    let old = std::sync::OnceLock::new();
    let s = Setup::new(|cfg| {
        let old = old.get_or_init(|| cfg.public_url.clone());
        if *old == cfg.public_url {
            testing::advertise_cluster_version(old, Some("1.0.15"));
        }
    })
    .await;
    let ([a, b], l) = (s.followers, s.leader);
    let _compared = s.node(l).compare_digests().await;
    assert_eq!(s.recorded(l).await, Found::NotKnown);
    assert_eq!(s.state(l).await, Found::NotKnown);
    s.node(l)
        .note_difference(s.group, 5, &digests(&[(l, 1), (a, 9)]));
    let _compared = s.node(l).compare_digests().await;
    assert_eq!(s.stored(l).len(), 1);
    assert_eq!(s.recorded(l).await, Found::Open);
    assert_eq!(s.recorded(b).await, Found::NotKnown);
    let shown = s.differences(l).await;
    assert_eq!(
        (&shown["recorded"], &shown["items"][0]["logged"]),
        (&json!(false), &json!(false))
    );
    let path = format!("ops/apps/{}/digest-difference", s.app);
    let body = json!({ "group": s.group, "index": 5, "seen": "", "right": "" });
    let refused = ops_signed(&ops_at(&s.c, l).await, &path, body)
        .await
        .unwrap_err();
    assert_eq!(refused.code(), Some("FEATURE_NOT_ACTIVE"), "{refused}");

    testing::advertise_cluster_version(old.get().unwrap(), None);
    eventually(EVENTUALLY, "root has it", || async {
        let _compared = s.node(l).compare_digests().await;
        s.open(b).await.ok_or(s.stored(l))
    })
    .await;
    assert!(s.stored(l).is_empty());
}

/// Root does not know which groups an app left below the version, and refuses a report on one: the
/// operator ends it on the node that found it, and every node knows then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_in_a_group_left_before_the_version_is_ended_where_it_was_found() {
    let old = std::sync::OnceLock::new();
    let s = Setup::new(|cfg| {
        let old = old.get_or_init(|| cfg.public_url.clone());
        if *old == cfg.public_url {
            testing::advertise_cluster_version(old, Some("1.0.15"));
        }
    })
    .await;
    let ([a, _], l) = (s.followers, s.leader);
    s.node(l)
        .note_difference(s.group, 5, &digests(&[(l, 1), (a, 9)]));
    s.restored().await;
    testing::advertise_cluster_version(old.get().unwrap(), None);
    eventually(EVENTUALLY, "root records differences", || async {
        let _compared = s.node(l).compare_digests().await;
        let shown = s.differences(l).await;
        (shown["recorded"] == true).then_some(()).ok_or(shown)
    })
    .await;
    let _compared = s.node(l).compare_digests().await;
    let shown = s.differences(l).await;
    let item = &shown["items"][0];
    assert_eq!(
        (&item["current"], &item["logged"]),
        (&json!(false), &json!(false)),
        "{shown}"
    );
    let held = s.stored(l)[&s.group].clone();
    let elsewhere = s.decide_on(a, &held, None).await.unwrap_err();
    assert_eq!(elsewhere.code(), Some("NO_DIFFERENCE"), "{elsewhere}");
    let _decided = s.decide_on(l, &held, None).await.unwrap();
    assert!(s.stored(l).is_empty());
    for i in 0..4 {
        assert!(matches!(s.recorded(i).await, Found::Closed { .. }));
        assert_eq!(s.differences(i).await["items"], json!([]));
    }
}

/// Nothing is known of an app before its leader compared itself with every voter: the leader names
/// who is missing. What is recorded is known on any node that caught up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_knows_of_no_difference_only_after_comparing_with_every_voter() {
    let s = Setup::new(|_| {}).await;
    let mut l = s.leader;
    let root = system_leader(&s.c).await;
    let b = s.followers.into_iter().find(|i| *i != root).unwrap();
    assert_eq!(s.state(l).await, Found::NotKnown, "not compared yet");
    assert_eq!(s.recorded(l).await, Found::Never);
    let refuses = s.node(b).config.data_dir.clone();
    testing::refuse_digests(&refuses, true);
    let _compared = s.node(l).compare_digests().await;
    assert_eq!(s.state(l).await, Found::NotKnown);
    let waiting = s.node(l).apps_not_compared();
    assert_eq!(waiting.len(), 1);
    assert_eq!(waiting[0].missing, [(id(b), Missing::NoDigests)].into());
    let shown = s.differences(l).await;
    let missing = &shown["notCompared"][0]["missing"];
    assert_eq!(
        *missing,
        json!([{ "node": id(b), "why": "noDigests" }]),
        "{shown}"
    );
    assert_eq!(
        s.metric(l, "calimero_apps_not_compared").await,
        "0",
        "not for an hour"
    );
    testing::refuse_digests(&refuses, false);
    // Another may lead by now.
    l = eventually(EVENTUALLY, "the leader compared every voter", || async {
        let leader = s.c.app_leader(&s.app).ok_or(None)?;
        let _compared = s.node(leader).compare_digests().await;
        let found = s.state(leader).await;
        (found == Found::Never).then_some(leader).ok_or(Some(found))
    })
    .await;
    let a = s.on().into_iter().find(|i| *i != l).unwrap();
    assert!(s.node(l).apps_not_compared().is_empty());
    assert_eq!(
        s.state(a).await,
        Found::NotKnown,
        "it does not lead the app"
    );

    // Root may elect another leader too, and nothing is known until then.
    let node = s.node(s.off);
    let index = eventually(EVENTUALLY, "root answers", || async {
        let state = node.recorded_difference(&s.app, s.group, None).await;
        state.root_index.ok_or(state)
    })
    .await;
    assert_eq!(s.recorded(a).await, Found::Never);
    let again = node.recorded_difference(&s.app, s.group, Some(index)).await;
    assert_eq!((again.found, again.root_index), (Found::Never, Some(index)));
    let ahead = node
        .recorded_difference(&s.app, s.group, Some(u64::MAX))
        .await;
    assert_eq!((ahead.found, ahead.root_index), (Found::NotKnown, None));
    let unknown = node
        .recorded_difference("no-such-app", s.group, Some(index))
        .await;
    assert_eq!(unknown.found, Found::NotKnown);

    let (other, _ctx) = deploy(&s.alice, "other", kv_wasm(), json!({})).await;
    s.noted(l, 5, &[(l, 1), (a, 9)]).await;
    let mixed = s.node(l).recorded_difference(&other, s.group, None).await;
    assert_eq!(mixed.found, Found::NotKnown, "another app's group");
}

/// The records of an app go with it, and what a node found of it and could not report too, once
/// it hosts the app no more; until then the node keeps it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_goes_with_its_app() {
    let s = Setup::new(|_| {}).await;
    let by = s.reporter().await;
    let other = s.on().into_iter().find(|i| *i != by).unwrap();
    let alike = digests(&[(by, 1), (other, 1)]);
    s.node(by).note_difference(s.group, 5, &alike);
    s.node(by)
        .note_difference(s.group + 1_000, 5, &digests(&[(by, 1), (other, 9)]));
    assert!(s.stored(by).is_empty(), "no difference, and no app's group");
    s.noted(by, 5, &[(by, 1), (other, 9)]).await;
    s.refuse_reports(true);
    s.node(by)
        .note_difference(s.group, 21, &digests(&[(by, 9), (other, 1), (s.off, 1)]));
    let _compared = s.node(by).compare_digests().await;
    assert_eq!(s.stored(by).len(), 1);
    let _gone = s.alice.apps().delete(&s.app).await.unwrap();
    eventually(EVENTUALLY, "it goes with the app", || async {
        let _compared = s.node(by).compare_digests().await;
        let kept = s.stored(by);
        kept.is_empty().then_some(()).ok_or(kept)
    })
    .await;
    s.refuse_reports(false);
    assert!(s.open(by).await.is_none());
    assert_eq!(s.recorded(by).await, Found::NotKnown);
}

/// A difference the disk did not take is written by the next pass, though the replicas agree by
/// then, and one no other replica answers about is kept as the comparison found it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_the_disk_did_not_take_is_written_again() {
    let mut s = Setup::new(|_| {}).await;
    let by = s.reporter().await;
    let other = s.on().into_iter().find(|i| *i != by).unwrap();
    s.refuse_reports(true);
    let node = s.node(by);
    let data = node.config.data_dir.clone();
    testing::fail_differences(&data, true);
    node.note_difference(s.group, 5, &digests(&[(by, 1), (other, 9)]));
    assert!(node.differs(s.group), "it is known until a restart");
    assert!(s.stored(by).is_empty());
    testing::fail_differences(&data, false);
    let _agree = node.compare_digests().await;
    assert_eq!(s.stored(by)[&s.group].open.len(), 1);
    // Beside one this node had no part in, which nobody could decide on.
    let mut stored = s.stored(by);
    let foreign = [(id(other), "01".repeat(32)), (id(s.off), "09".repeat(32))];
    let foreign = Sighting::of(7, calimero_log::DIGEST_VERSION, &foreign.into());
    let record = stored.get_mut(&s.group).unwrap();
    record.open.push(foreign.unwrap());
    #[allow(clippy::disallowed_methods, reason = "a test may block its thread")]
    let stored = (node.engine).put_node_meta("unreported_differences", &stored);
    stored.unwrap();
    drop(node);
    s.c.stop(by).await;
    s.c.start_again(by).await;
    assert!(s.node(by).differs(s.group), "it outlasts a restart");
    assert_eq!(s.unreported(by).unwrap().open.len(), 1);
    let _compared = s.node(by).compare_digests().await;
    assert_eq!(s.stored(by)[&s.group].open.len(), 1);

    // More than a record keeps: root's says so too.
    for i in (17..40_u64).filter(|i| *i != 32) {
        let nodes = digests(&[(by, 1), (20 + usize::try_from(i).unwrap(), 9)]);
        s.node(by).note_difference(s.group, i, &nodes);
    }
    assert!(s.unreported(by).unwrap().full);
    s.refuse_reports(false);
    eventually(EVENTUALLY, "root has them", || async {
        let _compared = s.node(by).compare_digests().await;
        s.unreported(by).map_or(Ok(()), Err)
    })
    .await;
    let held = s.open(s.off).await.unwrap();
    assert_eq!((held.open.len(), held.full), (16, true));
    assert_eq!(s.metric(s.off, "calimero_differences_full").await, "1");
}

/// A difference the other replicas do not answer about is kept as the comparison found it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_nobody_else_answers_about_names_the_two_compared() {
    let mut s = Setup::new(|_| {}).await;
    let [wrong, _] = s.followers;
    s.rows_differ(wrong, true).await;
    for i in 0..4 {
        testing::answer_no_difference(&s.node(i).config.data_dir, true);
    }
    s.compared(wrong, true).await;
    let held = s.open(s.leader).await.unwrap();
    let nodes: Vec<u64> = held.open[0].digests().into_keys().collect();
    let mut two = vec![id(s.leader), id(wrong)];
    two.sort_unstable();
    assert_eq!(nodes, two);
}

/// Root applies this decision, so its statement is good by root's time too, also where that is
/// ahead of the organization's and of the clocks.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_is_decided_when_roots_time_is_ahead() {
    let s = Setup::new(|_| {}).await;
    let ([a, b], l) = (s.followers, s.leader);
    s.noted(a, 5, &[(a, 1), (b, 9)]).await;
    s.noted(l, 5, &[(l, 1), (b, 9)]).await;
    // A decision a node took whose clock is three days ahead.
    let at = calimero_node::types::now_secs() + 3 * OPERATOR_STATEMENT_SECS;
    let args = json!({ "allowed": true });
    let expires = at + OPERATOR_STATEMENT_SECS;
    let statement = Statement::for_operator("cluster", "__set_joint_accounts", &args, expires);
    let signature = crate::harness::operator_sign(&statement.operator_message(&s.c.name));
    let proof = json!(OperatorProof {
        statement,
        signature: hex::encode(signature),
        at,
    });
    let ahead = SystemCmd::SetJointAccounts {
        allowed: true,
        proof,
    };
    let _ok = s.node(l).sys_write(&ahead).await.unwrap();

    // Signed as the node states it, under the expiry the node names.
    let mut body = s.decision(&s.open(l).await.unwrap(), Some((5, l)));
    let path = format!("ops/apps/{}/digest-difference", s.app);
    let ops = ops_at(&s.c, l).await;
    let send = |body: Value| (ops.transport()).json(Request::new(Method::POST, &path).json(body));
    let asked = send(body.clone()).await.unwrap_err();
    let stated = asked.details().unwrap();
    let message = STANDARD
        .decode(stated["message"].as_str().unwrap())
        .unwrap();
    let signature = hex::encode(crate::harness::operator_sign(&message));
    body["operatorProof"] = json!({ "nonce": stated["nonce"], "signature": signature });
    let _decided = send(body).await.unwrap();
}
