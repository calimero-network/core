//! The system group: its rows, snapshots, leaderless and failed writes, and
//! recovery from a stopped group.

use super::*;

/// A system write waits for a leader until its deadline (`SYSTEM_WRITE_TIMEOUT`), not
/// for a fixed number of tries. The system leader and one more node stop, so the one
/// left has no leader; a write sent there then commits once a stopped node is back,
/// about 8 s later. Before, it gave up after 50 tries of 150 ms with `503 the system
/// group has no leader`, which a client signing in right after a node died saw
/// (calimero-client-py `test_keeps_serving_after_a_node_dies`).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_system_write_waits_for_a_leader_until_its_deadline() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it stops nodes to take the system group's
    // quorum away, which three more voters would keep.
    let mut c = Cluster::start_dense(3).await;
    let (_alice, _pk) = signed_up(&c, 0, "alice").await;
    let leader = (0..3)
        .find(|i| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader)
        .expect("a system leader");
    let survivor = (leader + 1) % 3;
    let other = (leader + 2) % 3;
    c.stop(leader).await;
    c.stop(other).await;
    let node = std::sync::Arc::clone(&c.nodes[survivor].as_ref().unwrap().node);
    let started = std::time::Instant::now();
    // A second genesis: refused when it applies, which proves it reached a leader.
    let genesis = |node: std::sync::Arc<calimero_node::Node>| async move {
        node.sys_write(&calimero_node::system::SystemCmd::Genesis {
            governance: calimero_node::system::Governance::default(),
            release: None,
            operator_key: None,
            nodes: Vec::new(),
        })
        .await
    };
    let write = tokio::spawn(genesis(std::sync::Arc::clone(&node)));
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(
        !write.is_finished(),
        "the write gave up without a leader before its deadline"
    );
    c.restart(other).await;
    let mut e = write
        .await
        .unwrap()
        .expect_err("a second genesis is refused");
    // The restarted node may not have rejoined and elected inside the first write's
    // remaining 2 s on a loaded runner; a write sent now must still reach the leader.
    if e.code == "UNAVAILABLE" {
        e = genesis(node)
            .await
            .expect_err("a second genesis is refused");
    }
    assert_eq!(e.code, "REJECTED", "after {:?}: {e:?}", started.elapsed());
}

