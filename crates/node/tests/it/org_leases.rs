//! The read lease of the organizations' and session groups: who takes it, what it saves, and that no
//! request is judged on an organization older than what was committed before it
//! ([Strong views use a lease](https://calimero-network.github.io/core/protocol/reads/#strong-views-use-a-lease)).

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::types::OrgRole;
use calimero_client::Client;
use calimero_log::Group;
use calimero_node::system::SystemMachine;
use calimero_node::{testing, Config, Node};

use crate::harness::poll::{found, until, EVENTUALLY};
use crate::harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster};

// Every cluster here is dense, never sparse (`CALIMERO_TEST_SPARSE`): each node holds the groups.
type Family = Arc<Group<SystemMachine>>;

/// Asks for the clock sources on every pass.
fn on_auto(cfg: &mut Config) {
    cfg.app_read_lease = None;
    testing::report_clock_source(&cfg.public_url, Some("tsc"));
    testing::ask_clock_sources_every(&cfg.public_url, Duration::ZERO);
}

fn nodes(c: &Cluster) -> Vec<Arc<Node>> {
    let running = c.nodes.iter().flatten();
    running.map(|r| Arc::clone(&r.node)).collect()
}

/// `n`'s replicas of the group of `org` and of one session group.
fn families(n: &Node, org: &str) -> [Family; 2] {
    [
        n.tenant_replica(org).unwrap(),
        n.session_replica(0).unwrap(),
    ]
}

/// Wait until every node hosts both groups of [`families`] and whether each takes the lease is `on`.
async fn lease_is(c: &Cluster, org: &str, on: bool) {
    until(EVENTUALLY, "the groups' lease", || {
        nodes(c).iter().all(|n| {
            let groups = [n.tenant_replica(org), n.session_replica(0)];
            let set = |g: &Family| g.read_lease() == on && !g.status().voters.is_empty();
            groups.iter().all(|g| g.as_ref().is_some_and(set))
        })
    })
    .await;
}

/// The node that leads the group `of` picks.
async fn leads(c: &Cluster, of: impl Fn(&Node) -> Family) -> Arc<Node> {
    let leader = || nodes(c).into_iter().find(|n| of(n).status().is_leader);
    until(EVENTUALLY, "the group has a leader", || leader().is_some()).await;
    leader().unwrap()
}

