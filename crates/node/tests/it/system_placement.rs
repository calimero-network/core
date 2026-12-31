//! Tenant and session groups placed beyond the system voters: each new group votes on nodes chosen across the fleet, keeps them, and
//! a node is drained of its votes before it is removed
//! ([placement design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md)).

use std::collections::BTreeSet;
use std::sync::Arc;
use std::time::Duration;

use calimero_client::{Client, Error};
use calimero_node::proof::OperatorProof;
use calimero_node::system::shard::{SYSTEM_GROUP, TENANT_GROUP_BASE};
use calimero_node::system::{MoveStep, SystemCmd};
use calimero_node::testing::{self, RemovalStep};
use serde_json::json;
use tokio::task::JoinSet;

use crate::harness;

use crate::org_standing::{bind_publisher, release};
use harness::{signed_up, Cluster};

/// How long a group may take to be founded and settle on its voters: a reconcile or two on
/// five nodes, with other clusters sharing the machine.
const FOUNDED: std::time::Duration = std::time::Duration::from_secs(30);

/// Organizations made in each test: enough that, placed by load, their groups reach every node.
const ORGS: usize = 6;

/// The voters of `org`'s tenant group once it has `count`, as the first running node that hosts
/// it sees them; not one removed from the cluster, whose copy stays as it was.
async fn voters_of(c: &Cluster, org: &str, count: usize) -> Vec<u64> {
    harness::poll::eventually(FOUNDED, "the organization's group has its voters", || {
        let running = || c.nodes.iter().flatten().map(|r| &r.node);
        let removed = |id: u64| running().any(|n| n.sys(|s| s.fleet.removed_nodes.contains(&id)));
        let seen: Vec<Option<Vec<u64>>> = running()
            .filter(|n| !removed(n.config.node_id))
            .map(|n| n.tenant_voters(org))
            .collect();
        let found = seen.iter().flatten().find(|v| v.len() == count).cloned();
        std::future::ready(found.ok_or_else(|| format!("{org}: each node sees {seen:?}")))
    })
    .await
}

/// Wait until every node's root records `org`'s tenant group as voting on `voters`
/// (`NoteGroupVoters`, written by the group's leader), all but `removed`, which left the
/// cluster and no longer applies root's log.
async fn recorded_on_root(c: &Cluster, org: &str, voters: &[u64], removed: u64) {
    harness::poll::eventually(FOUNDED, "root records the group's voters", || {
        let seen: Vec<Option<Vec<u64>>> = c
            .nodes
            .iter()
            .flatten()
            .filter(|r| r.node.config.node_id != removed)
            .map(|r| {
                r.node.sys(|s| {
                    s.tenant_groups
                        .get(org)
                        .and_then(|g| s.group_voters.get(g).cloned())
                })
            })
            .collect();
        let all = seen.iter().all(|v| v.as_deref() == Some(voters));
        std::future::ready(if all {
            Ok(())
        } else {
            Err(format!(
                "{org}: want {voters:?}, each node records {seen:?}"
            ))
        })
    })
    .await;
}

/// `ORGS` organizations made by `owner`, with their ids.
async fn orgs(owner: &Client) -> Vec<String> {
    let mut made = Vec::new();
    for i in 0..ORGS {
        let org = owner
            .orgs()
            .create(&format!("Org {i}"), None, None)
            .await
            .unwrap();
        made.push(org.org_id);
    }
    made
}

/// The system group's voters, as the first running node sees them.
fn system_voters(c: &Cluster) -> BTreeSet<u64> {
    c.nodes
        .iter()
        .flatten()
        .next()
        .unwrap()
        .node
        .system
        .status()
        .voters
        .into_iter()
        .collect()
}

/// An organization made a moment ago takes a package at once, through a node that may hold no copy
/// of its group.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_is_installed_for_an_organization_made_a_moment_ago() {
    let c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    for i in 0..ORGS {
        let made = alice.orgs().create(&format!("Org {i}"), None, None).await;
        let org = made.unwrap().org_id;
        let up = alice.packages().upload(release("0.1.0"), Some(&org)).await;
        assert!(up.is_ok(), "organization {i}: {:?}", up.err());
    }
}

/// An organization whose group is not set up yet is no missing one: through a node that holds no
/// copy of the group, an install waits for it, and is told to try again when that takes too long.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_install_waits_for_an_organization_whose_group_is_not_set_up() {
    let c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let hold = |on| c.nodes.iter().flatten().for_each(|r| r.node.hold_seeds(on));
    hold(true);
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    let org = made.org_id;
    let voters = voters_of(&c, &org, 3).await;
    let mut outside = c.nodes.iter().flatten();
    let outside = outside.position(|r| !voters.contains(&r.node.config.node_id));
    let at = c.client(outside.unwrap());
    at.use_session(alice.session().await.unwrap()).await;
    let install = || async { at.packages().upload(release("0.1.0"), Some(&org)).await };
    let early = install().await;
    let (waited, ()) = tokio::join!(install(), async {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        hold(false);
    });
    assert!(
        matches!(early, Err(Error::Api { status: 503, .. })),
        "{early:?}"
    );
    assert!(waited.is_ok(), "{:?}", waited.err());
}

/// A node that votes in an organization's group waits for the group's first record too, also where
/// that comes some time after the group's leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_install_waits_for_the_first_record_of_an_organizations_group() {
    let c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let hold = |on| c.nodes.iter().flatten().for_each(|r| r.node.hold_seeds(on));
    hold(true);
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    let org = made.org_id;
    let voters = voters_of(&c, &org, 3).await;
    let holds = |r: &calimero_node::Running| voters.contains(&r.node.config.node_id);
    let i = (c.nodes.iter()).position(|r| r.as_ref().is_some_and(holds));
    let i = i.unwrap();
    let read_wait = c.nodes[i].as_ref().unwrap().node.config.read_wait;
    let at = c.client(i);
    at.use_session(alice.session().await.unwrap()).await;
    let (waited, ()) = tokio::join!(at.packages().upload(release("0.1.0"), Some(&org)), async {
        tokio::time::sleep(read_wait + read_wait / 4).await;
        hold(false);
    });
    assert!(waited.is_ok(), "{:?}", waited.err());
}

/// While an organization's group has no first record and its leader is behind on root, every node
/// says to try again, never that there is no such organization, and serves it once the leader
/// caught up and wrote the record.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_waits_for_a_first_leader_that_is_behind_on_root() {
    let c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let root = (0..3).find(|i| node(*i).system.status().is_leader).unwrap();
    let hold_seeds = |on| (0..3).for_each(|i| node(i).hold_seeds(on));
    hold_seeds(true);
    let mut found = None;
    // Founders take turns by group: at most one group in three is founded by root's own leader.
    for name in ["Acme", "Globex"] {
        let group = node(root).sys(|s| (*s.next_tenant_group).max(TENANT_GROUP_BASE));
        let hold = |on| {
            for url in &c.urls {
                testing::hold_raft(url, group, on);
            }
        };
        hold(true);
        let org = alice.orgs().create(name, None, None).await.unwrap().org_id;
        let founder = harness::poll::eventually(FOUNDED, "the group's founder founds it", || {
            let first = node(root).sys(|s| s.founding.get(&group).map(|v| v[0]));
            let founds = |i: &usize| {
                Some(node(*i).config.node_id) == first
                    && (node(*i).tenant_status(&org)).is_some_and(|s| !s.voters.is_empty())
            };
            std::future::ready((0..3).find(founds).ok_or("none yet"))
        })
        .await;
        if founder != root {
            calimero_log::testing::hold_apply(c._dirs[founder].path(), SYSTEM_GROUP);
            found = Some((org, group, founder));
        }
        hold(false);
        if found.is_some() {
            break;
        }
    }
    let (org, group, founder) = found.unwrap();
    // Its own mark is the entry of root the founder is behind on.
    harness::poll::until(
        FOUNDED,
        "the founder leads and marked the group formed",
        || node(founder).leads_org(&org) && node(root).sys(|s| s.formed_groups.contains(&group)),
    )
    .await;

    let session = alice.session().await.unwrap();
    let asked = (0..3).map(|i| {
        let (at, session, org) = (c.client(i), session.clone(), &org);
        async move {
            at.use_session(session).await;
            at.packages().upload(release("0.1.0"), Some(org)).await
        }
    });
    let asked = futures_util::future::join_all(asked).await;
    for (i, early) in asked.into_iter().enumerate() {
        let Err(Error::Api { status, code, .. }) = early else {
            panic!("node {i} answered {early:?}");
        };
        // The founder does not know who is signed in either: it is behind for every request.
        let expected = ["NOT_CAUGHT_UP", "UNAVAILABLE"][usize::from(i == founder)];
        assert_eq!((status, code.as_str()), (503, expected), "node {i}");
    }
    assert!(node(founder).leads_org(&org), "the same leader all along");
    calimero_log::testing::release_apply(c._dirs[founder].path(), SYSTEM_GROUP);
    hold_seeds(false);
    let _served = harness::poll::eventually(FOUNDED, "the organization is served", || async {
        match alice.packages().upload(release("0.1.0"), Some(&org)).await {
            Err(Error::Api { status: 503, .. }) => Err("not yet"),
            served => Ok(served.unwrap()),
        }
    })
    .await;
}

/// An upload for an organization whose group has no leader yet waits for one through a node that
/// holds no copy of the group, and is told to try again when none comes in time.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upload_waits_for_an_organizations_first_leader() {
    let c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    // The group the organization gets next. Its founder is no leader while no voter hears it.
    let group = node.sys(|s| (*s.next_tenant_group).max(TENANT_GROUP_BASE));
    let hold = |on| {
        for url in &c.urls {
            calimero_node::testing::hold_raft(url, group, on);
        }
    };
    hold(true);
    let made = alice.orgs().create("Acme", None, None).await.unwrap();
    let org = made.org_id;
    let of_org = node.sys(|s| s.tenant_groups.get(&org).copied());
    assert_eq!(of_org, Some(group));
    let voters = voters_of(&c, &org, 3).await;
    let mut outside = c.nodes.iter().flatten();
    let outside = outside.position(|r| !voters.contains(&r.node.config.node_id));
    let at = Arc::new(c.client(outside.unwrap()));
    at.use_session(alice.session().await.unwrap()).await;
    let upload = || {
        let (at, org) = (Arc::clone(&at), org.clone());
        async move { at.packages().upload(release("0.1.0"), Some(&org)).await }
    };
    let asked = std::time::Instant::now();
    let early = upload().await;
    let took = asked.elapsed();
    assert!(
        matches!(early, Err(Error::Api { status: 503, .. })),
        "{early:?}"
    );
    let wait = node.config.read_wait;
    assert!(
        took >= wait && took < wait * 2,
        "answered after {took:?}, not at the deadline"
    );
    // An election may outlast one upload's wait: one is asked every so often until the group is
    // led, so the last has most of its wait left then.
    let led = || c.nodes.iter().flatten().any(|r| r.node.leads_org(&org));
    let (mut uploads, mut every) = (JoinSet::new(), tokio::time::interval(wait / 5));
    let deadline = tokio::time::Instant::now() + FOUNDED;
    loop {
        let now = every.tick().await;
        if led() {
            break;
        }
        assert!(now < deadline, "the group got no leader");
        let _asked = uploads.spawn(upload());
        hold(false);
    }
    let answers = uploads.join_all().await;
    assert!(answers.iter().any(Result::is_ok), "{answers:?}");
}

/// On a 5-node cluster whose five nodes all vote in the system group, new organizations' groups
/// vote on three nodes each, spread so that every node votes in some, and the session groups
/// have three voters too. An organization's write made through a node that votes in none of its
/// group commits, and every node reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn new_groups_vote_on_nodes_across_the_fleet() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the nodes by number.
    let c = Cluster::start_dense(5).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let made = orgs(&alice).await;
    assert_eq!(
        system_voters(&c).len(),
        5,
        "the harness founds five system voters"
    );
    let mut voting: BTreeSet<u64> = BTreeSet::new();
    for org in &made {
        voting.extend(voters_of(&c, org, 3).await);
    }
    assert_eq!(voting.len(), 5, "some node votes in no group: {voting:?}");
    // The session groups, founded with the cluster on its five system voters, keep three.
    harness::poll::until(FOUNDED, "the session groups keep three voters", || {
        let sessions = c.nodes[0].as_ref().unwrap().node.session_voters();
        sessions.len() == 4 && sessions.iter().all(|(_, v)| v.len() == 3)
    })
    .await;

    // A write through a node outside the group's voters, read back through every node.
    let org = &made[0];
    let voters = voters_of(&c, org, 3).await;
    let outside = (0..5).find(|i| !voters.contains(&(*i as u64 + 1))).unwrap();
    let at = c.client(outside);
    let _s = at.sign_in(&mut pk).await.unwrap();
    let _ok = at
        .orgs()
        .metadata(org, json!({ "placed": true }))
        .await
        .unwrap();
    for i in 0..5 {
        let reader = c.client(i);
        let _s = reader.sign_in(&mut pk).await.unwrap();
        let got = harness::wire(reader.orgs().get(org, None, None).await.unwrap());
        assert_eq!(
            got["metadata"],
            json!({ "placed": true }),
            "node {}: {got}",
            i + 1
        );
    }
}