/// A restarted node reads its system state back from its system groups' rows, with
/// no entry applied: every apply of root and of the session groups is held from the
/// moment it starts, yet it holds the accounts, passkeys, used proofs and sessions it
/// held before, at the index it had applied, and no checkpoint row
/// ([The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restarted_node_reads_its_system_state_from_its_rows_without_replaying() {
    use calimero_node::system::SystemState;
    let mut c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let (_bob, _pk) = signed_up(&c, 0, "bob").await;
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    // Every write so far has applied on node 1, root and session groups alike: a restart
    // re-applies a committed entry it had not, which the held applies below would stop.
    let node = &c.nodes[0].as_ref().unwrap().node;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "node 1 applied each system group's last entry",
        || {
            let mine = node.root_and_session_statuses();
            let leaders: Vec<_> = c
                .nodes
                .iter()
                .flatten()
                .flat_map(|r| r.node.root_and_session_statuses())
                .filter(|s| s.is_leader)
                .collect();
            mine.len() == leaders.len()
                && leaders.iter().all(|l| {
                    mine.iter()
                        .any(|m| m.group == l.group && Some(m.applied) >= l.last_log)
                })
        },
    )
    .await;
    type Seen = (bool, Vec<String>, usize, usize, usize);
    let seen = |states: &[(String, SystemState)]| -> Seen {
        let root = &states[0].1;
        let sessions: usize = states
            .iter()
            .filter(|(name, _)| name.starts_with("session:"))
            .map(|(_, s)| s.sessions.refresh.len())
            .sum();
        (
            root.accounts.records.contains_key(&alice_id),
            root.accounts.records.keys().collect(),
            root.accounts.credentials.len(),
            root.used_proofs.len(),
            sessions,
        )
    };
    let sessions = |states: &[(String, SystemState)]| {
        states
            .iter()
            .filter(|(n, _)| n.starts_with("session:"))
            .count()
    };
    let states = node.system_family_states();
    let session_groups = sessions(&states);
    let before = seen(&states);
    let applied = node.system.applied();
    let dir = node.config.data_dir.clone();
    assert!(
        before.0 && before.2 >= 2 && before.3 >= 2 && before.4 >= 2,
        "{before:?}"
    );

    let held: Vec<u64> = std::iter::once(1)
        .chain(calimero_node::Node::session_group_ids())
        .collect();
    for g in &held {
        calimero_log::testing::hold_apply(&dir, *g);
    }
    c.restart(0).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    // The session groups open once the node is up.
    let mut states = node.system_family_states();
    for _ in 0..100 {
        if sessions(&states) == session_groups {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
        states = node.system_family_states();
    }
    let opened = |states: &[(String, SystemState)]| -> Vec<(String, usize)> {
        states
            .iter()
            .map(|(name, st)| (name.clone(), st.sessions.refresh.len()))
            .collect()
    };
    let unformed = node.sys(|s| {
        calimero_node::Node::session_group_ids()
            .iter()
            .filter(|g| !s.formed_groups.contains(g))
            .count()
    });
    assert_eq!(
        sessions(&states),
        session_groups,
        "the session groups did not all open in 10 s of the restart: open {:?} (group, refresh rows), \
         expected {session_groups} session groups; root applied {}, session groups root does not \
         record formed: {unformed}",
        opened(&states),
        node.system.applied(),
    );
    let after = seen(&states);
    let reopened = node.system.applied();
    let checkpoint = node
        .engine
        .group_state(1)
        .get(calimero_log::machine::CHECKPOINT_KEY);
    for g in &held {
        calimero_log::testing::release_apply(&dir, *g);
    }
    assert_eq!(
        after,
        before,
        "read back from the rows, nothing applied; groups after {:?}",
        opened(&states)
    );
    assert_eq!(reopened, applied, "resumed at the index it had applied");
    assert!(checkpoint.is_none(), "no checkpoint row");
}

/// A node stopped while an apply of a held group waits releases its store: the held apply
/// gives up with the node, so a restart on the same data directory opens it at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stopped_node_with_an_apply_held_releases_its_store() {
    let mut c = Cluster::start(3).await;
    let _ = signed_up(&c, 0, "alice").await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.data_dir.clone();
    let held = calimero_node::Node::session_group_ids();
    for g in &held {
        calimero_log::testing::hold_apply(&dir, *g);
    }
    let waiting = || {
        held.iter()
            .any(|g| calimero_log::testing::apply_waiting(&dir, *g))
    };
    // A sign-up through another node reaches node 1 only as a follower of the session groups
    // it does not lead, where the apply waits.
    for n in 0..40 {
        if waiting() {
            break;
        }
        let name = format!("held{n}");
        let _ = tokio::time::timeout(Duration::from_secs(2), signed_up(&c, 1, &name)).await;
    }
    assert!(waiting(), "no apply reached the hold");
    c.stop(0).await;
    let stopped = std::time::Instant::now();
    c.start_again(0).await;
    for g in &held {
        calimero_log::testing::release_apply(&dir, *g);
    }
    assert!(
        stopped.elapsed() < Duration::from_secs(5),
        "{:?}",
        stopped.elapsed()
    );
}