/// An operator's `on` is for app groups alone, `off` for every group, and `auto` leases both. The
/// system group never does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_auto_leases_the_organizations_and_session_groups() {
    let c = Cluster::start_dense_with(3, |cfg| {
        on_auto(cfg);
        cfg.app_read_lease = match cfg.node_id {
            1 => Some(false),
            2 => Some(true),
            _ => None,
        };
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let app = serde_json::json!({ "name": "kv", "bundle": bundle });
    let app = alice.apps().create(typed(app)).await.unwrap().app_id;
    let all = nodes(&c);
    // Of each node: the app's group, the organization's, a session group and the system group.
    let taken = || -> Option<Vec<[bool; 4]>> {
        let of = |n: &Arc<Node>| {
            let (org, session) = (n.tenant_replica(&org)?, n.session_replica(0)?);
            let app = n.hosted(&app)?;
            let leases = [app.read_lease(), org.read_lease(), session.read_lease()];
            Some([leases[0], leases[1], leases[2], n.system.read_lease()])
        };
        all.iter().map(of).collect()
    };
    let want = vec![
        [false, false, false, false],
        [true, false, false, false],
        [true, true, true, false],
    ];
    until(EVENTUALLY, "each node goes by its setting", || {
        taken().as_ref() == Some(&want)
    })
    .await;
    // Several passes (every 500 ms at most).
    let at = Instant::now();
    while at.elapsed() < Duration::from_secs(2) {
        assert_eq!(taken().as_ref(), Some(&want));
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// The fewest majority rounds the group of `org` took for one request of `client`, of several: a
/// background task's may fall into one.
async fn org_rounds(c: &Cluster, client: &Client, org: &str) -> u64 {
    let rounds = || -> u64 {
        let groups = nodes(c).into_iter().filter_map(|n| n.tenant_replica(org));
        groups.map(|g| g.confirmations()).sum()
    };
    let mut fewest = u64::MAX;
    for _ in 0..8 {
        let before = rounds();
        let _org = client.orgs().get(org, None, None).await.unwrap();
        fewest = fewest.min(rounds() - before);
    }
    fewest
}

/// With the lease a request on an organization costs its group no majority round. It costs the
/// round it costs with the lease switched off while one voter's clock is another, an answer about a
/// clock names another node or is too old, or a voter gives none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_request_costs_its_organization_a_round_only_without_the_lease() {
    let off = Cluster::start_dense_with(3, |cfg| cfg.app_read_lease = Some(false)).await;
    let (alice, _pk) = signed_up(&off, 0, "alice").await;
    let org = home_org(&alice).await;
    lease_is(&off, &org, false).await;
    let without = org_rounds(&off, &alice, &org).await;
    assert!(without > 0);
    drop(off);

    let mut c = Cluster::start_dense_with(3, on_auto).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    lease_is(&c, &org, true).await;
    assert_eq!(org_rounds(&c, &alice, &org).await, 0);
    let (all, last) = (c.urls.clone(), c.urls[2].clone());
    let ask = |every| {
        for url in &all {
            testing::ask_clock_sources_every(url, every);
        }
    };
    let another_clock = |on| {
        testing::report_clock_source(&last, Some(if on { "kvm-clock" } else { "tsc" }));
    };
    let another_node = |on: bool| {
        for (url, other) in all.iter().zip([2, 3, 1]) {
            testing::answer_clock_as(url, on.then_some(other));
        }
    };
    let too_old = |on| {
        for url in &all {
            testing::clock_answers_last(url, Duration::from_secs(if on { 1 } else { 60 }));
        }
        ask(Duration::from_secs(if on { 60 } else { 0 }));
    };
    let cases: [&dyn Fn(bool); 3] = [&another_clock, &another_node, &too_old];
    for case in cases {
        case(true);
        lease_is(&c, &org, false).await;
        assert_eq!(org_rounds(&c, &alice, &org).await, without);
        case(false);
        lease_is(&c, &org, true).await;
        assert_eq!(org_rounds(&c, &alice, &org).await, 0);
    }
    c.stop(2).await;
    lease_is(&c, &org, false).await;
    assert_eq!(org_rounds(&c, &alice, &org).await, without);
}

/// The fewest majority rounds a strong read of `group` took at its leader, of several.
async fn read_rounds(group: &Family) -> u64 {
    let mut fewest = u64::MAX;
    for _ in 0..8 {
        let before = group.confirmations();
        group.read_strong(|_, _| ()).await.unwrap();
        fewest = fewest.min(group.confirmations() - before);
    }
    fewest
}

/// While a change of a group's voters is half done, the clock of a voter in only one of its two
/// sets counts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_voter_in_one_half_of_a_voter_change_counts() {
    let c = Cluster::start_dense_with(4, on_auto).await;
    testing::hold_placed_voters(&c.name, true);
    let of = |n: &Node| n.session_replica(0).unwrap();
    until(EVENTUALLY, "three nodes vote and one learns", || {
        let all = nodes(&c);
        let groups = all.iter().map(|n| n.session_status(0));
        groups
            .flatten()
            .filter(|s| s.voters.len() == 3 && s.learners.len() == 1)
            .count()
            == 4
    })
    .await;
    let old = leads(&c, of).await;
    let (group, st) = (of(&old), of(&old).status());
    let leaving = *st
        .voters
        .iter()
        .find(|id| **id != old.config.node_id)
        .unwrap();
    let joining = st.learners[0];
    let voters = st.voters.iter().copied().filter(|id| *id != leaving);
    let voters = voters.chain([joining]).collect();
    let settling = |hold| {
        for url in &c.urls {
            testing::hold_settling(url, group.id(), hold);
        }
    };
    settling(true);
    let soon = tokio::time::Instant::now() + Duration::from_secs(1);
    assert!(
        group.change_voters(voters, soon).await.is_err(),
        "half done"
    );
    // The others elect a leader that has only the first half of the change.
    let cut_off = |cut| {
        let (url, id) = (&old.config.public_url, old.config.node_id);
        testing::silence_raft(url, group.id(), cut);
        for other in c.urls.iter().filter(|u| *u != url) {
            testing::hold_raft_from(other, id, cut);
        }
    };
    cut_off(true);
    let new = led_by_another(&c, &old, of).await;
    cut_off(false);
    let led = of(&new);
    let sets = led.voter_sets();
    assert_eq!(sets.len(), 2, "{sets:?}");
    for id in [leaving, joining] {
        assert_eq!(sets.iter().filter(|s| s.contains(&id)).count(), 1);
        let counted = nodes(&c)
            .into_iter()
            .find(|n| n.config.node_id == id)
            .unwrap();
        for (source, leased) in [("tsc", true), ("kvm-clock", false), ("tsc", true)] {
            testing::report_clock_source(&counted.config.public_url, Some(source));
            until(EVENTUALLY, source, || led.read_lease() == leased).await;
            assert_eq!(read_rounds(&led).await, u64::from(!leased), "{source}");
        }
    }
    assert_eq!(led.voter_sets().len(), 2, "half done all along");
    settling(false);
    testing::hold_placed_voters(&c.name, false);
}

/// Has the leader of the group `of` picks hand its lead on within its lease, hearing nothing of the
/// group from then on; answers it and the new leader.
async fn handed_on(c: &Cluster, of: impl Fn(&Node) -> Family) -> (Arc<Node>, Arc<Node>, Instant) {
    let old = leads(c, &of).await;
    let group = of(&old);
    let from = Instant::now();
    group.read_strong(|_, _| ()).await.unwrap();
    let confirmed = group.confirmations();
    group.read_strong(|_, _| ()).await.unwrap();
    assert_eq!(group.confirmations(), confirmed, "it holds a lease");
    testing::silence_raft(&old.config.public_url, group.id(), true);
    let other = nodes(c)
        .into_iter()
        .find(|n| !Arc::ptr_eq(n, &old))
        .unwrap();
    group.hand_lead_to(other.config.node_id).await.unwrap();
    let new = led_by_another(c, &old, of).await;
    (old, new, from)
}

/// The node that leads the group `of` picks, once it is another than `old`.
async fn led_by_another(c: &Cluster, old: &Arc<Node>, of: impl Fn(&Node) -> Family) -> Arc<Node> {
    let leads = |n: &Arc<Node>| !Arc::ptr_eq(n, old) && of(n).status().is_leader;
    found(EVENTUALLY, "another node leads", || {
        nodes(c).into_iter().find(leads)
    })
    .await
}

const ELECTION_MIN_MS: u64 = 4_000;
/// Shorter than a lease of [`ELECTION_MIN_MS`] by more than its margin.
const WITHIN: Duration = Duration::from_secs(3);

async fn long_leases() -> Cluster {
    let c = Cluster::start_dense_with(3, |cfg| {
        on_auto(cfg);
        cfg.raft.election_min_ms = ELECTION_MIN_MS;
        cfg.raft.election_max_ms = ELECTION_MIN_MS + 1_000;
    })
    .await;
    // A sign-up waits no longer than 10 s for its session group's first leader.
    until(EVENTUALLY, "each session group has a leader", || {
        let led = |k| {
            nodes(&c)
                .iter()
                .any(|n| n.session_status(k).is_some_and(|s| s.is_leader))
        };
        (0..4).all(led)
    })
    .await;
    c
}

/// A leader that handed its organization on serves no request of a member removed since, while the
/// lease it held would still run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_removed_through_the_next_leader_is_refused_at_the_last_one() {
    let c = long_leases().await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 0, "bob").await;
    let org = home_org(&alice).await;
    let bob_id = wire(bob.auth().me().await.unwrap())["accountId"].clone();
    let bob_id = bob_id.as_str().unwrap();
    let member = alice
        .orgs()
        .set_member(&org, bob_id, OrgRole::Member, Some(&mut a));
    let _member = member.await.unwrap();
    lease_is(&c, &org, true).await;

    let of = |n: &Node| n.tenant_replica(&org).unwrap();
    let at = |n: &Arc<Node>| nodes(&c).iter().position(|m| Arc::ptr_eq(m, n)).unwrap();
    let last = leads(&c, of).await;
    let session = bob.session().await.unwrap();
    let bob = c.client(at(&last));
    bob.use_session(session).await;
    let _org = bob.orgs().get(&org, None, None).await.unwrap();

    let (old, new, from) = handed_on(&c, of).await;
    assert!(Arc::ptr_eq(&old, &last));
    let owner = c.client(at(&new));
    owner.use_session(alice.session().await.unwrap()).await;
    let removed = owner.orgs().remove_member(&org, bob_id, Some(&mut a));
    let _removed = removed.await.unwrap();
    // Not once it is answered: a node that knows no leader waits for one before it refuses.
    let asked = from.elapsed();
    let answer = bob.orgs().get(&org, None, None).await;
    assert!(answer.is_err(), "a removed member is served: {answer:?}");
    assert!(asked < WITHIN, "the lease would have ended: {asked:?}");
}