/// Removing a node that votes in organizations' groups answers `503` naming them and drains it:
/// each group's leader moves its vote to another node, and the same signed removal then goes
/// ahead. No group ever has fewer than three voters, and every organization keeps taking writes.
/// Without the drain, removing it would leave those groups one voter short (or, removing nodes in
/// turn, without a quorum).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_is_drained_of_its_votes_before_it_is_removed() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the nodes by number.
    let c = Cluster::start_dense(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let made = orgs(&alice).await;
    let sys_leader = (0..5)
        .find(|i| {
            c.nodes[*i]
                .as_ref()
                .is_some_and(|r| r.node.system.status().is_leader)
        })
        .unwrap();
    // A node other than the system leader that votes in some organization's group.
    let mut gone = None;
    for org in &made {
        if let Some(v) = voters_of(&c, org, 3)
            .await
            .into_iter()
            .find(|v| *v != sys_leader as u64 + 1)
        {
            gone = Some(v);
            break;
        }
    }
    let gone = gone.expect("some group votes on a node other than the system leader");
    let ops = c.client(sys_leader);
    ops.use_api_key("ops-secret").await;

    let first = ops
        .ops()
        .remove_node(&gone.to_string(), Some(&harness::operator_sign))
        .await
        .unwrap_err();
    assert_eq!(first.code(), Some("UNAVAILABLE"), "{first}");
    assert!(first.to_string().contains("draining"), "{first}");

    // Each group's leader moves its vote on its next reconcile; the drain takes a few.
    harness::poll::eventually(
        std::time::Duration::from_secs(60),
        "the drained node is removed",
        || async {
            ops.ops()
                .remove_node(&gone.to_string(), Some(&harness::operator_sign))
                .await
                .map(drop)
                .map_err(|e| e.to_string())
        },
    )
    .await;
    for org in &made {
        let voters = voters_of(&c, org, 3).await;
        if voters.contains(&gone) {
            let seen: Vec<String> = c
                .nodes
                .iter()
                .flatten()
                .map(|r| {
                    format!(
                        "node {}: (leader, is_leader, voters, learners, applied) {:?}",
                        r.node.config.node_id,
                        r.node.tenant_status(org).map(|s| (
                            s.leader,
                            s.is_leader,
                            s.voters,
                            s.learners,
                            s.applied
                        ))
                    )
                })
                .collect();
            panic!(
                "{org} still votes on {gone}: {voters:?} (system leader {})\n{}",
                sys_leader + 1,
                seen.join("\n")
            );
        }
        if let Err(e) = alice.orgs().metadata(org, json!({ "after": gone })).await {
            let seen: Vec<String> = c
                .nodes
                .iter()
                .flatten()
                .map(|r| {
                    let st = r.node.tenant_status(org);
                    format!(
                        "node {}: {:?}",
                        r.node.config.node_id,
                        st.map(|s| (
                            s.leader,
                            s.is_leader,
                            s.term,
                            s.voters,
                            s.learners,
                            s.applied
                        ))
                    )
                })
                .collect();
            panic!(
                "{org} (gone {gone}) refused a write: {e}\n{}",
                seen.join("\n")
            );
        }
        // Root's record of where the group votes follows the move, so a node that holds no
        // copy asks a voter that still holds it.
        recorded_on_root(&c, org, &voters, gone).await;
    }
}

/// A node that holds no copy of an organization (here one told to read it as such a node does,
/// `Node::read_org_remotely`) reads the standing a governance command carries (`Node::standing`:
/// deployments and outbound approvals judge one across several organizations) from the
/// organization's tenant group's leader (`internal/org-read`): an admin added through another
/// node is an admin at once, and once demoted a member at once. Before, such a node read the
/// standing from its own copy, or from root's mirror without one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_copy_reads_standing_from_the_organizations_leader() {
    use calimero_client::types::OrgRole;
    use calimero_node::types::OrgRole as Role;

    let c = Cluster::start(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let voters = voters_of(&c, &org, 3).await;
    let outside = (0..5).find(|i| !voters.contains(&(*i as u64 + 1))).unwrap();
    // Root records where the group votes, so the node knows whom to ask.
    harness::poll::until(FOUNDED, "root records the group's voters", || {
        c.nodes[outside].as_ref().unwrap().node.sys(|s| {
            s.tenant_groups
                .get(&org)
                .is_some_and(|g| s.group_voters.contains_key(g))
        })
    })
    .await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    node.read_org_remotely(&org, true);

    let (bob, _bob_pk) = signed_up(&c, outside, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let role = |o: Option<calimero_node::types::Org>| o.and_then(|o| o.role(&bob_id));
    for (set, want) in [
        (OrgRole::Admin, Role::Admin),
        (OrgRole::Member, Role::Member),
    ] {
        let _ = alice
            .orgs()
            .set_member(&org, &bob_id, set, Some(&mut alice_pk))
            .await
            .unwrap();
        let asked = node.remote_org_reads();
        // The leader answers as of a round begun after the question: the change holds at once.
        assert_eq!(
            role(node.standing_for_test(&org, &[&bob_id]).await),
            Some(want)
        );
        assert_eq!(
            node.remote_org_reads(),
            asked + 1,
            "the standing came from the organization's leader"
        );
    }
}

/// An account proof names its organization in the body, so it is never relayed: a node without
/// a copy judges the caller an admin from the tenant group's leader, at once after a demotion.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_copy_proves_an_org_admin_from_the_organizations_leader() {
    use calimero_client::types::OrgRole;

    let c = Cluster::start(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let voters = voters_of(&c, &org, 3).await;
    let outside = (0..5).find(|i| !voters.contains(&(*i as u64 + 1))).unwrap();
    harness::poll::until(FOUNDED, "root records the group's voters", || {
        c.nodes[outside].as_ref().unwrap().node.sys(|s| {
            s.tenant_groups
                .get(&org)
                .is_some_and(|g| s.group_voters.contains_key(g))
        })
    })
    .await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    node.read_org_remotely(&org, true);

    let (bob, mut bob_pk) = signed_up(&c, outside, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    for (role, refused) in [(OrgRole::Admin, None), (OrgRole::Member, Some(403))] {
        let _ = alice
            .orgs()
            .set_member(&org, &bob_id, role.clone(), Some(&mut alice_pk))
            .await
            .unwrap();
        let asked = node.remote_org_reads();
        let proof = bob
            .auth()
            .account_proof_prove(
                "4f2b9c0d1e3a5b7c9d0e1f2a3b4c5d6e",
                "mdma",
                Some(&org),
                Some(&mut bob_pk),
            )
            .await;
        let status = proof.err().map(|e| match e {
            calimero_client::Error::Api { status, .. } => status,
            other => panic!("not an API refusal: {other}"),
        });
        assert_eq!(status, refused, "{role:?}");
        assert!(
            node.remote_org_reads() > asked,
            "judged by the organization's leader"
        );
    }
}

/// A request naming an organization reaches a node that holds no copy of it (here one told to
/// read it as such a node does): the node passes it whole to one that holds it
/// (`api/relay.rs`), which judges the caller and answers. An admin writes the organization's
/// metadata, reads it back and adds a member with their passkey (the challenge begun on the
/// holder, the approval sent through the same node), all through that node, and another node
/// reads the result. Before, such a node answered from root's mirror of the organization.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_for_an_organization_a_node_holds_no_copy_of_is_relayed_to_one_that_does() {
    use calimero_client::types::OrgRole;

    let c = Cluster::start(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let voters = voters_of(&c, &org, 3).await;
    let outside = (0..5).find(|i| !voters.contains(&(*i as u64 + 1))).unwrap();
    harness::poll::until(FOUNDED, "root records the group's voters", || {
        c.nodes[outside].as_ref().unwrap().node.sys(|s| {
            s.tenant_groups
                .get(&org)
                .is_some_and(|g| s.group_voters.contains_key(g))
        })
    })
    .await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    node.read_org_remotely(&org, true);
    let id_of = |v: serde_json::Value| v["accountId"].as_str().unwrap().to_owned();
    let (bob, mut bob_pk) = signed_up(&c, outside, "bob").await;
    let bob_id = id_of(harness::wire(bob.auth().me().await.unwrap()));
    let (carol, _carol_pk) = signed_up(&c, 1, "carol").await;
    let carol_id = id_of(harness::wire(carol.auth().me().await.unwrap()));
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut alice_pk))
        .await
        .unwrap();

    let before = node.relayed_requests();
    let metered = calimero_node::metrics::relayed_of("/orgs/{org}/metadata");
    let _ = bob
        .orgs()
        .metadata(&org, json!({ "via": "relay" }))
        .await
        .unwrap();
    let got = harness::wire(bob.orgs().get(&org, None, None).await.unwrap());
    assert_eq!(got["metadata"], json!({ "via": "relay" }), "{got}");
    let _ = bob
        .orgs()
        .set_member(&org, &carol_id, OrgRole::Member, Some(&mut bob_pk))
        .await
        .unwrap();
    // The first request went through the relay; the client then sent the rest to the holder
    // it named (`x-calimero-holders`).
    assert!(
        node.relayed_requests() > before,
        "the first request went to a holder through the relay"
    );
    // Counted by its route template (`calimero_relayed_requests_total`), never by the org's id.
    assert!(
        calimero_node::metrics::relayed_of("/orgs/{org}/metadata") > metered,
        "the relay is counted by route"
    );
    let seen = harness::wire(alice.orgs().get(&org, None, None).await.unwrap());
    assert!(
        seen.to_string().contains(&carol_id),
        "the member added through the relay: {seen}"
    );

    // A node that holds no copy either answers a relayed request `503`, never relays it on.
    for r in c.nodes.iter().flatten() {
        r.node.read_org_remotely(&org, true);
    }
    let loop_refused = bob.orgs().get(&org, None, None).await.unwrap_err();
    assert_eq!(loop_refused.code(), Some("UNAVAILABLE"), "{loop_refused}");
}

/// While no node answers as an organization's leader, a node without a copy refuses a member and a
/// stranger alike, after the same wait.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_copy_keeps_a_member_and_a_stranger_waiting_alike() {
    use calimero_client::types::OrgRole;
    use std::time::{Duration, Instant};

    let (mut c, alice, mut alice_pk, org, outside) = without_a_copy().await;
    let (bob, _bob_pk) = signed_up(&c, outside, "bob").await;
    let (carol, _carol_pk) = signed_up(&c, outside, "carol").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"].clone();
    let _member = (alice.orgs())
        .set_member(
            &org,
            bob_id.as_str().unwrap(),
            OrgRole::Member,
            Some(&mut alice_pk),
        )
        .await
        .unwrap();
    async fn ask(by: &Client, org: &str) -> (Option<String>, Duration) {
        let body = json!({ "nonce": "4f2b9c0d1e3a5b7c", "audience": "mdma", "org": org });
        let post = calimero_client::Request::new(reqwest::Method::POST, "auth/account-proof");
        let began = Instant::now();
        let refused = by.transport().json(post.json(body));
        let refused = refused.await.unwrap_err();
        (refused.code().map(str::to_owned), began.elapsed())
    }
    let node = c.nodes[outside].as_ref().unwrap().node.clone();
    let group = node.sys(|s| s.tenant_groups[&org]);
    let leader = harness::poll::found(FOUNDED, "the group has a leader", || {
        (0..5).find(|i| c.nodes[*i].as_ref().unwrap().node.leads_org(&org))
    })
    .await;
    // Its leader is gone and the others elect none.
    for url in &c.urls {
        calimero_node::testing::silence_raft(url, group, true);
    }
    c.stop(leader).await;
    for who in [&bob, &carol] {
        let signed_in = || who.auth().me();
        let _me = harness::poll::eventually(FOUNDED, "the sessions are confirmed", signed_in).await;
    }
    let (member, stranger) = tokio::join!(ask(&bob, &org), ask(&carol, &org));
    for url in &c.urls {
        calimero_node::testing::silence_raft(url, group, false);
    }
    for (code, took) in [&member, &stranger] {
        assert_eq!(code.as_deref(), Some("UNAVAILABLE"));
        assert!(*took >= node.config.read_wait, "took {took:?}");
    }
    let apart = member.1.abs_diff(stranger.1);
    assert!(
        apart < Duration::from_millis(500),
        "{member:?} {stranger:?}"
    );
}

/// An app's request reaching a node that holds no copy of the app's organization goes whole to
/// one of the app's replicas, each of which holds it: a call and a strong view through that
/// node answer as through any other.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_apps_request_through_a_node_without_its_organization_reaches_a_replica() {
    let c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(harness::typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let org = node
        .sys(|s| s.apps.records.get(&app).map(|a| a.org.clone()))
        .unwrap();
    node.read_org_remotely(&org, true);

    let before = node.relayed_requests();
    let _ = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "a", "value": "1" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let v = alice
        .apps()
        .view(
            &app,
            "get",
            Some(json!({ "key": "a" })),
            Some(calimero_client::types::ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(v.result, json!("1"));
    // The call went through the relay; the view then went to the replica it named.
    assert!(
        node.relayed_requests() > before,
        "the call went to a replica through the relay"
    );
}

/// An app whose first holder, for a client of `via`, is reached but slow to answer its first
/// request, and whose second holder is not.
async fn app_with_a_slow_first_holder() -> (Cluster, Client, String) {
    let c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(harness::typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let record = c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps.records.get(&app).cloned())
        .unwrap();
    // The leader prepared the app; a replica that did not prepares it on its first view. The
    // reading node is the lowest replica, so the next two are its holders, in this order.
    let mut replicas = record.replicas.iter().copied();
    let via = replicas.next().unwrap();
    let holders: Vec<u64> = replicas.collect();
    let node_of = |id: u64| c.nodes[(id - 1) as usize].as_ref().unwrap().node.clone();
    node_of(via).read_org_remotely(&record.org, true);
    assert!(
        !node_of(holders[0]).has_prepared(&record),
        "the first holder has not prepared the app"
    );
    // The second holder prepares the app now, so its answer inside the relay's window waits
    // for nothing but the view.
    let second = c.client((holders[1] - 1) as usize);
    second.use_session(alice.session().await.unwrap()).await;
    second
        .transport()
        .json(
            calimero_client::Request::new(reqwest::Method::POST, format!("apps/{app}/views"))
                .json(json!({ "method": "get", "args": { "key": "a" } })),
        )
        .await
        .expect("a view on the second holder");
    assert!(
        node_of(holders[1]).has_prepared(&record),
        "the second holder has prepared the app"
    );
    calimero_node::testing::relay_timeout(
        &node_of(via).config.public_url,
        std::time::Duration::from_secs(2),
    );
    calimero_node::testing::slow_prepares(
        &node_of(holders[0]).config.public_url,
        std::time::Duration::from_secs(10),
    );

    let reader = c.client((via - 1) as usize);
    reader.use_session(alice.session().await.unwrap()).await;
    (c, reader, app)
}

/// A view relayed to a replica that is reached but does not answer in time goes on to the next
/// replica, as a `GET` does: a view cannot write, so asking twice is safe. Before, only a
/// replica never reached let a `POST` go on, and the view failed `503` with a replica that could
/// have answered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_relayed_view_goes_on_to_the_next_replica_when_one_is_too_slow() {
    let (_c, reader, app) = app_with_a_slow_first_holder().await;
    // Sent once: the client's own retries would hide a first try that timed out.
    let seen = reader
        .transport()
        .json(
            calimero_client::Request::new(reqwest::Method::POST, format!("apps/{app}/views"))
                .json(json!({ "method": "get", "args": { "key": "a" } })),
        )
        .await
        .map_err(|e| e.to_string());
    assert!(seen.is_ok(), "a view through the relay: {seen:?}");
}

/// A call relayed to a replica that may have run it is never sent to the next: it may have
/// applied, and a second send would apply it twice.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_relayed_call_is_not_sent_to_the_next_replica_when_one_is_too_slow() {
    let (_c, reader, app) = app_with_a_slow_first_holder().await;
    let seen = reader
        .transport()
        .json(
            calimero_client::Request::new(reqwest::Method::POST, format!("apps/{app}/intents"))
                .json(json!({ "method": "set", "args": { "key": "a", "value": "1" } })),
        )
        .await
        .map_err(|e| e.to_string());
    let err = seen.expect_err("the call is not retried on the next replica");
    assert!(err.contains("UNAVAILABLE"), "{err}");
}

