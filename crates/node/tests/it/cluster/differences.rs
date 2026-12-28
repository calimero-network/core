//! A difference between an app's replicas is kept on each of them until the operator decides which
//! is right.

use std::sync::Arc;

use calimero_log::{Comparison, StateDigest};
use calimero_node::node::difference::{Difference, DifferencesTold};
use calimero_node::node::Node;

use super::raft::write_outside_the_log;
use super::*;
use crate::harness::ops_signed;
use crate::harness::poll::eventually;

const ROW: &[u8] = b"\xffnot-from-the-log";

/// Four nodes, and an app of alice's on three of them.
struct Setup {
    c: Cluster,
    alice: Client,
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
        let (alice, _pk) = signed_up(&c, 0, "alice").await;
        let (app, _ctx) = deploy(&alice, "kv", kv_wasm(), json!({})).await;
        set_through(&alice, &app, "k", "v").await.unwrap();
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

    /// The operator decides on node `i` that the node of id `right` is right.
    #[allow(clippy::result_large_err, reason = "a test reads the refusal")]
    async fn decide(&self, i: usize, right: u64) -> Result<Value, calimero_client::Error> {
        let path = format!("ops/apps/{}/digest-difference", self.app);
        ops_signed(&ops_at(&self.c, i).await, &path, json!({ "right": right })).await
    }

    /// The differences node `i` has on its disk.
    fn stored(&self, i: usize) -> BTreeMap<u64, Difference> {
        let rows = self.node(i).engine.get_node_meta("differences").unwrap();
        rows.unwrap_or_default()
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

/// A replica whose rows differ is named on each of the app's replicas with the two that agree. The
/// difference outlasts a restart and the replicas agreeing again, and goes everywhere with the
/// operator's decision, which says that it proves nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_between_replicas_is_kept_until_the_operator_decides() {
    let mut s = Setup::new(|_| {}).await;
    let [wrong, other] = s.followers;
    // No call between: a replica takes one made on another state as a conflict, and differs on.
    for differs in [true, false] {
        s.c.stop(wrong).await;
        write_outside_the_log(&s.c, wrong, s.group, |tx| match differs {
            true => tx.put(ROW.to_vec(), b"x".to_vec()),
            false => tx.delete(ROW.to_vec()),
        })
        .await;
        s.c.start_again(wrong).await;
        s.compared(wrong, differs).await;
        for i in s.on() {
            eventually(
                Duration::from_secs(10),
                "each replica stores it",
                || async {
                    let _compared = s.node(s.leader).compare_digests().await;
                    let d = s.node(i).difference_of(s.group).ok_or("none")?;
                    let nodes: Vec<_> = d.sides().into_iter().map(|s| s.nodes).collect();
                    let want = [[id(s.leader), id(other)].into(), [id(wrong)].into()];
                    (nodes == want).then_some(()).ok_or("other sides")
                },
            )
            .await;
            assert!(s.node(i).differs(s.group));
        }
        assert!(!s.node(s.off).differs(s.group));
    }
    s.c.stop(other).await;
    s.c.start_again(other).await;
    assert!(s.node(other).differs(s.group), "it outlasts a restart");

    let ops = ops_at(&s.c, other).await;
    let status = wire(ops.ops().status(None, None).await.unwrap());
    let shown = &status["items"][0]["difference"];
    assert_eq!(status["items"][0]["app"], s.app);
    assert_eq!(shown["sides"][1]["nodes"], json!([id(wrong)]), "{shown}");
    let differing = |n: Arc<Node>| n.apps_differing();
    assert_eq!(differing(s.node(other)), 1);
    let text = ops.ops().metrics().await.unwrap();
    assert!(text.contains("\ncalimero_apps_differing 1\n"), "{text}");

    let decided = s.decide(other, id(s.leader)).await.unwrap();
    assert_eq!(decided["replace"], json!([id(wrong)]), "{decided}");
    assert_eq!(decided["proven"], false);
    assert_eq!(decided["index"], shown["index"]);
    for i in s.on() {
        let what = "each replica lets go of it";
        eventually(Duration::from_secs(10), what, || async {
            let _compared = s.node(i).compare_digests().await;
            let kept = s.stored(i);
            (kept.is_empty() && !s.node(i).differs(s.group))
                .then_some(())
                .ok_or(kept)
        })
        .await;
    }
    let status = wire(ops.ops().status(None, None).await.unwrap());
    assert!(status["items"][0].get("difference").is_none(), "{status}");
}

/// A decision names a voter whose digest is known, on a node that knows of the difference, with
/// the operator's signature.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_decision_on_a_difference_is_refused_where_it_cannot_tell_right_from_wrong() {
    let s = Setup::new(|_| {}).await;
    let [differs, other] = s.followers;
    let none = s.decide(s.leader, id(s.leader)).await.unwrap_err();
    assert_eq!(none.code(), Some("NO_DIFFERENCE"));
    let elsewhere = s.decide(other, id(s.leader)).await.unwrap_err();
    assert_eq!(elsewhere.code(), Some("NOT_LEADER"), "{elsewhere}");
    let named = elsewhere.details().unwrap()["leaderUrl"].clone();
    assert_eq!(named, json!(s.c.urls[s.leader]));