/// A system replica that was down while the others snapshotted and purged their logs
/// catches up by installing a snapshot of root's rows, and then holds the same state, to
/// the digest, as the replica it came from
/// ([The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lagging_system_replica_installs_a_snapshot_of_roots_rows() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it stops a node by index and has every
    // other one purge its log, so that only a snapshot brings it up; three more voters, which
    // may lead and did not purge, would send it the log instead.
    let mut c = Cluster::start_dense(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let leader = (0..3)
        .find(|i| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader)
        .unwrap();
    let lagging = (leader + 1) % 3;
    let lagged_at = c.nodes[lagging].as_ref().unwrap().node.system.applied();
    c.stop(lagging).await;

    // While it is down: new accounts, then every other node snapshots root and
    // purges its log, so only a snapshot brings the lagging node up.
    let mut ids = Vec::new();
    for name in ["bob", "carol", "dave"] {
        let (cl, _pk) = signed_up(&c, leader, name).await;
        ids.push(
            cl.auth().me().await.map(wire).unwrap()["accountId"]
                .as_str()
                .unwrap()
                .to_owned(),
        );
    }
    let _ = alice;
    let target = c.nodes[leader].as_ref().unwrap().node.system.applied();
    for i in (0..3).filter(|i| *i != lagging) {
        let g = &c.nodes[i].as_ref().unwrap().node.system;
        g.snapshot_through(target, Duration::from_secs(30))
            .await
            .unwrap();
        g.purge_log_through(target, Duration::from_secs(30))
            .await
            .unwrap();
    }

    c.start_again(lagging).await;
    let node = &c.nodes[lagging].as_ref().unwrap().node;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let installed = || {
        node.engine
            .snapshot_file(1)
            .unwrap()
            .map(|(index, _, _)| index)
    };
    while node.system.applied() < target || installed().is_none() {
        assert!(
            std::time::Instant::now() < deadline,
            "node {lagging} did not catch up to {target}: applied {}, snapshot {:?}",
            node.system.applied(),
            installed()
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(
        installed().is_some_and(|i| i > lagged_at),
        "no snapshot installed past {lagged_at}: {:?}",
        installed()
    );
    for id in &ids {
        assert!(
            node.sys(|s| s.accounts.records.contains_key(id)),
            "the installed rows hold {id}"
        );
    }
    // Same entries applied, same rows: the digests agree once both stand at one index.
    let from = &c.nodes[leader].as_ref().unwrap().node.system;
    let mut agreed = false;
    for _ in 0..100 {
        let (ours, theirs) = (from.digests().unwrap(), node.system.digests().unwrap());
        if ours.applied.index == theirs.applied.index {
            assert_eq!(
                ours.applied.digest, theirs.applied.digest,
                "at {}",
                ours.applied.index
            );
            agreed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(agreed, "the two never stood at one index");
}

/// A session group's leader adds the system members it lacks as learners, and one that is
/// down holds up none of the others. The leader waited for each to catch up, with no time
/// limit, so a member down at that moment held its reconcile pass, and every session group
/// it tends after, until the member came back; a sign-in whose session lands in a group not
/// yet on the node it was sent to answered `503` for that long
/// ([The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_learner_that_is_down_holds_up_no_other_learner_of_a_session_group() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it names a session group's learners by
    // node and stops one.
    let mut c = Cluster::start_dense(6).await;
    let shards = u32::try_from(calimero_node::Node::session_group_ids().len()).unwrap();
    let leading = |c: &Cluster, k: u32| {
        c.nodes.iter().flatten().find_map(|r| {
            let st = r.node.session_status(k)?;
            st.is_leader.then(|| (r.node.config.node_id, st))
        })
    };
    // A session group with two learners at least, as its leader sees it.
    let (k, x, y) = harness::poll::found(
        harness::poll::EVENTUALLY,
        "a session group with two learners",
        || {
            (0..shards).find_map(|k| {
                let (_, st) = leading(&c, k)?;
                let mut learners = st.learners;
                learners.sort_unstable();
                Some((k, *learners.first()?, *learners.get(1)?))
            })
        },
    )
    .await;
    let at = |c: &Cluster, id: u64| {
        c.nodes
            .iter()
            .position(|r| r.as_ref().is_some_and(|r| r.node.config.node_id == id))
            .unwrap()
    };
    // `x` is down and both leave the group: the leader's next pass adds `x` first, then `y`.
    let down = at(&c, x);
    c.stop(down).await;
    // On whichever node leads the group now (it moves to its preferred voter), tried again
    // while the leader's own change of the group's members (a third learner) is under way.
    let c = &c;
    harness::poll::eventually(
        harness::poll::EVENTUALLY,
        "x and y removed",
        || async move {
            let (leader, _) = leading(c, k).ok_or_else(|| eyre::eyre!("no leader"))?;
            let node = &c.nodes[at(c, leader)].as_ref().unwrap().node;
            node.remove_session_learners(k, [x, y].into()).await
        },
    )
    .await;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "the up learner joins the session group again while the one before it is down",
        || leading(c, k).is_some_and(|(_, st)| st.learners.contains(&y)),
    )
    .await;
}

/// A system write the group cannot commit answers `503 UNAVAILABLE` in
/// bounded time instead of waiting forever. eu-shared-2 (2026-10-30): its
/// system group could not commit, and a sign-up and a node registration each
/// waited until the proxy in front of merod cut them at 30 s, so the caller
/// saw a dropped connection rather than why.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_system_write_that_cannot_commit_answers_unavailable() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it stops nodes to take the system group's
    // quorum away, which three more voters would keep.
    let mut c = Cluster::start_dense(3).await;
    let leader = (0..3)
        .find(|i| c.nodes[*i].as_ref().unwrap().node.system.status().is_leader)
        .expect("a system leader");
    // A first account, so the cluster is known to commit while it has its voters.
    let _ = signed_up(&c, leader, "alice").await;
    for i in (0..3).filter(|i| *i != leader) {
        c.stop(i).await;
    }

    let bob = c.client(leader);
    let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
    let started = std::time::Instant::now();
    let answer = tokio::time::timeout(Duration::from_secs(60), bob.sign_up(&mut pk, "bob")).await;
    let waited = started.elapsed();
    let e = answer
        .expect("the write must be answered, not left hanging past 60 s")
        .expect_err("a write the system group cannot commit must fail");
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
    assert!(
        waited < Duration::from_secs(25),
        "answered only after {waited:?}"
    );
}

/// A node whose system-group core stopped on a write the disk
/// refused (EIO, ENOSPC) stayed out of the cluster until the process restarted:
/// openraft treats it as fatal, and nothing started the core again. Now the group
/// reads its state again from the disk and restarts the core, waiting
/// `calimero_log::RESTART_FIRST` first, and the node catches up and serves what
/// the cluster wrote meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_whose_system_group_stopped_on_a_disk_error_rejoins_on_its_own() {
    let c = Cluster::start(3).await;
    let (_alice, _pk) = signed_up(&c, 0, "alice").await;
    let leader = system_leader(&c).await;
    let follower = (leader + 1) % 3;
    let node = |i: usize| std::sync::Arc::clone(&c.nodes[i].as_ref().unwrap().node);
    let accounts = |i: usize| node(i).sys(|s| s.accounts.records.len());
    let before = accounts(leader);
    calimero_log::testing::fail_applies(
        c._dirs[follower].path(),
        calimero_node::node::SYSTEM_GROUP,
        1,
    );
    let (_bob, _pk) = signed_up(&c, leader, "bob").await;
    let stopped = within(Duration::from_secs(10), || {
        let n = node(follower);
        n.system.stopped().is_some() || n.system.status().restarts > 0
    })
    .await;
    assert!(
        stopped,
        "the injected disk error never reached the follower"
    );
    // The cluster goes on writing; the follower comes back and has it all.
    let (_carol, _pk) = signed_up(&c, leader, "carol").await;
    let caught_up = within(Duration::from_secs(30), || accounts(follower) >= before + 2).await;
    assert!(
        caught_up,
        "the follower's system group stays stopped: {} accounts there, {} on the leader",
        accounts(follower),
        accounts(leader)
    );
    let status = node(follower).system.status();
    assert_eq!(status.stopped, None, "{status:?}");
    assert!(status.restarts >= 1, "{status:?}");
}