/// A call relayed to a node that its app left, with the organization's last copy there, goes on to
/// where the app is now: the relaying node learns of the move only from that refusal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_relayed_call_follows_its_app_to_the_nodes_it_moved_to() {
    // Dense: it names the nodes by number.
    let c = Cluster::start_dense(7).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(harness::kv_wasm()).await;
    let body = json!({ "name": "kv", "bundle": bundle.unwrap().hash });
    let app = alice.apps().create(harness::typed(body)).await.unwrap();
    let app = app.app_id;
    let node = |id: u64| Arc::clone(&c.nodes[id as usize - 1].as_ref().unwrap().node);
    let org = node(1).sys(|s| s.apps.records[&app].org.clone());
    let voters = voters_of(&c, &org, 3).await;
    recorded_on_root(&c, &org, &voters, 0).await;
    let mut left: Vec<u64> = (1..=7).filter(|id| !voters.contains(id)).collect();
    let outside = left
        .iter()
        .position(|id| !node(*id).system.status().is_leader);
    let outside = left.remove(outside.unwrap());
    let placed = |on: &u64, ids: &[u64]| {
        let named: BTreeSet<u64> =
            node(*on).sys(|s| s.apps.records[&app].replicas.iter().copied().collect());
        named == ids.iter().copied().collect()
    };
    let moved_to = |ids: Vec<u64>| {
        let ops = c.client(c.app_leader(&app).unwrap());
        let app = app.clone();
        async move {
            ops.use_api_key("ops-secret").await;
            let sign = Some(&harness::operator_sign as &calimero_client::OperatorSigner<'_>);
            // The records name the new nodes a moment before the move ends.
            let moved = harness::poll::eventually(FOUNDED, "the last move ended", || async {
                match ops.ops().set_replicas(&app, ids.clone(), sign).await {
                    Err(e) if e.code() == Some("MOVE_IN_PROGRESS") => Err(e),
                    answer => Ok(answer),
                }
            });
            let _moved = moved.await.unwrap();
        }
    };
    moved_to(left.clone()).await;
    harness::poll::until(FOUNDED, "the app left the organization's voters", || {
        placed(&outside, &left) && c.app_leader(&app).is_some()
    })
    .await;
    let caller = c.client(outside as usize - 1);
    caller.use_session(alice.session().await.unwrap()).await;
    let dir = node(outside).config.data_dir.clone();
    calimero_log::testing::hold_apply(&dir, SYSTEM_GROUP);
    moved_to(voters.clone()).await;
    harness::poll::until(FOUNDED, "the nodes it left know", || {
        left.iter().all(|id| placed(id, &voters))
    })
    .await;
    assert!(placed(&outside, &left), "the relaying node is behind");
    let before = node(outside).relayed_requests();
    let catches_up = async {
        harness::poll::until(FOUNDED, "a node it left refused the call", || {
            node(outside).relayed_requests() > before
        })
        .await;
        calimero_log::testing::release_apply(&dir, SYSTEM_GROUP);
    };
    // Sent once: the client's own retries would hide a refusal.
    let call = caller.transport().json(
        calimero_client::Request::new(reqwest::Method::POST, format!("apps/{app}/intents"))
            .json(json!({ "method": "set", "args": { "key": "a", "value": "1" } })),
    );
    let (answer, ()) = tokio::join!(call, catches_up);
    let _answer = answer.unwrap();
    assert!(node(outside).relayed_requests() >= before + 2);
}

/// A five-node cluster with placement on, an organization Alice owns, and a node that holds no
/// copy of it (one of its voters' complement): the
/// organization, its owner's client and passkey, and that node's index.
async fn without_a_copy() -> (
    Cluster,
    Client,
    calimero_identity::testing::SoftAuthenticator,
    String,
    usize,
) {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the nodes by number.
    let c = Cluster::start_dense(5).await;
    let (alice, alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let voters = voters_of(&c, &org, 3).await;
    let outside = (0..5).find(|i| !voters.contains(&(*i as u64 + 1))).unwrap();
    harness::poll::until(FOUNDED, "root records the group's voters", || {
        c.nodes[outside].as_ref().unwrap().node.sys(|s| {
            s.tenant_groups
                .get(&org)
                .is_some_and(|g| s.group_voters.contains_key(g))
        })
    })
    .await;
    // A node that neither votes in the group nor runs one of the
    // organization's apps holds no copy of it.
    assert!(c.nodes[outside]
        .as_ref()
        .unwrap()
        .node
        .reads_org_remotely_for_test(&org));
    (c, alice, alice_pk, org, outside)
}

/// `client` is answered for `org` in the end: one slow or split election outlasts one read's wait.
async fn answers(client: &Client, org: &str) {
    harness::poll::eventually(FOUNDED, "it answers a read", || async {
        client.orgs().get(org, None, None).await.map(drop)
    })
    .await;
}

/// A voter root names answers from its own copy and passes nothing on, once its copy has a leader
/// again: after it was cut off from its group, and after the group's leader stopped.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_voter_root_names_waits_for_its_own_copy_to_have_a_leader() {
    let (mut c, alice, _alice_pk, org, outside) = without_a_copy().await;
    let voters = voters_of(&c, &org, 3).await;
    recorded_on_root(&c, &org, &voters, 0).await;
    let session = alice.session().await.unwrap();
    // A voter that does not lead, the leader's id, and a client there.
    let follower = |c: &Cluster| {
        let running = || c.nodes.iter().flatten().map(|r| &r.node);
        let first = running().find(|n| n.leads_org(&org))?.config.node_id;
        let id = voters.iter().copied().find(|v| *v != first)?;
        let node = running().find(|n| n.config.node_id == id)?;
        Some((Arc::clone(node), first, c.client(id as usize - 1)))
    };

    let (node, _, at_voter) = follower(&c).unwrap();
    at_voter.use_session(session.clone()).await;
    let passed_on = node.relayed_requests();
    let url = &node.config.public_url;
    let group = node.tenant_status(&org).unwrap().group;
    testing::silence_raft(url, group, true);
    harness::poll::until(FOUNDED, "its copy knows no leader", || {
        node.tenant_status(&org).unwrap().leader.is_none()
    })
    .await;
    assert!(!node.reads_org_remotely_for_test(&org));
    let heard_again = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        testing::silence_raft(url, group, false);
    };
    let ((), ()) = tokio::join!(answers(&at_voter, &org), heard_again);
    assert_eq!(node.relayed_requests(), passed_on);

    harness::poll::until(FOUNDED, "the group has a leader", || follower(&c).is_some()).await;
    let (node, leader, at_voter) = follower(&c).unwrap();
    let at_outside = c.client(outside);
    at_voter.use_session(session.clone()).await;
    at_outside.use_session(session).await;
    let passed_on = node.relayed_requests();
    c.stop(leader as usize - 1).await;
    let ((), ()) = tokio::join!(answers(&at_voter, &org), answers(&at_outside, &org));
    assert_eq!(node.relayed_requests(), passed_on);
}

/// A cluster with a voter that is cut off from its organization's group, which goes on without it:
/// the voter and a client there, signed in, the group's leader and the organization.
async fn a_voter_cut_off() -> (
    Cluster,
    Arc<calimero_node::Node>,
    Client,
    Arc<calimero_node::Node>,
    String,
) {
    let (c, alice, _alice_pk, org, _outside) = without_a_copy().await;
    let voters = voters_of(&c, &org, 3).await;
    recorded_on_root(&c, &org, &voters, 0).await;
    let running = || c.nodes.iter().flatten().map(|r| &r.node);
    let leader = running().find(|n| n.leads_org(&org)).unwrap();
    let follows = |n: &&Arc<calimero_node::Node>| {
        voters.contains(&n.config.node_id) && n.config.node_id != leader.config.node_id
    };
    let (node, leader) = (
        Arc::clone(running().find(follows).unwrap()),
        Arc::clone(leader),
    );
    let clients = [&node, &leader].map(|n| c.client(n.config.node_id as usize - 1));
    let [there, at_leader] = clients;
    there.use_session(alice.session().await.unwrap()).await;
    at_leader.use_session(alice.session().await.unwrap()).await;
    let group = node.tenant_status(&org).unwrap().group;
    testing::silence_raft(&node.config.public_url, group, true);
    harness::poll::eventually(FOUNDED, "its copy knows no leader", || async {
        // A quiet group's voter goes on counting its leader: writes keep the group awake.
        let _awake = writes_metadata(&at_leader, &org, "port").await;
        let known = node.tenant_status(&org).unwrap().leader;
        known.map_or(Ok(()), Err)
    })
    .await;
    (c, node, there, leader, org)
}

/// One request, never sent again, that writes `org`'s metadata.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn writes_metadata(there: &Client, org: &str, at: &str) -> Result<serde_json::Value, Error> {
    let path = format!("orgs/{org}/metadata");
    let write = calimero_client::Request::new(reqwest::Method::POST, path);
    let write = write.json(json!({ "metadata": { "at": at } }));
    there.transport().json(write).await
}

/// A voter that hears of no leader of its organization's group finds the one the others follow: a
/// write there commits, once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_at_a_voter_cut_off_from_its_group_goes_to_the_leader_it_finds() {
    let (_c, _node, there, leader, org) = a_voter_cut_off().await;
    let asked = std::time::Instant::now();
    let written = writes_metadata(&there, &org, "sea").await;
    let took = asked.elapsed();
    let _written = written.unwrap_or_else(|e| panic!("{e} after {took:?}"));
    assert!(took < Duration::from_secs(8), "{took:?}");
    assert_eq!(leader.org_of(&org).unwrap().metadata["at"], "sea");
}

/// A leader that was found may have made the write it does not answer: the write is answered `503`
/// and sent to nobody again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_write_a_found_leader_may_have_made_is_not_sent_again() {
    let (_c, _node, there, leader, org) = a_voter_cut_off().await;
    let url = &leader.config.public_url;
    testing::lose_written_answers(url);
    let refused = writes_metadata(&there, &org, "sea").await.unwrap_err();
    assert!(
        matches!(refused, Error::Api { status: 503, .. }),
        "{refused}"
    );
    assert_eq!(testing::written_answers_lost(url), 1);
    assert_eq!(leader.org_of(&org).unwrap().metadata["at"], "sea");
}

/// Nodes that each take the others for the holders of an organization answer `503`: a request is
/// passed on once to each of the others, never back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_is_passed_on_once_when_every_holder_takes_another_for_one() {
    let (c, alice, _alice_pk, org, _outside) = without_a_copy().await;
    let voters = voters_of(&c, &org, 3).await;
    let nodes = voters.iter().map(|v| *v as usize - 1);
    let nodes: Vec<_> = nodes
        .map(|i| Arc::clone(&c.nodes[i].as_ref().unwrap().node))
        .collect();
    let there = c.client(voters[0] as usize - 1);
    there.use_session(alice.session().await.unwrap()).await;
    let bundle = there
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .unwrap()
        .hash;
    let passed_on = || nodes.iter().map(|n| n.relayed_requests()).sum::<u64>();
    let before = passed_on();
    for node in &nodes {
        node.read_org_remotely(&org, true);
    }
    let body = json!({ "name": "kv", "bundle": &bundle, "org": &org });
    let chosen = json!({ "name": "kv", "bundle": &bundle });
    let answers = [
        there.orgs().get(&org, None, None).await.map(drop),
        there
            .orgs()
            .metadata(&org, json!({ "at": "home" }))
            .await
            .map(drop),
        there.apps().create(harness::typed(body)).await.map(drop),
        there
            .apps()
            .create(harness::typed(chosen.clone()))
            .await
            .map(drop),
    ];
    for answer in answers {
        assert!(
            matches!(answer, Err(Error::Api { status: 503, .. })),
            "{answer:?}"
        );
    }
    // Each went to both of the others, by whichever node it was sent to.
    assert_eq!(passed_on(), before + 4 * 2);
    // One marked as relayed that is refused only once its handler began does not say nothing ran.
    let late = calimero_client::Request::new(reqwest::Method::POST, "apps")
        .header(
            reqwest::header::HeaderName::from_static("x-calimero-relayed"),
            reqwest::header::HeaderValue::from_static("1"),
        )
        .json(chosen);
    let late = there.transport().json(late).await.unwrap_err();
    assert!(late.to_string().contains("held on other nodes"), "{late}");
}