    let two = digests(&[(s.leader, 1), (differs, 9)]);
    s.node(s.leader).note_difference(s.group, 5, &two);
    for (right, why) in [(s.off, "NOT_A_VOTER"), (other, "DIGEST_UNKNOWN")] {
        let refused = s.decide(s.leader, id(right)).await.unwrap_err();
        assert_eq!(refused.code(), Some(why), "{refused}");
    }
    let ops = ops_at(&s.c, s.leader).await;
    let path = format!("ops/apps/{}/digest-difference", s.app);
    let body = json!({ "right": id(differs) });
    let unsigned = calimero_client::Request::new(reqwest::Method::POST, path.as_str());
    let unsigned = ops.transport().json(unsigned.json(body)).await.unwrap_err();
    assert_eq!(unsigned.code(), Some("OPERATOR_SIGNATURE_REQUIRED"));
    let anyone = calimero_client::Request::new(reqwest::Method::POST, path)
        .json(json!({ "right": id(differs) }));
    let anyone = s.alice.transport().json(anyone).await.unwrap_err();
    assert_eq!(anyone.code(), Some("FORBIDDEN"), "{anyone}");
    assert!(s.node(s.leader).differs(s.group));

    let three = digests(&[(s.leader, 1), (differs, 9), (other, 9)]);
    s.node(s.leader).note_difference(s.group, 5, &three);
    let decided = s.decide(s.leader, id(differs)).await.unwrap();
    assert_eq!(decided["replace"], json!([id(s.leader)]));
    assert!(!s.node(s.leader).differs(s.group));
    s.node(s.leader).note_difference(s.group, 5, &two);
    assert!(s.stored(s.leader).values().all(|d| d.index == 5));
    assert!(!s.node(s.leader).differs(s.group), "told late");
    let third = digests(&[(differs, 9), (other, 7)]);
    s.node(s.leader).note_difference(s.group, 6, &third);
    assert!(s.node(s.leader).differs(s.group), "another node differs");
}

/// Below the cluster version that brings it no decision is logged, and the difference stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_decision_on_a_difference_waits_for_its_cluster_version() {
    let s = Setup::new(|cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.15"));
    })
    .await;
    let two = digests(&[(s.leader, 1), (s.followers[0], 9)]);
    s.node(s.leader).note_difference(s.group, 5, &two);
    let path = format!("ops/apps/{}/digest-difference", s.app);
    let unsigned = calimero_client::Request::new(reqwest::Method::POST, path);
    let unsigned = unsigned.json(json!({ "right": id(s.leader) }));
    let ops = ops_at(&s.c, s.leader).await;
    let refused = ops.transport().json(unsigned).await.unwrap_err();
    assert_eq!(
        refused.code(),
        Some("FEATURE_NOT_ACTIVE"),
        "refused before a signature is asked for: {refused}"
    );
    assert!(s.node(s.leader).differs(s.group));
}

/// Only two digests that differ, of nodes the app is on, are a difference; a node stores it only for
/// an app it is on, told by another of its replicas, in a bounded request; and it goes with the app.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_is_of_an_apps_own_replicas() {
    let s = Setup::new(|_| {}).await;
    let [a, b] = s.followers;
    let alike = digests(&[(a, 1), (b, 1)]);
    let elsewhere = digests(&[(a, 1), (s.off, 9)]);
    for none in [&alike, &elsewhere, &digests(&[(a, 1)])] {
        s.node(a).note_difference(s.group, 5, none);
    }
    let one = digests(&[(a, 1), (b, 9)]);
    s.node(s.off).note_difference(s.group, 5, &one);
    s.node(a).note_difference(s.group + 1_000, 5, &one);
    for i in 0..4 {
        assert!(s.stored(i).is_empty(), "node {}", id(i));
    }

    let tell = |from: usize, digests: BTreeMap<u64, StateDigest>| {
        let node = s.node(from);
        let to = s.c.urls[a].clone();
        let told = DifferencesTold {
            groups: [(s.group, Difference { index: 5, digests })].into(),
        };
        async move { node.peer_post(&to, "internal/difference", &told).await }
    };
    let many = (0..65).map(|i| (i, 1)).collect::<Vec<_>>();
    let refused = tell(b, digests(&many)).await.unwrap_err();
    assert!(refused.to_string().contains("too many"), "{refused}");
    let _ignored = tell(s.off, one.clone()).await.unwrap();
    assert!(!s.node(a).differs(s.group), "the app is not on that node");
    let _told = tell(b, one).await.unwrap();
    assert!(s.node(a).differs(s.group));

    let _gone = s.alice.apps().delete(&s.app).await.unwrap();
    eventually(Duration::from_secs(20), "it goes with the app", || async {
        let _compared = s.node(a).compare_digests().await;
        let kept = s.stored(a);
        kept.is_empty().then_some(()).ok_or(kept)
    })
    .await;
    assert!(!s.node(a).differs(s.group));
}