/// Reads of the system group on one node take turns. One whose answer is lost holds the turn
/// while the group's Raft core runs; once the core stopped on a disk error, on a node that runs
/// on, it ends, and the next read runs against the restarted core and sees what the cluster
/// wrote meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_lost_system_read_gives_its_turn_back_when_the_core_restarts() {
    let c = Cluster::start(3).await;
    let (_alice, _pk) = signed_up(&c, 0, "alice").await;
    let leader = system_leader(&c).await;
    let follower = (leader + 1) % 3;
    let node = std::sync::Arc::clone(&c.nodes[follower].as_ref().unwrap().node);
    let before = node.sys(|s| s.accounts.records.len());
    let (dir, group) = (c._dirs[follower].path(), calimero_node::node::SYSTEM_GROUP);
    let fresh = || {
        let node = std::sync::Arc::clone(&node);
        tokio::spawn(async move { node.sys_fresh().await })
    };
    calimero_log::testing::lose_answers(dir, group, calimero_log::testing::Asked::Read);
    let mut lost = fresh();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut lost)
            .await
            .is_err(),
        "the read was answered"
    );
    calimero_log::testing::stop_losing_answers(dir, group);
    let mut queued = fresh();
    assert!(
        tokio::time::timeout(Duration::from_secs(1), &mut queued)
            .await
            .is_err(),
        "the second read did not wait for the turn"
    );
    calimero_log::testing::fail_applies(dir, group, 1);
    let (_bob, _pk) = signed_up(&c, leader, "bob").await;
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        (lost.await.unwrap(), queued.await.unwrap())
    });
    let _answers = ended.await.expect("the reads outlive the core they asked");
    let restarted = within(Duration::from_secs(10), || {
        let status = node.system.status();
        status.restarts > 0 && status.stopped.is_none()
    });
    assert!(restarted.await, "the group stays stopped");
    let next = tokio::time::timeout(Duration::from_secs(5), async {
        while !node.sys_fresh().await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    });
    next.await.expect("the restarted core serves no fresh read");
    assert_eq!(node.sys(|s| s.accounts.records.len()), before + 1);
}