/// The last leader of an organization's or a session group answers no strong read of it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_last_leader_of_a_group_answers_no_strong_read() {
    let c = long_leases().await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    lease_is(&c, &org, true).await;
    for i in [0, 1] {
        let of = |n: &Node| families(n, &org)[i].clone();
        let (old, _new, from) = handed_on(&c, of).await;
        let asked = from.elapsed();
        let read = of(&old).read_strong(|_, applied| applied).await;
        assert!(read.is_err(), "group {i}: {read:?}");
        assert!(asked < WITHIN, "the lease would have ended: {asked:?}");
    }
}

/// A leader voted out of an organization's or a session group takes no lease while it leads on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_voted_out_of_its_group_takes_no_lease() {
    let c = long_leases().await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    lease_is(&c, &org, true).await;
    testing::hold_placed_voters(&c.name, true);
    // Kept from here: a node voted out may drop its replica.
    let held = nodes(&c).into_iter();
    let held: BTreeMap<_, _> = held
        .map(|n| (n.config.node_id, families(&n, &org)))
        .collect();
    for i in [0, 1] {
        let of = |n: &Node| held[&n.config.node_id][i].clone();
        let old = leads(&c, of).await;
        let group = of(&old);
        let left = (1..=3).filter(|id| *id != old.config.node_id).collect();
        let soon = calimero_log::testing::soon();
        group.change_voters(left, soon).await.unwrap();
        let from = Instant::now();
        let read = group.read_strong(|_, _| ()).await;
        assert!(read.is_ok(), "group {i}: it leads still: {read:?}");
        testing::silence_raft(&old.config.public_url, group.id(), true);
        let _new = led_by_another(&c, &old, of).await;
        let asked = from.elapsed();
        let read = group.read_strong(|_, applied| applied).await;
        assert!(read.is_err(), "group {i}: {read:?}");
        assert!(asked < WITHIN, "the lease would have ended: {asked:?}");
    }
    testing::hold_placed_voters(&c.name, false);
}