/// `POST /apps` names no organization in its path. Through a node that holds no copy of the
/// instance's organization, it is made on a node that does: at once when the body names the
/// organization, and once the node chose it (the account's only organization) otherwise, with
/// the organization it chose. Before, such a node judged the instance on root's mirror of the
/// organization, which lags it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_instance_made_through_a_node_without_a_copy_is_made_where_its_organization_is() {
    use calimero_client::types::OrgRole;

    let (c, alice, mut alice_pk, org, outside) = without_a_copy().await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    let (bob, _bob_pk) = signed_up(&c, outside, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut alice_pk))
        .await
        .unwrap();
    let bundle = bob
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();

    let before = node.relayed_requests();
    for body in [
        json!({ "name": "named", "bundle": &bundle, "org": &org }),
        json!({ "name": "chosen", "bundle": &bundle }),
    ] {
        let app = bob
            .apps()
            .create(harness::typed(body.clone()))
            .await
            .unwrap_or_else(|e| panic!("{body}: {e}"))
            .app_id;
        let in_org = node.sys(|s| s.apps.records.get(&app).map(|a| a.org.clone()));
        assert_eq!(in_org.as_deref(), Some(org.as_str()), "{body}");
    }
    // The first went to a holder; the second too, unless the first's replicas made this node a
    // holder (a node that runs one of an organization's apps holds the organization).
    let relayed = node.relayed_requests() - before;
    assert!(
        (1..=2).contains(&relayed),
        "each went to a holder: {relayed} relayed"
    );
    assert_eq!(node.fresh_without_copy(), 0, "no fresh read without a copy");
}

/// A consent request about an organization (here an invite of it) made through a node that
/// holds no copy of it is held by a node that does: its page is that node's, approving it
/// makes the invite, and a sign-up with the invite through the node without a copy judges the
/// invite on the organization's leader. Before, the request was judged on root's mirror, and
/// the sign-up refused a valid invite (root holds no organization's invites).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_consent_request_and_an_invite_through_a_node_without_a_copy() {
    use calimero_client::types::OrgRole;
    use calimero_identity::testing::SoftAuthenticator;

    let (c, alice, mut alice_pk, org, outside) = without_a_copy().await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    let (bob, bob_pk) = signed_up(&c, outside, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut alice_pk))
        .await
        .unwrap();

    let before = node.relayed_requests();
    let made: serde_json::Value = bob
        .transport()
        .json(
            calimero_client::Request::new(reqwest::Method::POST, "consent/requests").json(json!({
                "kind": "createInvite",
                "subject": { "org": &org, "role": "member" },
                "returnTo": format!("{}/back", harness::ORIGIN),
            })),
        )
        .await
        .unwrap();
    assert_eq!(node.relayed_requests(), before + 1, "made on a holder");
    let url = made["url"].as_str().unwrap().to_owned();
    assert!(
        !url.starts_with(&c.urls[outside]),
        "the page is the holder's: {url}"
    );
    let page = crate::consent_page::Page::new(&url);
    let mut on_page =
        SoftAuthenticator::with_key(&bob_pk, "localhost", &crate::consent_page::origin(&url));
    let ((code, done), _args) = page.approve(&c, &mut on_page).await;
    assert_eq!(code, 200, "{done}");
    let id = made["requestId"].as_str().unwrap();
    let result: serde_json::Value = bob
        .transport()
        .json(calimero_client::Request::new(
            reqwest::Method::GET,
            format!("consent/{id}/result"),
        ))
        .await
        .unwrap();
    let token = result["outcome"]["token"].as_str().unwrap().to_owned();

    let carol = c.client(outside);
    let mut carol_pk = SoftAuthenticator::new("localhost", harness::ORIGIN);
    let _s = carol
        .sign_up_invited(&mut carol_pk, "carol", Some(&token))
        .await
        .unwrap();
    let carol_id = harness::wire(carol.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let seen = harness::wire(alice.orgs().get(&org, None, None).await.unwrap());
    assert_eq!(seen["members"][&carol_id], "member", "{seen}");
    assert_eq!(node.fresh_without_copy(), 0, "no fresh read without a copy");
}

/// A fresh read of an organization through a node that holds no copy of it fails at once and
/// is counted (`Node::fresh_without_copy`), so a route that should relay never judges on root's
/// mirror, and the other tests' `fresh_without_copy() == 0` would see one that did. Before, it
/// waited for a copy the node would never get.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_fresh_read_through_a_node_without_a_copy_fails_at_once_and_is_counted() {
    let (c, _alice, _alice_pk, org, outside) = without_a_copy().await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    let started = std::time::Instant::now();
    assert!(!node.judges_org_fresh(&org).await, "refused");
    assert!(
        started.elapsed() < std::time::Duration::from_secs(1),
        "at once: {:?}",
        started.elapsed()
    );
    assert_eq!(node.fresh_without_copy(), 1, "counted");
    let voter = voters_of(&c, &org, 3).await[0];
    let holder = &c.nodes[(voter - 1) as usize].as_ref().unwrap().node;
    assert!(
        holder.judges_org_fresh(&org).await,
        "a voter reads its copy"
    );
    assert_eq!(
        holder.fresh_without_copy(),
        0,
        "a read with a copy is not counted"
    );
}

/// The organization a relaying node chose for `POST /apps` (`x-calimero-relay-org`) is taken
/// from an identified peer only: a client that sends it, to a node that holds the organization
/// or through one that relays, makes its instance where its body says. Before, a client could
/// name an organization past the one its body named or its release's instance mode chose.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_client_cannot_choose_the_organization_a_relaying_node_chose() {
    use calimero_client::types::OrgRole;
    use reqwest::header::{HeaderName, HeaderValue};

    let (c, alice, mut alice_pk, org, outside) = without_a_copy().await;
    let voters = voters_of(&c, &org, 3).await;
    let holder = (voters[0] - 1) as usize;
    let (bob, _bob_pk) = signed_up(&c, outside, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut alice_pk))
        .await
        .unwrap();
    let bobs = bob.orgs().create("Bobs", None, None).await.unwrap().org_id;
    let bundle = bob
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    // Bob through the node without a copy, and through a holder.
    let on_holder = c.client(holder);
    on_holder.use_session(bob.session().await.unwrap()).await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    for (via, client) in [("relayed", &bob), ("on a holder", &on_holder)] {
        let made: serde_json::Value = client
            .transport()
            .json(
                calimero_client::Request::new(reqwest::Method::POST, "apps")
                    .json(json!({ "name": via, "bundle": &bundle, "org": &org }))
                    .header(
                        HeaderName::from_static("x-calimero-relay-org"),
                        HeaderValue::from_str(&bobs).unwrap(),
                    ),
            )
            .await
            .unwrap_or_else(|e| panic!("{via}: {e}"));
        let app = made["appId"].as_str().unwrap();
        harness::poll::until(FOUNDED, "the app is recorded", || {
            node.sys(|s| s.apps.records.contains_key(app))
        })
        .await;
        let in_org = node.sys(|s| s.apps.records.get(app).map(|a| a.org.clone()));
        assert_eq!(in_org.as_deref(), Some(org.as_str()), "{via}");
    }
}

/// An existing account accepting an organization's invite through a node that holds no copy of
/// the organization: the consent request is made on a holder (root's invite directory names the
/// organization), and approving it makes the account a member. A sign-up with an invite through
/// that node unbinds the spent invite from root's directory, judged on the organization's leader.
/// Before, the request was judged on root's mirror, which holds no invites, and the spent
/// invite stayed bound.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_invite_accepted_or_spent_through_a_node_without_a_copy() {
    use calimero_identity::testing::SoftAuthenticator;

    let (c, alice, mut alice_pk, org, outside) = without_a_copy().await;
    let node = &c.nodes[outside].as_ref().unwrap().node;
    let token = alice
        .orgs()
        .invite_create(
            &org,
            harness::typed(json!({ "role": "member" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap()
        .token;

    // Dave, who has an account, accepts it through the node without a copy.
    let (dave, dave_pk) = signed_up(&c, outside, "dave").await;
    let dave_id = harness::wire(dave.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let before = node.relayed_requests();
    let made: serde_json::Value = dave
        .transport()
        .json(
            calimero_client::Request::new(reqwest::Method::POST, "consent/requests").json(json!({
                "kind": "acceptInvite",
                "subject": { "token": &token },
                "returnTo": format!("{}/back", harness::ORIGIN),
            })),
        )
        .await
        .unwrap();
    assert_eq!(node.relayed_requests(), before + 1, "made on a holder");
    let url = made["url"].as_str().unwrap().to_owned();
    assert!(
        !url.starts_with(&c.urls[outside]),
        "the page is the holder's: {url}"
    );
    let page = crate::consent_page::Page::new(&url);
    let mut on_page =
        SoftAuthenticator::with_key(&dave_pk, "localhost", &crate::consent_page::origin(&url));
    let ((code, done), _args) = page.approve(&c, &mut on_page).await;
    assert_eq!(code, 200, "{done}");
    let seen = harness::wire(alice.orgs().get(&org, None, None).await.unwrap());
    assert_eq!(seen["members"][&dave_id], "member", "{seen}");

    // Carol signs up with another invite through the same node: once spent, it leaves root's
    // directory.
    let token = alice
        .orgs()
        .invite_create(
            &org,
            harness::typed(json!({ "role": "member" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap()
        .token;
    let key = calimero_node::proof::invite_key(&token);
    assert!(node.sys(|s| s.orgs.invite_org.contains_key(&key)), "bound");
    let carol = c.client(outside);
    let mut carol_pk = SoftAuthenticator::new("localhost", harness::ORIGIN);
    let _s = carol
        .sign_up_invited(&mut carol_pk, "carol", Some(&token))
        .await
        .unwrap();
    harness::poll::until(FOUNDED, "the spent invite is unbound", || {
        node.sys(|s| !s.orgs.invite_org.contains_key(&key))
    })
    .await;
    assert_eq!(node.fresh_without_copy(), 0, "no fresh read without a copy");
}

/// A read relayed for an organization this node holds no copy of goes on to the next holder
/// when one does not answer: with the first holder it would ask stopped, a read through the
/// node without a copy still answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_relayed_read_goes_on_to_the_next_holder_when_one_is_down() {
    let (mut c, alice, _alice_pk, org, outside) = without_a_copy().await;
    // No leader has answered this node for the group yet, so it asks the voters in root's order.
    let first = c.nodes[outside].as_ref().unwrap().node.sys(|s| {
        let group = s.tenant_groups.get(&org).copied().unwrap();
        s.group_voters.get(&group).unwrap()[0]
    });
    let reader = c.client(outside);
    reader.use_session(alice.session().await.unwrap()).await;
    c.stop((first - 1) as usize).await;
    // When the stopped holder led the group, the next one answers `503` until it has a leader
    // again; the relay passes that on as any holder's answer.
    let seen = harness::poll::eventually(FOUNDED, "a read through the next holder", || {
        reader.orgs().get(&org, None, None)
    })
    .await;
    let seen = harness::wire(seen);
    assert_eq!(seen["orgId"], org.as_str(), "{seen}");
}

/// Wait until the running nodes agree on a leader of root, and the running holders of `org`'s
/// tenant group on one of it, neither of them `stopped`. A quiet group notices a stopped leader
/// only an election timeout after its last `Alive` notice and then elects, which can take
/// most of `read_wait` ([quiet groups](https://github.com/calimero-network/core/blob/master/docs/design/quiet-groups.md)):
/// a read made meanwhile answers `503`, and a test that reads at once races that election.
async fn led_without(c: &Cluster, org: &str, stopped: u64) {
    let agreed = |leaders: Vec<Option<u64>>| {
        leaders
            .first()
            .copied()
            .flatten()
            .is_some_and(|l| l != stopped && leaders.iter().all(|x| *x == Some(l)))
    };
    harness::poll::until(FOUNDED, "root and the tenant group lead again", || {
        let running = || c.nodes.iter().flatten().map(|r| &r.node);
        agreed(running().map(|n| n.system.status().leader).collect())
            && agreed(
                running()
                    .filter_map(|n| n.tenant_status(org))
                    .map(|s| s.leader)
                    .collect(),
            )
    })
    .await;
}

/// A client sends its next requests about an
/// organization to the node a relay named (`x-calimero-holders`), sparing the relay; when that
/// node stops, a read goes through the relay again, to another holder. Before, every request
/// through a node without a copy paid the relay.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_client_following_holders_skips_the_relay_after_its_first_request() {
    let (mut c, alice, _alice_pk, org, outside) = without_a_copy().await;
    let node = c.nodes[outside].as_ref().unwrap().node.clone();
    let reader = c.client(outside);
    reader.use_session(alice.session().await.unwrap()).await;
    let before = node.relayed_requests();
    for _ in 0..4 {
        let seen = harness::wire(reader.orgs().get(&org, None, None).await.unwrap());
        assert_eq!(seen["orgId"], org.as_str(), "{seen}");
    }
    assert_eq!(
        node.relayed_requests(),
        before + 1,
        "only the first was relayed"
    );
    // No leader has answered this node for the group, so the first holder it asked answered.
    let named = node.sys(|s| {
        let group = s.tenant_groups.get(&org).copied().unwrap();
        s.group_voters.get(&group).unwrap()[0]
    });
    c.stop((named - 1) as usize).await;
    // The stopped holder may have led the tenant group or root: until the survivors elect
    // another, a fresh read answers `503`, as the test above shows. Read once they have.
    led_without(&c, &org, named).await;
    let seen = harness::wire(reader.orgs().get(&org, None, None).await.unwrap());
    assert_eq!(seen["orgId"], org.as_str(), "{seen}");
    assert_eq!(
        node.relayed_requests(),
        before + 2,
        "relayed again once the holder stopped"
    );
}

/// An organization's tenant group lives on its three voters and the replicas of its apps only:
/// the group's leader adds an app's replicas as learners, every other node drops its copy, and
/// once the app is gone its replicas that do not vote drop theirs too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_is_held_by_its_voters_and_its_apps_replicas_only() {
    let c = Cluster::start(5).await;
    let (alice, _alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let voters: BTreeSet<u64> = voters_of(&c, &org, 3).await.into_iter().collect();
    let held = |want: &BTreeSet<u64>| {
        c.nodes
            .iter()
            .flatten()
            .all(|r| r.node.hosts_tenant(&org) == want.contains(&r.node.config.node_id))
    };
    let learners = || {
        c.nodes
            .iter()
            .flatten()
            .find_map(|r| r.node.tenant_status(&org).filter(|s| s.is_leader))
            .map(|s| s.learners.into_iter().collect::<BTreeSet<u64>>())
    };
    let grace = c.nodes[0].as_ref().unwrap().node.config.tenant_drop_grace + FOUNDED;
    // `learners` reads the leader's status (`Node::tenant_status`), which a node answers only
    // once its own root state names it a voter (`Node::meant_to_hold`), while `held` counts any
    // copy: right after the organization forms, a leader whose root lags holds the group and
    // answers no status. Both are waited for together, as below; read once, the learners were
    // `None` on a loaded runner.
    harness::poll::until(
        grace,
        "only the voters hold the organization, with no learners",
        || held(&voters) && learners() == Some(BTreeSet::new()),
    )
    .await;

    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(harness::typed(
            json!({ "name": "kv", "bundle": &bundle, "org": &org }),
        ))
        .await
        .unwrap()
        .app_id;
    let replicas: BTreeSet<u64> = c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps.records.get(&app).map(|a| a.replicas.clone()))
        .unwrap()
        .into_iter()
        .collect();
    let with_app: BTreeSet<u64> = voters.union(&replicas).copied().collect();
    harness::poll::until(
        grace,
        "the app's replicas hold the organization too",
        || held(&with_app) && learners() == Some(replicas.difference(&voters).copied().collect()),
    )
    .await;

    let _gone = alice.apps().delete(&app).await.unwrap();
    harness::poll::until(
        grace,
        "only the voters hold it once the app is gone",
        || held(&voters) && learners() == Some(BTreeSet::new()),
    )
    .await;
}

/// A node about to drop the copy it holds for an app that is gone keeps it once the group has made
/// it a voter: it may have confirmed entries by then, and it goes on from the ones it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_made_a_voter_as_it_drops_its_copy_keeps_it() {
    made_a_voter_as_it_drops_its_copy(Then::Synced).await;
}

/// The same while its disk does not sync: the copy is kept, and starts once the disk syncs again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_voter_whose_disk_does_not_sync_as_it_drops_its_copy_keeps_it() {
    made_a_voter_as_it_drops_its_copy(Then::DiskFails).await;
}

/// The same once the group writes that it votes no more: the copy runs on, not stopped and started
/// again, until the node knows that this is committed, and is dropped then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_voted_out_runs_its_copy_until_that_is_committed() {
    made_a_voter_as_it_drops_its_copy(Then::VotedOut).await;
}

/// The same once its copy knows no leader, while root does not name the node a voter yet: a read
/// and a write there are answered by a node that holds the organization, and by its own copy again
/// once that has a leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_voter_root_does_not_name_answers_through_a_holder_while_its_copy_has_no_leader() {
    made_a_voter_as_it_drops_its_copy(Then::LeaderGone).await;
}

/// ... and a request it confirmed its copy for goes on reading that copy.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_voter_root_does_not_name_keeps_reading_the_copy_it_confirmed() {
    made_a_voter_as_it_drops_its_copy(Then::LeaderGoneOnceConfirmed).await;
}