/// Whether `done` holds within `limit`, looking every 20 ms.
async fn within(limit: Duration, done: impl Fn() -> bool) -> bool {
    let deadline = tokio::time::Instant::now() + limit;
    while tokio::time::Instant::now() < deadline {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    false
}

/// One system voter down does not stop organizations from being made and used: the voter
/// that would found a new organization's tenant group first (`group % voters`) is stopped,
/// and another voter founds it, with the membership root recorded for it, once the founder
/// has not within its head start. Before, only that voter could, and the organization's
/// every write waited for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_organization_is_usable_while_the_voter_that_would_found_its_group_is_down() {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it stops the founder it finds among three
    // system voters by index, where a sparse cluster has six and founds no group on the first
    // three.
    let mut c = Cluster::start_dense(3).await;
    let node = |c: &Cluster, i: usize| std::sync::Arc::clone(&c.nodes[i].as_ref().unwrap().node);
    let n0 = node(&c, 0);
    let gid = n0.sys(|s| s.next_tenant_group.max(1 << 32));
    let mut voters = n0.system.status().voters;
    voters.sort_unstable();
    let founder_id = voters[usize::try_from(gid % 3).unwrap()];
    let founder = (0..3)
        .find(|i| node(&c, *i).config.node_id == founder_id)
        .unwrap();
    let other = (0..3).find(|i| *i != founder).unwrap();
    let (alice, mut a) = signed_up(&c, other, "alice").await;
    c.stop(founder).await;
    let deadline = std::time::Instant::now() + Duration::from_secs(60);
    let org = loop {
        match alice.orgs().create("Acme", None, None).await {
            Ok(o) => break wire(o)["orgId"].as_str().unwrap().to_owned(),
            Err(e) => {
                assert!(std::time::Instant::now() < deadline, "never made: {e}");
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    };
    let renamed = loop {
        match alice.orgs().rename(&org, "Acme Two", Some(&mut a)).await {
            Ok(r) => break r,
            Err(e) => {
                assert!(
                    std::time::Instant::now() < deadline,
                    "the organization's writes never went through: {e}"
                );
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        }
    };
    let _ = renamed;
    let n = node(&c, other);
    assert_eq!(n.org_of(&org).map(|o| o.name), Some("Acme Two".to_owned()));
}

/// A cluster in which the voter that would found the next organization's group is behind on
/// root, so it never sees the organization: the cluster, that voter and the group's id.
async fn next_founder_behind(
    configure: impl Fn(&mut calimero_node::Config),
) -> (Cluster, Client, usize, u64) {
    // Dense, never sparse (`CALIMERO_TEST_SPARSE`): it picks the founder among three voters.
    let c = Cluster::start_dense_with(3, configure).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    // Not node 0, which answers alice, nor root's leader, whose applies every write waits for.
    let (founder, group) = loop {
        let group = node(0).sys(|s| {
            s.next_tenant_group
                .max(calimero_node::system::shard::TENANT_GROUP_BASE)
        });
        let next = usize::try_from(group % 3).unwrap();
        if next != 0 && !node(next).system.status().is_leader {
            break (next, group);
        }
        let _other = alice.orgs().create("Other", None, None).await.unwrap();
    };
    let dir = &node(founder).config.data_dir;
    calimero_log::testing::hold_apply(dir, calimero_node::node::SYSTEM_GROUP);
    (c, alice, founder, group)
}

/// The voter picked to found a new organization's group is behind on root and has not seen the
/// organization: another voter founds it, so the first request about the organization answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_organization_answers_at_once_while_its_founder_is_behind() {
    // The request waits a few times `read_wait`, well under `Node::founding_grace` (8 s here).
    let (c, alice, founder, _) = next_founder_behind(|cfg| {
        cfg.read_wait = Duration::from_secs(1);
        cfg.raft.election_max_ms = 2_000;
    })
    .await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    let read = alice.orgs().get(&org, None, None).await;
    let dir = &c.nodes[founder].as_ref().unwrap().node.config.data_dir;
    calimero_log::testing::release_apply(dir, calimero_node::node::SYSTEM_GROUP);
    read.unwrap_or_else(|e| panic!("another voter founds the group: {e}"));
}

/// The founder root recorded for a group never initializes it (it stopped in between, or is
/// behind on root): another of the recorded voters does, once `Node::founding_grace` passed.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_group_is_founded_by_another_voter_when_its_recorded_founder_does_not() {
    let (c, alice, founder, group) = next_founder_behind(|_| {}).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let mut voters = vec![1, 2, 3];
    voters.rotate_left(founder);
    let _ok = node
        .sys_write(&calimero_node::system::SystemCmd::FoundGroup { group, voters })
        .await
        .unwrap();
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .unwrap()
        .org_id;
    harness::poll::until(harness::poll::EVENTUALLY, "the group has a leader", || {
        node.tenant_status(&org).is_some_and(|s| s.leader.is_some())
    })
    .await;
    assert_eq!(
        node.sys(|s| s.tenant_groups.get(&org).copied()),
        Some(group)
    );
    let dir = &c.nodes[founder].as_ref().unwrap().node.config.data_dir;
    calimero_log::testing::release_apply(dir, calimero_node::node::SYSTEM_GROUP);
}

/// At first boot the other founders may see root seconds later: the node that sees it first does
/// not stand in for them, or it would found, and lead, every session group itself.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn session_groups_spread_their_leaders_when_the_other_founders_are_late() {
    let c = Cluster::start_dense_with(3, |cfg| {
        cfg.raft.election_max_ms = 4_000; // `Node::founding_grace` well past the hold below
        if cfg.node_id != 1 {
            let (dir, root) = (cfg.data_dir.clone(), calimero_node::node::SYSTEM_GROUP);
            calimero_log::testing::hold_apply(&dir, root);
            let _release = std::thread::spawn(move || {
                // Counted from root's first entry, whenever its first election ends.
                let deadline = std::time::Instant::now() + harness::poll::EVENTUALLY;
                while !calimero_log::testing::apply_waiting(&dir, root)
                    && std::time::Instant::now() < deadline
                {
                    std::thread::sleep(Duration::from_millis(20));
                }
                std::thread::sleep(calimero_node::node::FOUNDER_HEAD_START * 6);
                calimero_log::testing::release_apply(&dir, root);
            });
        }
    })
    .await;
    let leading = || {
        let led = |n: &calimero_node::Node| n.session_leads().iter().filter(|(_, l)| *l).count();
        c.nodes
            .iter()
            .flatten()
            .map(|r| led(&r.node))
            .collect::<Vec<_>>()
    };
    harness::poll::until(
        harness::poll::EVENTUALLY,
        "every session group is led",
        || leading().iter().sum::<usize>() == calimero_node::system::shard::SESSION_SHARDS as usize,
    )
    .await;
    let leading = leading();
    assert!(
        leading.iter().filter(|led| **led > 0).count() > 1,
        "{leading:?}"
    );
}
