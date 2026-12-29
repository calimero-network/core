use std::cell::RefCell;
use std::time::Duration;

use calimero_log::{Digests, DIGEST_VERSION};
use serde_json::{from_value, json};

use super::*;

/// What `node` says: its digests by index, `s` the state every one of them should have, the
/// latest as the applied one.
fn says(node: NodeId, digests: &[(u64, &str)]) -> Heard {
    let at = |(index, state): &(u64, &str)| DigestAt {
        index: *index,
        digest: StateDigest::of_row(b"k", state.as_bytes()),
    };
    let (applied, recorded) = digests.split_last().unwrap();
    Heard {
        node,
        digests: Digests {
            version: DIGEST_VERSION,
            applied: at(applied),
            recorded: recorded.iter().map(at).collect(),
            installed: Some(0),
        },
        committed: None,
        last: None,
        voters: Vec::new(),
        proven: None,
    }
}

fn from_snapshot(mut heard: Heard, installed: Option<u64>) -> Heard {
    heard.digests.installed = installed;
    heard
}

fn other_version(mut heard: Heard) -> Heard {
    heard.digests.version += 1;
    heard
}

fn sets(voters: &[&[NodeId]]) -> Vec<BTreeSet<NodeId>> {
    (voters.iter().map(|v| v.iter().copied().collect())).collect()
}