/// `node`, a voter that its root does not name, goes on reading its own copy of `org` for as long
/// as a request reads after confirming it, whenever the copy loses its leader. Leaves it without one.
async fn keeps_its_copy_once_confirmed(node: &Arc<calimero_node::Node>, org: &str) {
    let copy = node.tenant_copy(org).unwrap();
    let url = &node.config.public_url;
    // It loses its leader only where the test says so, and never leads.
    copy.raft().runtime_config().elect(false);
    let led = || async {
        testing::silence_raft(url, copy.id(), false);
        harness::poll::eventually(FOUNDED, "its copy is confirmed", || async {
            let own = |o: calimero_node::types::Org| o.metadata["at"] == "a holder";
            let current = node.judges_org_fresh(org).await && node.org_of(org).is_some_and(own);
            current.then_some(()).ok_or("not yet")
        })
        .await;
    };
    let lose_leader = || async {
        testing::silence_raft(url, copy.id(), true);
        let _asked = copy.raft().trigger().elect(false).await;
        harness::poll::until(FOUNDED, "its copy knows no leader", || {
            copy.status().leader.is_none()
        })
        .await;
    };
    let reads_its_copy = || {
        let read = node.org_of(org).unwrap().metadata;
        assert_eq!(read["at"], "a holder", "not its own copy: {read}");
    };

    led().await;
    lose_leader().await;
    reads_its_copy();

    // A request gives up after 5 s, which a loaded machine may take to get here: then another asks.
    let kept_on = async {
        loop {
            led().await;
            node.hold_leader_indexes(true);
            let confirms = tokio::spawn({
                let (node, org) = (Arc::clone(node), org.to_owned());
                async move { node.judges_org_fresh(&org).await }
            });
            harness::poll::until(FOUNDED, "it asks the leader", || {
                node.longest_leader_index_queue() > 0 || confirms.is_finished()
            })
            .await;
            lose_leader().await;
            harness::poll::until(FOUNDED, "its copy has had no leader for a while", || {
                node.reads_org_remotely_for_test(org)
            })
            .await;
            let asking = !confirms.is_finished();
            node.hold_leader_indexes(false);
            if confirms.await.unwrap() && asking {
                break;
            }
        }
    };
    let kept_on = tokio::time::timeout(FOUNDED, kept_on).await;
    kept_on.expect("the leader answers a request that asked before it was lost");
    reads_its_copy();
}

/// A node that no longer answers from its copy once a request confirmed it gives `503`: for a
/// standing a command carries, for a command that carries the organization, and for a request
/// judged on the organization or reading it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_command_carries_an_organization_from_the_confirmed_copy_only() {
    let (c, alice, _alice_pk, org, _outside) = without_a_copy().await;
    let voter = voters_of(&c, &org, 3).await[0] as usize;
    let node = Arc::clone(&c.nodes[voter - 1].as_ref().unwrap().node);
    let owner = harness::wire(alice.auth().me().await.unwrap())["accountId"].clone();
    let owner = owner.as_str().unwrap().to_owned();
    let bundle = alice.packages().bundle_put(harness::kv_wasm()).await;
    let bundle = bundle.unwrap().hash;
    let new = |name: &str| harness::typed(json!({ "name": name, "bundle": &bundle, "org": &org }));
    let app = alice.apps().create(new("kv")).await.unwrap().app_id;
    let called = app.clone();
    let there = Arc::new(c.client(voter - 1));
    there.use_session(alice.session().await.unwrap()).await;

    let turned_away = |asked: tokio::task::JoinHandle<bool>| {
        let (node, org) = (&node, &org);
        async move {
            let held = || node.holds_confirmed();
            harness::poll::until(FOUNDED, "the copy is confirmed", held).await;
            node.read_org_remotely(org, true);
            node.hold_confirmed(false);
            let turned_away = asked.await.unwrap();
            node.read_org_remotely(org, false);
            turned_away
        }
    };
    let is_503 = |e: &Error| matches!(e, Error::Api { status: 503, .. });

    node.hold_confirmed(true);
    let asked = tokio::spawn({
        let (node, org) = (Arc::clone(&node), org.clone());
        async move { node.standing_for_test(&org, &[&owner]).await.is_none() }
    });
    assert!(turned_away(asked).await, "a standing");

    node.hold_confirmed(true);
    let asked = tokio::spawn({
        let there = Arc::clone(&there);
        let grant = harness::typed(json!({ "kind": "org" }));
        async move {
            let set = there.apps().access(&app, vec![grant]).await;
            set.is_err_and(|e| is_503(&e))
        }
    });
    assert!(turned_away(asked).await, "an app's access");

    node.hold_confirmed(true);
    let asked = tokio::spawn({
        let (there, body) = (Arc::clone(&there), new("second"));
        async move { there.apps().create(body).await.is_err_and(|e| is_503(&e)) }
    });
    assert!(turned_away(asked).await, "a new app");

    let get = |path: String| calimero_client::Request::new(reqwest::Method::GET, path);
    for request in [
        get(format!("apps/{called}/presence")),
        get(format!("orgs/{org}")),
    ] {
        node.hold_confirmed(true);
        let what = format!("{request:?}");
        let asked = tokio::spawn({
            let there = Arc::clone(&there);
            async move {
                there
                    .transport()
                    .json(request)
                    .await
                    .is_err_and(|e| is_503(&e))
            }
        });
        assert!(turned_away(asked).await, "{what}");
    }
}

/// An app and its organization are read at the same place, wherever the node looks next.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_is_read_where_its_organization_was() {
    let (c, alice, _alice_pk, org, _outside) = without_a_copy().await;
    let voters = voters_of(&c, &org, 3).await;
    // A follower: a leader finds nobody else to ask.
    let node = harness::poll::eventually(FOUNDED, "a voter that follows", || {
        let follows = |n: &&Arc<calimero_node::Node>| {
            let led = n.tenant_status(&org).is_some_and(|s| s.leader.is_some());
            voters.contains(&n.config.node_id) && led && !n.leads_org(&org)
        };
        let found = c.nodes.iter().flatten().map(|r| &r.node).find(follows);
        std::future::ready(found.cloned().ok_or("none"))
    })
    .await;
    let bundle = alice.packages().bundle_put(harness::kv_wasm()).await;
    let body = json!({ "name": "kv", "bundle": bundle.unwrap().hash, "org": &org });
    let app = alice.apps().create(harness::typed(body)).await.unwrap();
    node.read_org_remotely(&org, true);
    node.hold_confirmed(true);
    let asked = node.remote_org_reads();
    let read = tokio::spawn({
        let (node, app) = (Arc::clone(&node), app.app_id.clone());
        async move { node.app_now_for_test(&app, "nobody").await }
    });
    let held = || node.holds_confirmed();
    harness::poll::until(FOUNDED, "the organization's leader answered", held).await;
    node.read_org_remotely(&org, false);
    node.hold_confirmed(false);
    assert_eq!(read.await.unwrap(), Ok((org, None)));
    assert_eq!(node.remote_org_reads(), asked + 2, "both from the leader");
}