/// A difference the disk did not take is written by the next pass, though the replicas agree by then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_the_disk_did_not_take_is_written_again() {
    let mut s = Setup::new(|_| {}).await;
    let node = s.node(s.leader);
    let data = node.config.data_dir.clone();
    let two = digests(&[(s.leader, 1), (s.followers[0], 9)]);
    calimero_node::testing::fail_differences(&data, true);
    node.note_difference(s.group, 5, &two);
    assert!(node.differs(s.group), "it is known until a restart");
    assert!(s.stored(s.leader).is_empty());
    calimero_node::testing::fail_differences(&data, false);
    let _agree = node.compare_digests().await;
    assert_eq!(s.stored(s.leader)[&s.group].digests, two);
    drop(node);
    s.c.stop(s.leader).await;
    s.c.start_again(s.leader).await;
    assert!(s.node(s.leader).differs(s.group), "it outlasts a restart");
}

/// The organization's group moved the app to another log, which root's mirror does not show yet: a
/// difference in the one it left is not decided any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_decision_is_judged_on_the_app_as_its_organization_has_it() {
    use calimero_node::testing::hold_mirror;
    let s = Setup::new(|_| {}).await;
    let org = s.alice.sole_org().await.unwrap();
    let ops = ops_at(&s.c, s.leader).await;
    let _backed_up = ops.ops().backup(Some(true)).await.unwrap();
    let two = digests(&[(s.leader, 1), (s.followers[0], 9)]);
    let node = s.node(s.leader);
    node.note_difference(s.group, 5, &two);
    hold_mirror(&org, true);
    let path = format!("ops/apps/{}/restore", s.app);
    let restore = tokio::spawn(async move { ops_signed(&ops, &path, json!({})).await });
    crate::harness::poll::until(
        Duration::from_secs(30),
        "the organization's group names the app's new log",
        || node.sys_org(&org, |o| o.apps.records[&s.app].group) != s.group,
    )
    .await;
    assert!(node.differs(s.group), "root's mirror is held");
    let decided = s.decide(s.leader, id(s.leader)).await;
    let logged = node.sys(|r| r.apps.difference_decisions.contains_key(&s.app));
    hold_mirror(&org, false);
    let _restored = restore.await.unwrap().unwrap();
    let refused = decided.unwrap_err();
    // `UNAVAILABLE` until the new log has a leader to name.
    let code = refused.code();
    assert!(
        matches!(code, Some("NOT_LEADER" | "UNAVAILABLE")),
        "{refused}"
    );
    assert!(!logged);
}

/// Once the app was moved off every node its difference names, no replica can be named right: the
/// refusal says what is left to do, and the difference stays.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_difference_among_nodes_the_app_left_is_not_decided() {
    let s = Setup::on_nodes(5, |_| {}).await;
    let two = digests(&[(s.followers[0], 1), (s.followers[1], 9)]);
    s.node(s.leader).note_difference(s.group, 5, &two);
    let mut stay: Vec<usize> = (0..5).filter(|i| !s.followers.contains(i)).collect();
    let target: Vec<u64> = stay.iter().map(|i| id(*i)).collect();
    let path = format!("ops/apps/{}/replicas", s.app);
    let ops = ops_at(&s.c, s.leader).await;
    let _moved = ops_signed(&ops, &path, json!({ "replicas": target }))
        .await
        .unwrap();
    stay.extend(s.followers);
    for right in stay {
        let refused = s.decide(s.leader, id(right)).await.unwrap_err();
        assert_eq!(refused.code(), Some("DIGEST_UNKNOWN"), "{refused}");
        let said = refused.to_string();
        assert!(said.contains("Restore the app from a backup"), "{said}");
        assert!(said.contains("or delete it"), "{said}");
    }
    assert!(s.node(s.leader).differs(s.group));
}