/// What a case of [`a_state_is_proven_by_a_majority_of_the_voters_that_had_it`] expects.
#[derive(Debug, PartialEq)]
enum Is<'a> {
    Proven(u64, &'a [NodeId]),
    NotYet,
    Differ(u64, &'a [NodeId]),
}
use Is::{Differ, NotYet, Proven};

#[test]
fn a_state_is_proven_by_a_majority_of_the_voters_that_had_it() {
    const THREE: &[&[NodeId]] = &[&[1, 2, 3]];
    let same = |node| says(node, &[(16, "s"), (32, "s")]);
    let wrong = |node| says(node, &[(16, "s"), (32, "other")]);
    let snapshot = |node, at| from_snapshot(same(node), at);
    // Node 1 asks: (what holds, its own, the others', the voters, the last proven index, outcome).
    let cases = [
        (
            "a majority with the asker",
            same(1),
            vec![same(2)],
            THREE,
            None,
            Proven(32, &[1, 2]),
        ),
        (
            "the asker alone is none",
            same(1),
            vec![],
            THREE,
            None,
            NotYet,
        ),
        (
            "nor is half",
            same(1),
            vec![same(2)],
            &[&[1, 2, 3, 4]],
            None,
            NotYet,
        ),
        (
            "a learner does not count",
            same(1),
            vec![same(4)],
            THREE,
            None,
            NotYet,
        ),
        (
            "nor does its difference",
            same(1),
            vec![same(2), wrong(4)],
            THREE,
            None,
            Proven(32, &[1, 2]),
        ),
        (
            "a learner proves nothing for itself",
            same(1),
            vec![same(2), same(3), same(4)],
            &[&[2, 3, 4]],
            None,
            NotYet,
        ),
        (
            "a change of members takes a majority of both sets",
            same(1),
            vec![same(2), same(4)],
            &[&[1, 2, 3], &[1, 4, 5]],
            None,
            Proven(32, &[1, 2, 4]),
        ),
        (
            "one of them is not enough",
            same(1),
            vec![same(2)],
            &[&[1, 2, 3], &[1, 4, 5]],
            None,
            NotYet,
        ),
        (
            "at the highest index a majority shares",
            says(1, &[(16, "s"), (32, "s"), (40, "s")]),
            vec![
                says(2, &[(16, "s"), (32, "s"), (35, "s")]),
                says(3, &[(16, "s")]),
            ],
            THREE,
            None,
            Proven(32, &[1, 2]),
        ),
        (
            "which the asker shares",
            says(1, &[(16, "s"), (20, "s")]),
            vec![same(2), same(3)],
            THREE,
            None,
            Proven(16, &[1, 2, 3]),
        ),
        (
            "a snapshot from after the last proven index repeats another's state",
            same(1),
            vec![snapshot(2, Some(9))],
            THREE,
            Some(8),
            NotYet,
        ),
        (
            "one from before it had that state proven",
            same(1),
            vec![snapshot(2, Some(8))],
            THREE,
            Some(8),
            Proven(32, &[1, 2]),
        ),
        (
            "with nothing proven yet, any snapshot is from after",
            same(1),
            vec![snapshot(2, Some(1))],
            THREE,
            None,
            NotYet,
        ),
        (
            "nor does one of unknown history count",
            same(1),
            vec![snapshot(2, None)],
            THREE,
            Some(100),
            NotYet,
        ),
        (
            "nor the asker with such a state",
            snapshot(1, Some(9)),
            vec![same(2), same(3), says(4, &[(16, "s")])],
            &[&[1, 2, 3, 4, 5]],
            Some(8),
            NotYet,
        ),
        (
            "all voters alike prove it whatever their history",
            snapshot(1, None),
            vec![snapshot(2, Some(9)), snapshot(3, None)],
            THREE,
            Some(8),
            Proven(32, &[1, 2, 3]),
        ),
        (
            "another digest version is no answer",
            same(1),
            vec![other_version(same(2))],
            THREE,
            None,
            NotYet,
        ),
        (
            "and no difference",
            same(1),
            vec![same(2), other_version(wrong(3))],
            THREE,
            None,
            Proven(32, &[1, 2]),
        ),
        (
            "one voter alone",
            snapshot(1, None),
            vec![],
            &[&[1]],
            None,
            Proven(32, &[1]),
        ),
        (
            "two of three alike are still a difference",
            same(1),
            vec![same(2), wrong(3)],
            THREE,
            None,
            Differ(32, &[1, 2, 3]),
        ),
        (
            "also where the asker knows no digest",
            says(1, &[(16, "s")]),
            vec![same(2), wrong(3)],
            THREE,
            None,
            Differ(32, &[2, 3]),
        ),
        (
            "and below an index they agree at",
            says(1, &[(16, "s"), (32, "other"), (48, "s")]),
            vec![says(2, &[(16, "other"), (32, "s"), (48, "s")])],
            THREE,
            None,
            Differ(32, &[1, 2]),
        ),
    ];
    for (why, own, others, voters, after, is) in cases {
        let voters = sets(voters);
        let own = Heard {
            proven: after,
            ..own
        };
        let digests: BTreeMap<_, _> = (others.iter().chain([&own]))
            .map(|h| (h.node, h.digests.at()))
            .collect();
        let others = others.into_iter().map(|h| (h.node, h)).collect();
        let nodes = |n: &[NodeId]| -> BTreeSet<NodeId> { n.iter().copied().collect() };
        let expected = match is {
            NotYet => Outcome::NotYet,
            Proven(index, agreed) => Outcome::Proven(Proof {
                at: DigestAt {
                    index,
                    digest: StateDigest::of_row(b"k", b"s"),
                },
                digest_version: DIGEST_VERSION,
                agreed: nodes(agreed),
                voters: voters.clone(),
                decided_at: None,
            }),
            Differ(index, of) => Outcome::Differ {
                index,
                digests: (of.iter().map(|n| (*n, digests[n][&index]))).collect(),
            },
        };
        assert_eq!(prove(&own, &others, &voters), expected, "{why}");
    }
}

/// The entry `index` of `term`.
fn entry(term: u64, index: u64) -> LogId {
    let id = json!({ "leader_id": { "term": term, "node_id": 1 }, "index": index });
    from_value(id).unwrap()
}

#[test]
fn a_log_ends_where_its_leader_or_a_majority_of_the_voters_say() {
    let ends = |node, applied, last| Heard {
        last: Some(last),
        voters: sets(&[&[1, 2, 3]]),
        ..says(node, &[(applied, "s")])
    };
    let quiet = |node| ends(node, 9, entry(2, 9));
    let leads = |node, committed| Heard {
        committed: Some(committed),
        ..ends(node, 12, entry(2, 14))
    };
    let of = |own: Heard, voters: &[&[NodeId]]| Heard {
        voters: sets(voters),
        ..own
    };
    let end = Some(entry(2, 9));
    let cases = [
        (
            "a leader whose entry a majority has",
            ends(1, 9, entry(2, 12)),
            vec![leads(2, entry(2, 12)), quiet(3)],
            Some(entry(2, 12)),
        ),
        (
            "one that names an entry no other has",
            quiet(1),
            vec![leads(2, entry(2, 12)), quiet(3)],
            end,
        ),
        (
            "one that is the only voter by its own word",
            ends(1, 8, entry(2, 9)),
            vec![of(leads(2, entry(2, 12)), &[&[2]])],
            None,
        ),
        (
            "the later of two leaders",
            ends(1, 9, entry(3, 11)),
            vec![
                leads(2, entry(2, 12)),
                Heard {
                    committed: Some(entry(3, 11)),
                    ..ends(3, 11, entry(3, 11))
                },
            ],
            Some(entry(3, 11)),
        ),
        (
            "this node, which leads, whatever another says",
            leads(1, entry(2, 12)),
            vec![leads(2, entry(3, 11)), ends(3, 9, entry(3, 11))],
            Some(entry(2, 12)),
        ),
        (
            "a majority whose logs end there",
            quiet(1),
            vec![quiet(2)],
            end,
        ),
        ("one voter is no majority", quiet(1), vec![], None),
        (
            "nor are two that end elsewhere",
            quiet(1),
            vec![ends(2, 9, entry(2, 10))],
            None,
        ),
        (
            "nor at that index in another term",
            quiet(1),
            vec![ends(2, 8, entry(1, 9))],
            None,
        ),
        (
            "an entry nobody applied may not be committed",
            ends(1, 8, entry(2, 9)),
            vec![ends(2, 8, entry(2, 9))],
            None,
        ),
        (
            "one that applied it is enough, the asker or not",
            ends(1, 8, entry(2, 9)),
            vec![quiet(2)],
            end,
        ),
        (
            "a change of members takes both sets",
            of(quiet(1), &[&[1, 2, 3], &[1, 4, 5]]),
            vec![quiet(2)],
            None,
        ),
        ("no voters known", of(quiet(1), &[]), vec![quiet(2)], None),
        (
            "one that applied an entry and is the only voter by its own word",
            ends(1, 8, entry(2, 9)),
            vec![of(ends(2, 12, entry(2, 12)), &[&[2]])],
            None,
        ),
        (
            "voters the asker, which is behind, does not know",
            ends(1, 5, entry(2, 5)),
            [2, 3].map(|n| of(quiet(n), &[&[1, 4, 5]])).into(),
            None,
        ),
        (
            "an earlier release does not say where its log ends",
            quiet(1),
            vec![says(2, &[(9, "s")])],
            None,
        ),
    ];
    for (why, own, others, is) in cases {
        let others = others.into_iter().map(|h| (h.node, h)).collect();
        assert_eq!(end_of(&own, &others), is, "{why}");
    }
}

#[test]
fn every_other_voter_is_asked_for_the_groups_this_node_hosts() {
    let hosted = |voters| Heard {
        voters: sets(voters),
        ..says(1, &[(16, "s")])
    };
    let own = [(7, hosted(&[&[1, 2], &[1, 2, 3]])), (8, hosted(&[&[1, 3]]))].into();
    let mut asks = asks_of(1, &own, &[(7, 32), (8, 0), (9, 0)]);
    asks.values_mut().for_each(|groups| groups.sort_unstable());
    let expected = [(2, vec![(7, 32)]), (3, vec![(7, 32), (8, 0)])];
    assert_eq!(asks, expected.into());
}

/// A voter that answers only the first ask in time has answered every group after some passes.
#[tokio::test(start_paused = true)]
async fn a_slow_voter_leaves_out_other_groups_each_time() {
    let hosted = Heard {
        voters: sets(&[&[1, 2]]),
        ..says(1, &[(16, "s")])
    };
    let wanted: Vec<_> = (0..8).map(|g| (g, 0)).collect();
    let own = wanted.iter().map(|(g, _)| (*g, hosted.clone())).collect();
    let mut said = BTreeSet::new();
    for _pass in 0..200 {
        let asks = asks_of(1, &own, &wanted).remove(&2).unwrap();
        let first = asks[0].0;
        let slow = |ask: DigestsAsk| async move {
            tokio::time::sleep(DIGEST_WAIT * 2 / 3).await;
            Some(answer_of(&ask, 1))
        };
        let heard = ask_all(asks, Instant::now() + DIGEST_WAIT, slow).await;
        assert!(heard.into_keys().eq([first]));
        let _new = said.insert(first);
    }
    assert!(said.into_iter().eq(0..8));
}

#[test]
fn no_voter_is_asked_for_the_end_of_a_log_this_node_leads() {
    let led = Heard {
        committed: Some(entry(1, 16)),
        ..says(1, &[(16, "s")])
    };
    let own = [(7, led), (8, says(1, &[(16, "s")]))].into();
    let expected = [(8, u64::MAX), (9, u64::MAX)];
    assert_eq!(not_led(&own, &[7, 8, 9]), expected);
}

/// Ask a peer for `groups`, whose answers are `answer`'s: what it said, and each ask it got.
async fn asked<F: Future<Output = Option<DigestsAnswer>>>(
    groups: u64,
    answer: impl Fn(DigestsAsk) -> F,
) -> (Vec<GroupId>, Vec<Vec<GroupId>>) {
    let asks = RefCell::new(Vec::new());
    let wanted = (0..groups).map(|g| (g, g + 100)).collect();
    let until = Instant::now() + DIGEST_WAIT;
    let heard = ask_all(wanted, until, |ask| {
        assert!(ask.after.iter().all(|(g, after)| *after == g + 100));
        assert!(ask.after.keys().eq(&ask.groups));
        asks.borrow_mut().push(ask.groups.clone());
        answer(ask)
    });
    (heard.await.into_keys().collect(), asks.into_inner())
}

fn answer_of(ask: &DigestsAsk, fit: usize) -> DigestsAnswer {
    let (now, rest) = ask.groups.split_at(fit.min(ask.groups.len()));
    DigestsAnswer {
        groups: now.iter().map(|g| (*g, says(2, &[(16, "s")]))).collect(),
        rest: rest.to_vec(),
    }
}

#[tokio::test(start_paused = true)]
async fn a_voter_is_asked_until_it_said_all_or_stops_answering() {
    let (heard, asks) = asked(5, |ask| async move { Some(answer_of(&ask, 2)) }).await;
    assert_eq!(heard, [0, 1, 2, 3, 4]);
    assert_eq!(asks, [vec![0, 1, 2, 3, 4], vec![2, 3, 4], vec![4]]);

    let per_ask = DIGEST_GROUPS_PER_ASK;
    let all = |ask: DigestsAsk| async move { Some(answer_of(&ask, DIGEST_GROUPS_PER_ASK)) };
    let (heard, asks) = asked(per_ask as u64 + 1, all).await;
    assert_eq!(heard.len(), per_ask + 1);
    assert_eq!(asks.iter().map(Vec::len).collect::<Vec<_>>(), [per_ask, 1]);

    let (heard, asks) = asked(per_ask as u64 + 1, |_| async { None }).await;
    assert_eq!((heard.len(), asks.len()), (0, 1), "one that refused");

    let nothing = |ask: DigestsAsk| async move { Some(answer_of(&ask, 0)) };
    let (heard, asks) = asked(5, nothing).await;
    assert_eq!((heard.len(), asks.len()), (0, 1), "one that left out all");

    let unasked = |ask: DigestsAsk| async move {
        let mut answer = answer_of(&ask, 5);
        let _new = answer.groups.insert(77, says(2, &[(16, "s")]));
        Some(answer)
    };
    assert_eq!(
        asked(5, unasked).await.0,
        [0, 1, 2, 3, 4],
        "only what was asked"
    );
}

#[tokio::test(start_paused = true)]
async fn a_voter_is_waited_for_once_however_many_asks_it_takes() {
    let began = Instant::now();
    let slow = |ask: DigestsAsk| async move {
        tokio::time::sleep(DIGEST_WAIT * 2 / 5).await;
        Some(answer_of(&ask, 1))
    };
    let (heard, asks) = asked(5, slow).await;
    assert_eq!(heard, [0, 1], "what it said in time counts");
    assert_eq!(asks.len(), 3);
    assert!(began.elapsed() < DIGEST_WAIT + Duration::from_millis(10));
}

#[test]
fn a_copy_is_proven_at_its_index_or_on_both_sides_of_it() {
    let voters = sets(&[&[1, 2, 3]]);
    let all = |node| says(node, &[(16, "s"), (32, "s"), (48, "s"), (50, "s")]);
    let ask =
        |own: Heard, other: Heard, at| match prove_copy(&own, &[(2, other)].into(), &voters, at) {
            Outcome::Proven(p) => Ok(p.at.index),
            other => Err(other),
        };
    assert_eq!(
        ask(all(1), all(2), 50),
        Ok(50),
        "though a later one could be named"
    );
    assert_eq!(ask(all(1), all(2), 32), Ok(32));
    assert_eq!(
        ask(all(1), all(2), 40),
        Ok(50),
        "between two, by the latest"
    );
    // One that took its state over later may repeat this one's, wherever this one was proven since.
    for (installed, proven) in [(32, Ok(32)), (33, Err(Outcome::NotYet))] {
        let trusted = Heard {
            proven: Some(50),
            ..all(1)
        };
        let other = from_snapshot(all(2), Some(installed));
        assert_eq!(ask(trusted, other, 32), proven, "from {installed}");
    }
    // Only one side of it.
    let before = says(2, &[(16, "s"), (32, "s")]);
    assert_eq!(ask(all(1), before, 40), Err(Outcome::NotYet));
    let after = says(2, &[(48, "s"), (50, "s")]);
    assert_eq!(ask(all(1), after.clone(), 40), Err(Outcome::NotYet));
    // The next one is too far after it.
    let far = |node| says(node, &[(16, "s"), (64, "s")]);
    assert_eq!(ask(far(1), far(2), 20), Err(Outcome::NotYet));
    // Every replica began with nothing.
    assert_eq!(ask(all(1), all(2), 5), Ok(16));
    // A difference counts wherever it is.
    let wrong = says(2, &[(32, "s"), (48, "other")]);
    let differs = ask(all(1), wrong, 32);
    assert!(matches!(differs, Err(Outcome::Differ { index: 48, .. })));
}

/// A voter's answer may be large, and there are many groups.
#[tokio::test(start_paused = true)]
async fn a_group_said_to_have_more_digests_than_a_node_keeps_is_left_out() {
    let until = Instant::now() + DIGEST_WAIT;
    let most = DIGEST_KEPT_MOST as u64;
    let heard = ask_all(vec![(1, 0), (2, 0)], until, |ask| async move {
        let of = |group: &GroupId| {
            let mut one = says(2, &[(16, "s")]);
            let d = one.digests.applied;
            let recorded = 0..most + group - 1;
            one.digests.recorded = recorded.map(|index| DigestAt { index, ..d }).collect();
            (*group, one)
        };
        Some(DigestsAnswer {
            groups: ask.groups.iter().map(of).collect(),
            ..DigestsAnswer::default()
        })
    })
    .await;
    assert_eq!(heard.into_keys().collect::<Vec<_>>(), [1]);
}