/// A request waiting for an organization's group on a node that this group leaves is answered
/// then, not after `read_wait`: the entries it waits for are sent there no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_for_an_organization_ends_once_it_leaves_the_node() {
    let c = Cluster::start_dense_with(5, |cfg| cfg.read_wait = 2 * FOUNDED).await;
    let (alice, _alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice.orgs().create("Acme", None, None).await;
    let org = org.unwrap().org_id;
    let voters = voters_of(&c, &org, 3).await;
    recorded_on_root(&c, &org, &voters, 0).await;
    let id = (1..=5).find(|id| !voters.contains(id)).unwrap();
    let node = Arc::clone(&c.nodes[id as usize - 1].as_ref().unwrap().node);
    let bundle = alice.packages().bundle_put(harness::kv_wasm()).await;
    let body = json!({ "name": "kv", "bundle": bundle.unwrap().hash, "org": &org });
    let app = alice.apps().create(harness::typed(body)).await;
    let app = app.unwrap().app_id;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let on = vec![voters[0], voters[1], id];
    let sign = Some(&crate::common::operator_sign as &calimero_client::OperatorSigner<'_>);
    let _moved = ops.ops().set_replicas(&app, on, sign).await.unwrap();
    assert!(node.judges_org_fresh(&org).await, "it holds a copy");

    let copy = node.tenant_replica(&org).unwrap();
    let dir = &node.config.data_dir;
    calimero_log::testing::hold_apply(dir, copy.id());
    let ahead = copy.applied() + 1;
    let there = c.client(voters[0] as usize - 1);
    there.use_session(alice.session().await.unwrap()).await;
    let team = there
        .orgs()
        .team_create(
            &org,
            "Later",
            calimero_client::types::TeamJoin::Invite,
            None,
        )
        .await;
    let _team = team.unwrap();
    let waits = tokio::spawn({
        let (node, org, app) = (Arc::clone(&node), org.clone(), app.clone());
        async move {
            let from_a_peer = node.judges_app_at(&app, &org, ahead);
            tokio::join!(node.judges_org_fresh(&org), from_a_peer)
        }
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!waits.is_finished(), "both wait for the entry");
    let _gone = there.apps().delete(&app).await.unwrap();
    let ended = tokio::time::timeout(harness::poll::EVENTUALLY, waits).await;
    calimero_log::testing::release_apply(dir, copy.id());
    let ended = ended.expect("they end before `read_wait`").unwrap();
    assert_eq!(ended, (false, false), "neither reads the copy left behind");
}

/// ... also on a node that voted in the group, whose copy is never told that it was voted out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wait_for_an_organization_ends_once_its_vote_leaves_the_node() {
    let c = Cluster::start_dense_with(5, |cfg| cfg.read_wait = 2 * FOUNDED).await;
    let (alice, _alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice.orgs().create("Acme", None, None).await;
    let org = org.unwrap().org_id;
    let voters = voters_of(&c, &org, 3).await;
    recorded_on_root(&c, &org, &voters, 0).await;
    let running = |id: u64| Arc::clone(&c.nodes[id as usize - 1].as_ref().unwrap().node);
    let follows = |id: &u64| {
        let node = running(*id);
        !node.leads_org(&org) && !node.system.status().is_leader
    };
    let id = voters.iter().copied().find(follows).unwrap();
    let node = running(id);
    let copy = node.tenant_replica(&org).unwrap();
    testing::silence_raft(&node.config.public_url, copy.id(), true);
    let there = c.client(voters.iter().find(|v| **v != id).unwrap().to_owned() as usize - 1);
    there.use_session(alice.session().await.unwrap()).await;
    let invite = calimero_client::types::TeamJoin::Invite;
    let team = there.orgs().team_create(&org, "Later", invite, None).await;
    let _team = team.unwrap();
    let waits = tokio::spawn({
        let (node, org) = (Arc::clone(&node), org.clone());
        async move { node.judges_org_fresh(&org).await }
    });
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(!waits.is_finished(), "it waits for the entry");

    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let sign = Some(&harness::operator_sign as &calimero_client::OperatorSigner<'_>);
    let said = ops.ops().remove_node(&id.to_string(), sign).await;
    let said = said.unwrap_err().to_string();
    assert!(said.contains("draining"), "{said}");
    let ended = tokio::time::timeout(FOUNDED, waits).await;
    assert!(copy.status().voters.contains(&id), "its copy was told");
    let ended = ended.expect("it ends before `read_wait`").unwrap();
    assert!(!ended, "it does not read the copy left behind");
}

/// What happens to a node made a voter as it drops its copy.
#[derive(PartialEq)]
enum Then {
    LeaderGone,
    LeaderGoneOnceConfirmed,
    Synced,
    DiskFails,
    VotedOut,
}

async fn made_a_voter_as_it_drops_its_copy(then: Then) {
    let c = Cluster::start_with(5, |cfg| cfg.tenant_drop_grace = Duration::from_secs(1)).await;
    let node = |id: u64| {
        let mut running = c.nodes.iter().flatten();
        let found = running.find(|r| r.node.config.node_id == id);
        Arc::clone(&found.unwrap().node)
    };
    let (alice, _alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let voters: BTreeSet<u64> = voters_of(&c, &org, 3).await.into_iter().collect();
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .unwrap()
        .hash;
    let body = json!({ "name": "kv", "bundle": &bundle, "org": &org });
    let app = alice.apps().create(harness::typed(body)).await.unwrap();
    let leads_root = |id: u64| node(id).system.status().is_leader;
    let id = (1..=5).find(|id| !voters.contains(id) && !leads_root(*id));
    let id = id.unwrap();
    let learner = node(id);
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let on: Vec<u64> = voters.iter().copied().take(2).chain([id]).collect();
    let sign = Some(&crate::common::operator_sign as &calimero_client::OperatorSigner<'_>);
    let moved = ops.ops().set_replicas(&app.app_id, on, sign).await;
    let _moved = moved.unwrap();
    let url = learner.config.public_url.clone();
    harness::poll::until(FOUNDED, "the app's replica has a copy", || {
        learner
            .tenant_replica(&org)
            .is_some_and(|g| g.applied() > 0)
    })
    .await;
    let copy = learner.tenant_replica(&org).unwrap();

    testing::hold_placed_voters(&c.name, true);
    testing::park_removal(&url, RemovalStep::DroppingCopy);
    let _gone = alice.apps().delete(&app.app_id).await.unwrap();
    let grace = learner.config.tenant_drop_grace + FOUNDED;
    harness::poll::until(grace, "it is about to drop its copy", || {
        testing::removal_is_parked(&url)
    })
    .await;
    // Its root is not told that it votes: only its own look at the group can say so.
    testing::silence_raft(&url, SYSTEM_GROUP, true);
    // The group's leader may remove the learner again before it votes: try until it does.
    harness::poll::eventually(FOUNDED, "the group makes it a voter", || async {
        let leads = |v: &u64| {
            node(*v)
                .tenant_replica(&org)
                .filter(|g| g.status().is_leader)
        };
        let leader = voters.iter().find_map(leads).ok_or("no leader")?;
        let soon = tokio::time::Instant::now() + Duration::from_secs(5);
        let addr = learner.config.public_url.clone();
        let added = leader.add_learner(id, addr, soon).await;
        added.map_err(|e| e.to_string())?;
        let with_it = voters.iter().copied().chain([id]).collect();
        let changed = leader.change_voters(with_it, soon).await;
        changed.map_err(|e| e.to_string())
    })
    .await;
    harness::poll::until(FOUNDED, "it knows that it votes", || {
        copy.status().voters.contains(&id)
    })
    .await;
    let had = copy.applied();
    let group = copy.id();
    testing::silence_raft(&url, group, true);
    let dir = learner.config.data_dir.clone();
    // Its newest log would win it an election the other voters begin.
    copy.raft().runtime_config().elect(false);
    if then == Then::VotedOut {
        // Its leader's last entry may still have been on the way and take this one's place, and the
        // status follows a moment after the answer.
        let shows = "its copy shows it voted out";
        harness::poll::eventually(harness::poll::EVENTUALLY, shows, || async {
            if !copy.status().voters.contains(&id) {
                return Ok(());
            }
            let voted_out = calimero_log::testing::voters_after(&copy, voters.clone()).await;
            Err(learner.engine.handle_rpc(group, voted_out).await)
        })
        .await;
    }
    if then == Then::DiskFails {
        calimero_log::testing::fail_syncs(&dir);
    }
    testing::release_removal(&url);
    if then == Then::DiskFails {
        harness::poll::until(FOUNDED, "the copy waits for the disk", || {
            learner.kept_tenants_waiting() == 1
        })
        .await;
        assert!(learner.tenant_copy(&org).is_none(), "not without a sync");
        calimero_log::testing::heal_syncs(&dir);
    }
    harness::poll::until(FOUNDED, "it goes on from the entries it had", || {
        learner
            .tenant_copy(&org)
            .is_some_and(|now| !Arc::ptr_eq(&now, &copy) && now.applied() >= had)
    })
    .await;
    if then == Then::VotedOut {
        let runs = learner.tenant_copy(&org).unwrap();
        runs.raft().runtime_config().elect(false);
        tokio::time::sleep(learner.config.tenant_drop_grace * 2).await;
        let now = learner.tenant_copy(&org).unwrap();
        assert!(Arc::ptr_eq(&now, &runs), "it was stopped");
        harness::poll::eventually(FOUNDED, "it knows that this is committed", || async {
            let committed = calimero_log::testing::all_committed(&now).await;
            let answer = learner.engine.handle_rpc(group, committed).await;
            let counts = now.counted_voters().contains(&id);
            if counts {
                Err(answer)
            } else {
                Ok(())
            }
        })
        .await;
        harness::poll::until(grace, "it drops its copy", || {
            learner.tenant_copy(&org).is_none()
        })
        .await;
        testing::silence_raft(&url, group, false);
        testing::silence_raft(&url, SYSTEM_GROUP, false);
        testing::hold_placed_voters(&c.name, false);
        return;
    }
    if then == Then::LeaderGone {
        // A new client each time: one that was answered by a holder asks that holder next.
        let there = || async {
            let there = c.client(id as usize - 1);
            there.use_session(alice.session().await.unwrap()).await;
            there
        };
        let now = learner.tenant_copy(&org).unwrap();
        let leaderless = || now.status().leader.is_none();
        let elsewhere = || learner.reads_org_remotely_for_test(&org);
        // Behind its leader, no pass in the background confirms its copy, which it would read again.
        let missed = json!({ "at": "the leader" });
        let _ok = alice.orgs().metadata(&org, missed).await.unwrap();
        harness::poll::until(FOUNDED, "its copy has had no leader for a while", elsewhere).await;
        let passed_on = learner.relayed_requests();
        let told = json!({ "at": "a holder" });
        let _ok = (there().await.orgs().metadata(&org, told).await).unwrap();
        let read = there().await.orgs().get(&org, None, None).await.unwrap();
        let read = harness::wire(read);
        assert_eq!(read["metadata"]["at"], "a holder", "{read}");
        assert_eq!(learner.relayed_requests(), passed_on + 2);
        assert!(leaderless() && now.counted_voters().contains(&id));
    }
    if then == Then::LeaderGoneOnceConfirmed {
        let told = json!({ "at": "a holder" });
        let _ok = alice.orgs().metadata(&org, told).await.unwrap();
        keeps_its_copy_once_confirmed(&learner, &org).await;
    }
    testing::silence_raft(&url, group, false);
    testing::silence_raft(&url, SYSTEM_GROUP, false);

    let told = json!({ "told": true });
    let _ok = alice.orgs().metadata(&org, told.clone()).await.unwrap();
    harness::poll::until(FOUNDED, "it takes new entries", || {
        learner.tenant_replica(&org).is_some_and(|now| {
            now.read_local(|m, _| m.state.orgs.records[&org].metadata["told"] == told["told"])
        })
    })
    .await;
    testing::hold_placed_voters(&c.name, false);
}

/// `POST /apps/{app}/move` names the app in its path, so the relay sends it to a holder of the
/// app's organization, and its target organization in its body (`toOrg`), which that node may
/// hold no copy of. Moved through a replica of the app that holds no copy of the target, the
/// app moves, the target's admin judged by its tenant group's leader. Before, the replica read
/// the target fresh as if it held it, `Node::org_fresh` refused, and the move answered `503`
/// (`calimero_org_fresh_reads_without_copy_total` went up).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_moves_through_its_replica_to_an_organization_the_replica_holds_no_copy_of() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names the nodes by number.
    let c = Cluster::start_dense(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let from = alice
        .orgs()
        .create("From", None, None)
        .await
        .unwrap()
        .org_id;
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(harness::typed(
            json!({ "name": "kv", "bundle": &bundle, "org": &from }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let replicas = c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .sys(|s| s.apps.records.get(&app).map(|a| a.replicas.clone()))
        .unwrap();
    // A target organization whose group votes apart from one of the app's replicas: three
    // voters and three replicas of five nodes, so one of a few organizations has one.
    let mut found = None;
    for i in 0..ORGS {
        let to = alice
            .orgs()
            .create(&format!("To {i}"), None, None)
            .await
            .unwrap()
            .org_id;
        let voters = voters_of(&c, &to, 3).await;
        if let Some(r) = replicas.iter().find(|r| !voters.contains(r)) {
            found = Some((to, (*r - 1) as usize));
            break;
        }
    }
    let (to, via) = found.expect("an organization voting apart from a replica of the app");
    let node = &c.nodes[via].as_ref().unwrap().node;
    harness::poll::until(FOUNDED, "the replica holds no copy of the target", || {
        node.sys(|s| {
            s.tenant_groups
                .get(&to)
                .is_some_and(|g| s.group_voters.contains_key(g))
        }) && node.reads_org_remotely_for_test(&to)
            && !node.reads_org_remotely_for_test(&from)
    })
    .await;
    let on_replica = c.client(via);
    on_replica.use_session(alice.session().await.unwrap()).await;

    let without_copy = node.fresh_without_copy();
    let moved = on_replica
        .apps()
        .app_move(&app, &to, Some(false), Some(&mut alice_pk))
        .await
        .unwrap_or_else(|e| panic!("moved through a replica without the target: {e}"));
    assert_eq!(moved.org, to);
    assert_eq!(
        node.fresh_without_copy(),
        without_copy,
        "no fresh read without a copy"
    );
}

/// The operator's request for an app whose only recorded node is down reaches a voter of the app's
/// organization through a node that holds no copy of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operators_request_reaches_the_organizations_voters_when_the_named_node_is_down() {
    let mut c = Cluster::start(5).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = (alice.packages().bundle_put(harness::kv_wasm()).await)
        .map(|b| b.hash)
        .unwrap();
    let app = (alice.apps())
        .create(harness::typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let org = (c.nodes[0].as_ref().unwrap().node)
        .sys(|s| s.apps.records.get(&app).map(|a| a.org.clone()))
        .unwrap();
    let voters = voters_of(&c, &org, 3).await;
    let out: Vec<u64> = (1..=5).filter(|id| !voters.contains(id)).collect();
    let (named, via) = (out[0], (out[1] - 1) as usize);
    let moved = |c: &Cluster, on: usize| {
        let (ops, app, voters) = (c.client(on), app.clone(), voters.clone());
        async move {
            ops.use_api_key("ops-secret").await;
            (ops.ops())
                .set_replicas(&app, voters, Some(&harness::operator_sign))
                .await
        }
    };
    harness::poll::eventually(FOUNDED, "the app is on the voters", || async {
        let on = c.app_leader(&app).ok_or("no leader")?;
        moved(&c, on).await.map(drop).map_err(|_| "refused")
    })
    .await;
    harness::poll::until(FOUNDED, "the nodes it left drop it", || {
        let hosts = (c.nodes.iter().flatten()).filter(|r| r.node.hosted(&app).is_some());
        hosts.count() == 3
    })
    .await;
    c.stop((named - 1) as usize).await;
    // The record names a node the app is not on, which is down.
    let voter = &c.nodes[(voters[0] - 1) as usize].as_ref().unwrap().node;
    let statement = harness::operator_statement(
        &app,
        "__set_replicas",
        &json!({ "org": org, "replicas": [named] }),
    );
    let signature = harness::operator_sign(&statement.operator_message(&voter.config.cluster));
    let proof = json!(OperatorProof {
        statement,
        signature: hex::encode(signature),
        at: 0,
    });
    let begins = voter.sys(|s| MoveStep::Begin {
        org: org.clone(),
        epoch: s.apps.records[&app].replicas_epoch,
    });
    let every: Vec<u64> = voters.iter().copied().chain([named]).collect();
    for (replicas, step) in [(every, begins), (vec![named], MoveStep::Finish)] {
        let write = SystemCmd::SetReplicas {
            app_id: app.clone(),
            replicas,
            step: Some(step),
            proof: proof.clone(),
        };
        let _written = voter.sys_write(&write).await.unwrap();
    }

    let node = &c.nodes[via].as_ref().unwrap().node;
    node.read_org_remotely(&org, true);
    let before = node.relayed_requests();
    // Taken by the group's leader, or by another voter, which records where the app is.
    if let Err(e) = moved(&c, via).await {
        assert_eq!(e.code(), Some("NOT_LEADER"), "{e}");
    }
    assert!(node.relayed_requests() > before);
    let recorded: std::collections::BTreeSet<u64> =
        voter.sys(|s| s.apps.records[&app].replicas.iter().copied().collect());
    assert_eq!(recorded, voters.iter().copied().collect());
}

/// A move into an organization whose tenant group is electing its leader waits for that leader
/// on a node that holds no copy of it. Before, it answered `503` after one pass over the voters.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_moves_into_an_organization_whose_group_is_electing_its_leader() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it stops the target's leader. The election
    // outlasts the requests before the read of the target, and `read_wait` the election.
    let mut c = Cluster::start_dense_with(5, |cfg| {
        cfg.raft.election_min_ms = 2_500;
        cfg.raft.election_max_ms = 3_500;
        cfg.read_wait = std::time::Duration::from_secs(8);
    })
    .await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let from = alice
        .orgs()
        .create("From", None, None)
        .await
        .unwrap()
        .org_id;
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .unwrap()
        .hash;
    let app = alice
        .apps()
        .create(harness::typed(
            json!({ "name": "kv", "bundle": &bundle, "org": &from }),
        ))
        .await
        .unwrap()
        .app_id;
    let node = |i: usize| c.nodes[i].as_ref().unwrap().node.clone();
    let replicas = node(0)
        .sys(|s| s.apps.records.get(&app).map(|a| a.replicas.clone()))
        .unwrap();
    // A target one of the app's replicas has no vote in, led by a node that leads neither root
    // nor the source: a wait for their elections would outlast the target's.
    let mut found = None;
    for i in 0..2 * ORGS {
        let to = alice
            .orgs()
            .create(&format!("To {i}"), None, None)
            .await
            .unwrap()
            .org_id;
        let voters = voters_of(&c, &to, 3).await;
        let leader = harness::poll::found(FOUNDED, "the target's group has a leader", || {
            (0..5).find(|i| node(*i).leads_org(&to))
        })
        .await;
        let via = replicas.iter().find(|r| !voters.contains(r));
        let leads_other = node(leader).system.status().is_leader || node(leader).leads_org(&from);
        if let Some(via) = via.filter(|_| !leads_other) {
            found = Some((to, (*via - 1) as usize, leader));
            break;
        }
    }
    let (to, via, leader) = found.expect("a target voting apart from a replica of the app");
    let on = node(via);
    harness::poll::until(
        FOUNDED,
        "the replica holds no copy of the seeded target",
        || {
            on.sys(|s| {
                s.tenant_groups
                    .get(&to)
                    .is_some_and(|g| s.group_voters.contains_key(g))
            }) && on.reads_org_remotely_for_test(&to)
                && !on.reads_org_remotely_for_test(&from)
        },
    )
    .await;
    let on_replica = c.client(via);
    on_replica.use_session(alice.session().await.unwrap()).await;

    c.crash(leader).await;
    let led = c
        .nodes
        .iter()
        .flatten()
        .any(|r| r.node.tenant_status(&to).is_some_and(|s| s.is_leader));
    assert!(!led, "the target's group is still electing");
    let moved = on_replica
        .apps()
        .app_move(&app, &to, Some(false), Some(&mut alice_pk))
        .await
        .unwrap_or_else(|e| panic!("moved once the target had a leader: {e}"));
    assert_eq!(moved.org, to);
}

/// Root's record of a tenant group's voters follows its voters once they are settled, even when
/// it still names a learner that never became a voter. A move of a voter off a draining node
/// names the old and new voters on root first and adds the new one as a learner; when the
/// voter change does not land, the next reconcile may pick another node, one that is a learner
/// already (an app's replica), and names nothing. The group then votes on its new voters while
/// root still names the drained node and the learner left over, and the leader took that
/// learner for a move under way, so it never recorded the voters again: the drained node's
/// removal answered `503 ... still vote on it` for good, as the five-node upgrade path did
/// (<https://github.com/calimero-network/core/issues/5970>). Here root is left naming the
/// group's voters and such a learner, and the leader records its voters alone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn roots_record_drops_a_learner_left_over_from_a_move_once_the_voters_are_settled() {
    use calimero_node::system::SystemCmd;

    let c = Cluster::start(5).await;
    let (alice, _alice_pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    // An organization's app moved onto two of its group's voters and a node that is not one,
    // which the group's leader then adds as a learner (its apps are placed on its voters, so
    // the operator moves it).
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let app = alice
        .apps()
        .create(harness::typed(
            json!({ "name": "kv", "bundle": &bundle, "org": &org }),
        ))
        .await
        .unwrap()
        .app_id;
    let mut voters = voters_of(&c, &org, 3).await;
    let learner = (1..=5u64).find(|n| !voters.contains(n)).unwrap();
    harness::poll::until(FOUNDED, "the app has a leader", || {
        c.app_leader(&app).is_some()
    })
    .await;
    let ops = c.client(c.app_leader(&app).unwrap());
    ops.use_api_key("ops-secret").await;
    let _moved = ops
        .ops()
        .set_replicas(
            &app,
            vec![voters[0], voters[1], learner],
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    voters.sort_unstable();
    recorded_on_root(&c, &org, &voters, 0).await;
    let leader_learners = || {
        c.nodes
            .iter()
            .flatten()
            .find_map(|r| r.node.tenant_status(&org).filter(|s| s.is_leader))
            .map(|s| s.learners)
    };
    harness::poll::until(
        FOUNDED,
        "the app's replica is a learner of the group",
        || leader_learners().is_some_and(|l| l.contains(&learner)),
    )
    .await;

    // Root names the voters and the learner, as a move that chose another node leaves it.
    let node = &c.nodes[0].as_ref().unwrap().node;
    let group = node
        .sys(|s| s.tenant_groups.get(&org).copied())
        .expect("the organization's group");
    let mut named = voters.clone();
    named.push(learner);
    named.sort_unstable();
    let _ok = node
        .sys_write(&SystemCmd::NoteGroupVoters {
            group,
            voters: named,
        })
        .await
        .unwrap();

    // The group's voters are settled: its leader records them alone.
    recorded_on_root(&c, &org, &voters, 0).await;
}

/// The operator's request about an app, reaching a node that holds no copy of the app's
/// organization, is judged there against that node's own ops token and goes on to a replica
/// without it, vouched for over the peer channel: it is answered as on a replica (here
/// `409 NOT_INSTALLED`, before `503`). A request without the token is refused where it arrived
/// and relayed nowhere, and a client's own vouch header counts for nothing
/// ([An organization a node holds no copy of](https://calimero-network.github.io/core/protocol/reads/#an-organization-a-node-holds-no-copy-of)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_operators_request_through_a_node_without_a_copy_is_vouched_for_by_that_node() {
    use calimero_node::system::{Authority, Governance};

    let c = Cluster::start_with(5, |cfg| {
        cfg.governance = Governance {
            app_upgrades: Authority::Operator,
            ..Governance::default()
        };
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(harness::typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;
    let org = node
        .sys(|s| s.apps.records.get(&app).map(|a| a.org.clone()))
        .unwrap();
    node.read_org_remotely(&org, true);
    let path = format!("ops/apps/{app}/upgrade");
    let upgrade = || {
        calimero_client::Request::new(reqwest::Method::POST, path.clone())
            .json(json!({ "package": "com.test.never-installed", "version": "1.0.0" }))
    };

    let before = node.relayed_requests();
    let wrong = c.client(0);
    wrong.use_api_key("not-the-ops-token").await;
    let e = wrong.transport().json(upgrade()).await.unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    let forged = c.client(0);
    let e = forged
        .transport()
        .json(upgrade().header(
            reqwest::header::HeaderName::from_static("x-calimero-relay-operator"),
            reqwest::header::HeaderValue::from_static("1"),
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("FORBIDDEN"), "{e}");
    assert_eq!(
        node.relayed_requests(),
        before,
        "a request without the ops token is refused where it arrived"
    );

    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let e = ops.transport().json(upgrade()).await.unwrap_err();
    assert_eq!(e.code(), Some("NOT_INSTALLED"), "{e}");
    assert!(
        node.relayed_requests() > before,
        "the operator's request went to a replica through the relay"
    );
    assert_eq!(
        node.fresh_without_copy(),
        0,
        "no fresh read judged without a copy"
    );
}

/// How long root's mirror may take to show a membership change in a listing; generous, as
/// other clusters share the machine.
const LISTING_LAG_BOUND: std::time::Duration = std::time::Duration::from_secs(30);

/// Whether `GET /apps` answers `app`, as the caller of `client` sees it.
async fn lists(client: &Client, app: &str) -> bool {
    let list = client.apps().list(None, None, None, None).await.unwrap();
    list.items.iter().any(|a| a.app_id == app)
}

/// An organization with an app, and a node that is neither a voter of the organization nor a
/// replica of the app, so it holds no copy: `(org, app, that node's index, holder's index)`.
/// Three voters and three replicas of five nodes leave one out for some of a few organizations.
async fn app_in_an_org_a_node_holds_no_copy_of(
    c: &Cluster,
    alice: &Client,
) -> (String, String, usize, usize) {
    let bundle = alice
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    for i in 0..ORGS {
        let org = alice
            .orgs()
            .create(&format!("Org {i}"), None, None)
            .await
            .unwrap()
            .org_id;
        let voters = voters_of(c, &org, 3).await;
        let app = alice
            .apps()
            .create(harness::typed(
                json!({ "name": "kv", "bundle": &bundle, "org": &org }),
            ))
            .await
            .unwrap()
            .app_id;
        let replicas = c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.apps.records.get(&app).map(|a| a.replicas.clone()))
            .unwrap();
        let out = (0..5usize).find(|n| {
            let id = *n as u64 + 1;
            !voters.contains(&id) && !replicas.contains(&id)
        });
        if let Some(n) = out {
            return (org, app, n, (voters[0] - 1) as usize);
        }
    }
    panic!("no organization with a node outside its voters and its app's replicas");
}

/// Whether `client`'s `GET /apps/{app}` opens the app, or is refused `NOT_FOUND` (a relayed
/// request judged on a holder); any other answer fails the test.
async fn opens(client: &Client, app: &str) -> bool {
    match client.apps().get(app).await {
        Ok(_) => true,
        Err(e) => {
            assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
            false
        }
    }
}

/// Keeps every node from mirroring a tenant to root, or lets them again.
fn hold_mirrors(c: &Cluster, hold: bool) {
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::hold_mirror(&r.node.config.public_url, hold);
    }
}

/// `bob_id` added to `org` through `at_holder`: `bob` (on a node without a copy) opens `app` at
/// once, and this waits for his listing to show it, answering how long that took.
async fn added_to_the_listing(
    at_holder: &Client,
    bob: &Client,
    org: &str,
    app: &str,
    bob_id: &str,
    alice_pk: &mut calimero_identity::testing::SoftAuthenticator,
) -> std::time::Duration {
    use calimero_client::types::OrgRole;

    let _ = at_holder
        .orgs()
        .set_member(org, bob_id, OrgRole::Member, Some(alice_pk))
        .await
        .unwrap();
    let added = std::time::Instant::now();
    assert!(
        opens(bob, app).await,
        "the added member opens the app at once"
    );
    while !lists(bob, app).await {
        assert!(
            added.elapsed() < LISTING_LAG_BOUND,
            "the added member's listing never showed the app"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    added.elapsed()
}

/// `GET /apps` through a node that holds no copy of an organization judges membership on
/// root's mirror, which trails the tenant group. A member added through a holder opens the app
/// at once and sees the organization's apps listed there after the mirror's lag (printed). A
/// member removed through a holder is refused the app at once, and while root's mirror is held
/// back the listing still shows it; once the mirror catches up the listing drops it (lag
/// printed, with the mirror not held).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_listing_through_a_node_without_a_copy_trails_a_membership_change_by_the_mirrors_lag() {
    use std::time::Instant;

    let c = Cluster::start(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (org, app, n, holder) = app_in_an_org_a_node_holds_no_copy_of(&c, &alice).await;
    let node = &c.nodes[n].as_ref().unwrap().node;
    let grace = node.config.tenant_drop_grace + FOUNDED;
    harness::poll::until(grace, "the node holds no copy of the organization", || {
        node.reads_org_remotely_for_test(&org)
    })
    .await;
    let (bob, _bob_pk) = signed_up(&c, n, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(!lists(&bob, &app).await, "a non-member lists nothing");
    assert!(!opens(&bob, &app).await, "a non-member opens nothing");

    let at_holder = c.client(holder);
    let _s = at_holder.sign_in(&mut alice_pk).await.unwrap();
    eprintln!(
        "listing lag, member added: {:?}",
        added_to_the_listing(&at_holder, &bob, &org, &app, &bob_id, &mut alice_pk).await
    );

    // Removed with the mirror running: the lag as it is.
    let _ = at_holder
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut alice_pk))
        .await
        .unwrap();
    let removed = Instant::now();
    assert!(
        !opens(&bob, &app).await,
        "the removed member is refused at once"
    );
    while lists(&bob, &app).await {
        assert!(
            removed.elapsed() < LISTING_LAG_BOUND,
            "the removed member's listing still shows the app"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    eprintln!("listing lag, member removed: {:?}", removed.elapsed());

    // Removed with the mirror held back: the window is certain, not a race.
    let _ = added_to_the_listing(&at_holder, &bob, &org, &app, &bob_id, &mut alice_pk).await;
    hold_mirrors(&c, true);
    let _ = at_holder
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut alice_pk))
        .await
        .unwrap();
    assert!(
        !opens(&bob, &app).await,
        "the removed member is refused at once"
    );
    assert!(
        lists(&bob, &app).await,
        "the listing still shows the app while root's mirror is behind"
    );
    assert!(!opens(&bob, &app).await, "listed, and still refused");
    hold_mirrors(&c, false);
    let released = Instant::now();
    while lists(&bob, &app).await {
        assert!(
            released.elapsed() < LISTING_LAG_BOUND,
            "the listing never dropped the app once the mirror ran again"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    eprintln!(
        "listing lag after the mirror was held: {:?}",
        released.elapsed()
    );
    assert_eq!(node.fresh_without_copy(), 0, "no fresh read without a copy");
}

/// An organization `bob`, an admin of it, owns an app in, and a node that is neither a voter of
/// the organization nor a replica of the app: `(org, app, that node's index, a holder's index)`.
async fn bobs_app_in_an_org_a_node_holds_no_copy_of(
    c: &Cluster,
    alice: &Client,
    alice_pk: &mut calimero_identity::testing::SoftAuthenticator,
    bob: &Client,
    bob_id: &str,
) -> (String, String, usize, usize) {
    use calimero_client::types::OrgRole;

    let bundle = bob
        .packages()
        .bundle_put(harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    for i in 0..ORGS {
        let org = alice
            .orgs()
            .create(&format!("Org {i}"), None, None)
            .await
            .unwrap()
            .org_id;
        let voters = voters_of(c, &org, 3).await;
        let _ = alice
            .orgs()
            .set_member(&org, bob_id, OrgRole::Admin, Some(alice_pk))
            .await
            .unwrap();
        let app = bob
            .apps()
            .create(harness::typed(
                json!({ "name": "kv", "bundle": &bundle, "org": &org }),
            ))
            .await
            .unwrap()
            .app_id;
        let replicas = c.nodes[0]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.apps.records.get(&app).map(|a| a.replicas.clone()))
            .unwrap();
        let out = (0..5usize).find(|n| {
            let id = *n as u64 + 1;
            !voters.contains(&id) && !replicas.contains(&id)
        });
        if let Some(n) = out {
            return (org, app, n, (voters[0] - 1) as usize);
        }
    }
    panic!("no organization with a node outside its voters and its app's replicas");
}

/// Whether `GET /auth/apps` answers `app`, as the caller of `client` sees it.
async fn account_lists(client: &Client, app: &str) -> bool {
    let report = client.auth().account_apps(None, None).await.unwrap();
    report.items.iter().any(|a| a.app == app)
}

/// `GET /auth/apps` reads an organization from its tenant group on a node that holds a copy,
/// and from root's mirror on one that holds none. An owner removed from the organization,
/// with root's mirror held back, no longer lists their app through a holder and still lists
/// it through a node without a copy, until the mirror catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_accounts_apps_through_a_node_without_a_copy_trail_a_removal_a_holder_sees_at_once() {
    let c = Cluster::start(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, _bob_pk) = signed_up(&c, 0, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let (org, app, n, holder) =
        bobs_app_in_an_org_a_node_holds_no_copy_of(&c, &alice, &mut alice_pk, &bob, &bob_id).await;
    let node = &c.nodes[n].as_ref().unwrap().node;
    let grace = node.config.tenant_drop_grace + FOUNDED;
    harness::poll::until(grace, "the node holds no copy of the organization", || {
        node.reads_org_remotely_for_test(&org)
    })
    .await;
    let session = bob.session().await.unwrap();
    let (bob_at_n, bob_at_holder) = (c.client(n), c.client(holder));
    bob_at_n.use_session(session.clone()).await;
    bob_at_holder.use_session(session).await;
    assert!(
        account_lists(&bob_at_n, &app).await,
        "listed before the removal"
    );
    assert!(account_lists(&bob_at_holder, &app).await);

    let at_holder = c.client(holder);
    let _s = at_holder.sign_in(&mut alice_pk).await.unwrap();
    // An admin approves the organization's upgrades, which root's mirror says on every node
    // (`SystemState::may_upgrade`): demoted first, so only membership keeps the app listed.
    let _ = at_holder
        .orgs()
        .set_member(
            &org,
            &bob_id,
            calimero_client::types::OrgRole::Member,
            Some(&mut alice_pk),
        )
        .await
        .unwrap();
    harness::poll::until(FOUNDED, "root's mirror shows the owner as a member", || {
        !node.sys(|s| s.approves_upgrades(&org, &bob_id))
    })
    .await;
    hold_mirrors(&c, true);
    let _ = at_holder
        .orgs()
        .remove_member(&org, &bob_id, Some(&mut alice_pk))
        .await
        .unwrap();
    assert!(
        !account_lists(&bob_at_holder, &app).await,
        "a holder reads the tenant group: the app is gone at once"
    );
    assert!(
        account_lists(&bob_at_n, &app).await,
        "a node without a copy reads root's mirror, which is behind"
    );
    hold_mirrors(&c, false);
    let released = std::time::Instant::now();
    while account_lists(&bob_at_n, &app).await {
        assert!(
            released.elapsed() < LISTING_LAG_BOUND,
            "the listing never dropped the app once the mirror ran again"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    eprintln!(
        "account apps lag after the mirror was held: {:?}",
        released.elapsed()
    );
}

/// `GET /auth/me`, private releases in `GET /packages` and the updates page read root's mirror
/// of each organization on every node, a holder included. With the mirror held back, an admin
/// added through a holder is judged a member by the holder at once (they read the
/// organization), yet through the same holder lists no organization in `/auth/me`, sees no
/// private release of it and gets none of it on the updates page, until the mirror catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn three_listings_read_roots_mirror_on_a_holder_too() {
    use calimero_client::types::OrgRole;

    let c = Cluster::start(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let holder = (voters_of(&c, &org, 3).await[0] - 1) as usize;
    let at_holder = c.client(holder);
    let _s = at_holder.sign_in(&mut alice_pk).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let _ = at_holder
        .packages()
        .upload(
            crate::cluster::mpk("com.acme.tool", "1.0.0", &harness::kv_wasm(), &publisher),
            Some(&org),
        )
        .await
        .unwrap();
    let (bob, _bob_pk) = signed_up(&c, holder, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let node = &c.nodes[holder].as_ref().unwrap().node;
    let me_lists = || async {
        let me = bob.auth().me().await.unwrap();
        me.orgs.iter().any(|o| o.org_id == org)
    };
    let packages_list = || async {
        let list = bob.packages().list(None, None).await.unwrap();
        list.items.iter().any(|p| p.package == "com.acme.tool")
    };
    let page_lists = || async {
        let orgs = calimero_node::testing::updates_page_orgs(node, &bob_id).await;
        orgs.contains(&org)
    };
    assert!(!me_lists().await && !packages_list().await && !page_lists().await);

    hold_mirrors(&c, true);
    let _ = at_holder
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut alice_pk))
        .await
        .unwrap();
    let _ = bob.orgs().get(&org, None, None).await.unwrap();
    assert!(
        !me_lists().await,
        "/auth/me reads root's mirror on a holder"
    );
    assert!(
        !packages_list().await,
        "/packages reads root's mirror on a holder"
    );
    assert!(
        !page_lists().await,
        "the updates page reads root's mirror on a holder"
    );
    hold_mirrors(&c, false);
    let released = std::time::Instant::now();
    loop {
        let (me, packages, page) = (me_lists().await, packages_list().await, page_lists().await);
        if me && packages && page {
            break;
        }
        assert!(
            released.elapsed() < LISTING_LAG_BOUND,
            "once the mirror ran again: /auth/me {me}, /packages {packages}, updates page {page}"
        );
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    eprintln!(
        "three listings lag after the mirror was held: {:?}",
        released.elapsed()
    );
}

/// A node that holds no copy of `org`, told to read it as such a node does, once root records
/// whom it asks; `among` the given nodes' ids.
async fn holds_no_copy(c: &Cluster, org: &str, among: &[u64]) -> Option<usize> {
    let voters = voters_of(c, org, 3).await;
    let outside = among.iter().find(|id| !voters.contains(id))?;
    let outside = usize::try_from(outside - 1).unwrap();
    let node = &c.nodes[outside].as_ref().unwrap().node;
    harness::poll::until(FOUNDED, "root records the group's voters", || {
        node.sys(|s| {
            let group = s.tenant_groups.get(org);
            group.is_some_and(|g| s.group_voters.contains_key(g))
        })
    })
    .await;
    node.read_org_remotely(org, true);
    Some(outside)
}

/// A route that names its organization in no path is never relayed: a node without a copy asks
/// the organization's leader who manages a package's origins and who may make an upgrade key, at
/// once after a change, and an alias, which opens nothing, is set there too.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_without_a_copy_serves_the_routes_that_name_no_organization() {
    use calimero_client::types::OrgRole;

    let (c, alice, mut alice_pk, org, outside) = without_a_copy().await;
    let package = "com.test.kv";
    let up = alice.packages().upload(release("0.1.0"), Some(&org));
    let _package = up.await.unwrap();
    bind_publisher(&alice, &mut alice_pk, &org).await;
    let app = json!({ "name": "a", "package": package, "org": org });
    let app = alice.apps().create(harness::typed(app)).await.unwrap();
    let app = app.app_id;
    // The app may have been placed here.
    c.nodes[outside]
        .as_ref()
        .unwrap()
        .node
        .read_org_remotely(&org, true);
    let (bob, mut bob_pk) = signed_up(&c, outside, "bob").await;
    let bob_id = harness::wire(bob.auth().me().await.unwrap())["accountId"]
        .as_str()
        .unwrap()
        .to_owned();

    let node = &c.nodes[outside].as_ref().unwrap().node;
    let refused = |e: calimero_client::Error| match e {
        calimero_client::Error::Api { status, .. } => status,
        other => panic!("not an API refusal: {other}"),
    };
    for (role, want) in [(OrgRole::Admin, None), (OrgRole::Member, Some(403))] {
        let members = alice.orgs();
        let set = members.set_member(&org, &bob_id, role.clone(), Some(&mut alice_pk));
        let _set = set.await.unwrap();
        let (packages, on) = (bob.packages(), "https://kv.example.com");
        let list = packages.origins_list(package, None, None).await;
        let add = packages.origins_add(package, on, None, None, Some(&mut bob_pk));
        let add = add.await.err().map(refused);
        let remove = packages.origins_remove(package, on, Some(&mut bob_pk));
        let remove = remove.await.err().map(refused);
        let key = json!({ "label": "ci", "upgrades": { "app": app } });
        let key = (bob.auth()).apikey_create(harness::typed(key), Some(&mut bob_pk));
        let answers = [
            list.err().map(refused),
            add,
            remove,
            key.await.err().map(refused),
        ];
        assert_eq!(answers, [want; 4], "{role:?}");
        let alias = bob.auth().alias_set("mine", &app).await;
        assert!(alias.is_ok(), "{role:?}: {alias:?}");
    }
    assert_eq!(node.fresh_without_copy(), 0);
}

/// A publisher's run moves apps of organizations the node that drives it holds no copy of: it
/// asks each one's leader who may upgrade it, and takes the restore point an undo goes back to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_publishers_run_moves_apps_of_organizations_its_node_holds_no_copy_of() {
    let c = Cluster::start(5).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let made = alice.orgs().create("Publisher", None, None).await.unwrap();
    let publisher = made.org_id;
    let holders = voters_of(&c, &publisher, 3).await;
    let mut found = None;
    for _ in 0..12 {
        let made = alice.orgs().create("Customer", None, None).await.unwrap();
        if let Some(at) = holds_no_copy(&c, &made.org_id, &holders).await {
            found = Some((made.org_id, at));
            break;
        }
    }
    let (customer, at) = found.expect("a customer voting beside the publisher's nodes");
    for version in ["0.1.0", "0.2.0"] {
        for org in [&publisher, &customer] {
            let up = alice.packages().upload(release(version), Some(org));
            let _package = up.await.unwrap();
        }
    }
    let app = json!({
        "name": "a", "package": "com.test.kv", "version": "0.1.0", "org": customer,
    });
    let app = alice.apps().create(harness::typed(app)).await.unwrap();
    let app = app.app_id;
    bind_publisher(&alice, &mut alice_pk, &publisher).await;

    let by = c.client(at);
    by.use_session(alice.session().await.unwrap()).await;
    let orgs = by.orgs();
    let run = orgs.publisher_upgrade(
        &publisher,
        "com.test.kv",
        "0.2.0",
        None,
        None,
        Some(&mut alice_pk),
    );
    let run = harness::wire(run.await.unwrap());
    let run = run["runId"].as_str().unwrap();
    let node = &c.nodes[at].as_ref().unwrap().node;
    let run = harness::poll::found(FOUNDED * 2, "the run finished", || {
        let o = node.org_of(&publisher)?;
        o.upgrade_runs.get(run).filter(|r| r.finished).cloned()
    })
    .await;
    assert!(run.done.contains(&app), "{run:?}");
    harness::poll::until(FOUNDED, "root holds the upgrade", || {
        node.sys(|s| s.apps.records[&app].restore_point.is_some())
    })
    .await;
    assert_eq!(node.fresh_without_copy(), 0);
}
