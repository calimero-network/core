//! A job's deliveries to its app: only an entry the node's delivery made runs the app's job
//! delivery method, whoever else names it.

use serde_json::json;

use super::job_ticks::{end_tick, file_mark, job, submitted, T0};
use super::runs::World;
use super::*;
use crate::component::job_deliveries::{
    settle, Backoff, DeliveryFrom, Settled, APP_REFUSED, FILE_GONE, NO_DELIVERY_METHOD,
    QUOTA_EXCEEDED, TIMEOUT,
};
use crate::component::job_ticks::EXPIRED;
use crate::component::jobs::{job_file_id, JobState};
use crate::component::xcall::{DeadLetter, XcallFrom, XCALL_WINDOW_MS};
use crate::error::ApiError;

const METHOD: &str = "onDelivered";

/// A world whose running release marks `onDelivered` as its job delivery method.
fn delivering() -> World {
    let mut w = World::new();
    let a = w.push(&ComponentCmd::Upgrade {
        bundle: "b2".into(),
        compute_bundle: None,
        job_delivery: Some(METHOD.into()),
        base_index: w.last,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    w
}

/// A call of `method` by `caller` writing key `k`.
fn calling(w: &World, method: &str, caller: Caller) -> CallEntry {
    let ComponentCmd::Call(c) = crate::component::decode_entry(&super::call(
        w.last,
        None,
        vec![Write {
            key: Bytes(b"k".to_vec()),
            value: Some(Bytes(b"v".to_vec())),
        }],
    ))
    .unwrap() else {
        unreachable!()
    };
    CallEntry {
        method: method.into(),
        caller,
        ..*c
    }
}

#[test]
fn the_running_releases_job_delivery_method_is_in_the_head() {
    let mut w = delivering();
    let head = |w: &World| w.r.machine.state.component.head.job_delivery.clone();
    assert_eq!(head(&w), Some(METHOD.to_owned()));
    let a = w.push(&ComponentCmd::Upgrade {
        bundle: "b3".into(),
        compute_bundle: None,
        job_delivery: None,
        base_index: w.last,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(head(&w), None, "a release without one leaves none");
}

#[test]
fn a_call_of_the_job_delivery_method_that_is_no_delivery_is_refused() {
    let account = Caller::Account {
        account: "mallory".into(),
    };
    let app = Caller::App {
        app: "com.other".into(),
    };
    let xcall = XcallFrom {
        source: "com.other".into(),
        seq: 1,
        budget: None,
    };
    let body = CallBody {
        mark: FileMark::fixture(7, 10),
        uploader: "account:mallory".into(),
        sources: Vec::new(),
        known: false,
    };
    let mut w = delivering();
    let cases = [
        ("a client's call", calling(&w, METHOD, account.clone())),
        (
            "a client's call with a body",
            CallEntry {
                body: Some(body),
                ..calling(&w, METHOD, account)
            },
        ),
        (
            "an xcall",
            CallEntry {
                xcall: Some(xcall),
                ..calling(&w, METHOD, app)
            },
        ),
        ("the system's call", calling(&w, METHOD, Caller::System)),
    ];
    for (what, call) in cases {
        let call = CallEntry {
            base_index: w.last,
            ..call
        };
        let a = w.push(&ComponentCmd::Call(Box::new(call)));
        assert_eq!(
            (a.status, a.error),
            (Status::AppError, json!("WrongKind")),
            "{what}"
        );
        assert!(
            !w.r.machine.state.component.kv.contains_key(&b"k"[..]),
            "{what} wrote"
        );
        assert!(
            !(w.r.machine.state.component.blobs.records).contains_key(&FileMark::fixture_id(7)),
            "{what} kept its body"
        );
    }
}

#[test]
fn a_delivery_runs_no_other_method() {
    let mut w = delivering();
    let call = CallEntry {
        delivery: Some(DeliveryFrom {
            job: "j0-1-0".into(),
            index: 0,
        }),
        ..calling(&w, "plain", Caller::System)
    };
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(a.conflict, "{a:?}");
    assert!(!w.r.machine.state.component.kv.contains_key(&b"k"[..]));
}

/// Job `j1`, on a release marking [`METHOD`], whose first tick delivered file 4 as `report.csv`.
fn queued() -> (World, FileMark) {
    let mut w = submitted(None);
    let a = w.push(&ComponentCmd::Upgrade {
        bundle: "b2".into(),
        compute_bundle: None,
        job_delivery: Some(METHOD.into()),
        base_index: w.last,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    let f = file_mark(4);
    let list =
        json!({ "v": 1, "commands": [{ "deliver": { "file": f.id, "name": "report.csv" } }] });
    end_tick(&mut w, T0, &list, vec![f.clone()]);
    (w, f)
}

fn from(index: u32) -> DeliveryFrom {
    DeliveryFrom {
        job: "j0-1-0".into(),
        index,
    }
}

/// The call the node's delivery of `j1`'s file `index` makes, as the leader builds it.
fn delivery(w: &World, index: u32) -> CallEntry {
    let (args, copy) =
        w.r.machine
            .delivery_call(&from(index))
            .expect("no delivery");
    CallEntry {
        args,
        received: copy.into_iter().collect(),
        delivery: Some(from(index)),
        ..calling(w, METHOD, Caller::System)
    }
}

fn letters(w: &World) -> Vec<DeadLetter> {
    let rows = w.r.machine.state.component.tables.dead_letters();
    rows.under(&[]).into_iter().map(|(_, l)| l).collect()
}

#[test]
fn a_delivery_names_its_job_and_gives_the_app_its_own_copy() {
    let (mut w, f) = queued();
    let queued_at = w.r.machine.job_deliveries("j0-1-0")[0].queued_ms;
    assert!(queued_at > 0, "a delivery keeps when it was queued");
    let call = delivery(&w, 0);
    assert_eq!(
        call.args,
        json!({ "job": "j0-1-0", "index": 0, "name": "report.csv", "submitter": "ada", "via": null })
    );
    let copy = &call.received[0];
    assert_eq!(
        (copy.mark.id.as_str(), copy.uploader.as_str(), copy.known),
        (f.id.as_str(), "job:j0-1-0", false)
    );
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(a.status == Status::Ok, "{a:?}");
    let blobs = &w.r.machine.state.component.blobs.records;
    let own = &blobs[&FileMark::fixture_id(4)];
    assert_eq!(
        own.file.uploader.as_deref(),
        Some("job:j0-1-0"),
        "the app's own copy"
    );
    let kept = parse_hex32(&job_file_id("j0-1-0", &f.id)).unwrap();
    assert!(blobs.contains_key(&kept), "the job keeps its own file");
    assert!(
        w.r.machine.job_deliveries("j0-1-0").is_empty(),
        "the row goes"
    );
    assert_eq!(job(&w).delivered, 1);
    assert!(letters(&w).is_empty());
}

#[test]
fn a_delivery_its_app_refused_is_dead_lettered_and_its_row_goes() {
    let (mut w, _) = queued();
    let call = CallEntry {
        received: Vec::new(),
        outcome: Outcome {
            status: Status::AppError,
            ..Outcome::default()
        },
        ..delivery(&w, 0)
    };
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(!a.conflict, "{a:?}");
    assert!(w.r.machine.job_deliveries("j0-1-0").is_empty());
    assert_eq!(job(&w).delivered, 0);
    let letter = DeadLetter {
        seq: 0,
        job: Some("j0-1-0".into()),
        app: w.r.machine.app_id.to_string(),
        method: METHOD.into(),
        reason: APP_REFUSED.into(),
        at_ms: letters(&w)[0].at_ms,
    };
    assert_eq!(letters(&w), [letter]);
    assert!(!(w.r.machine.state.component.blobs.records).contains_key(&FileMark::fixture_id(4)));
}

#[test]
fn a_delivery_call_that_is_not_its_rows_applies_nothing() {
    let (mut w, _) = queued();
    let call = delivery(&w, 0);
    let mut renamed = call.args.clone();
    renamed["name"] = json!("other.csv");
    let mut resent = call.received[0].clone();
    resent.uploader = "app:com.other".into();
    let cases = [
        (
            "other args",
            CallEntry {
                args: renamed,
                ..call.clone()
            },
        ),
        (
            "another uploader",
            CallEntry {
                received: vec![resent],
                ..call.clone()
            },
        ),
        (
            "no copy",
            CallEntry {
                received: Vec::new(),
                ..call.clone()
            },
        ),
        (
            "a body",
            CallEntry {
                body: Some(call.received[0].clone()),
                ..call.clone()
            },
        ),
        (
            "no such delivery",
            CallEntry {
                delivery: Some(from(7)),
                ..call.clone()
            },
        ),
    ];
    for (what, bad) in cases {
        let a = w.push(&ComponentCmd::Call(Box::new(bad)));
        assert!(a.conflict || a.status != Status::Ok, "{what}: {a:?}");
        assert!(
            !w.r.machine.state.component.kv.contains_key(&b"k"[..]),
            "{what} wrote"
        );
        assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1, "{what}");
        assert_eq!(job(&w).delivered, 0, "{what}");
    }
    let _a = w.push(&ComponentCmd::Call(Box::new(delivery(&w, 0))));
    let again = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(
        again.conflict || again.status != Status::Ok,
        "a repeat: {again:?}"
    );
    assert_eq!(job(&w).delivered, 1, "delivered once");
}

#[test]
fn a_delivery_the_node_ended_is_dead_lettered_once_with_its_code() {
    let (mut w, _) = queued();
    let done = |code: &str| ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: code.into(),
        ts_ms: 9,
    };
    let a = w.push(&done("whatever the leader says"));
    assert!(a.status != Status::Ok, "a free-text code: {a:?}");
    assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1);
    let a = w.push(&done(FILE_GONE));
    assert!(a.status == Status::Ok, "{a:?}");
    assert!(w.r.machine.job_deliveries("j0-1-0").is_empty());
    let a = w.push(&done(FILE_GONE));
    assert!(a.status != Status::Ok, "a repeat: {a:?}");
    let reasons: Vec<String> = letters(&w).into_iter().map(|l| l.reason).collect();
    assert_eq!(reasons, [FILE_GONE]);
}

#[test]
fn a_failed_delivery_is_retried_within_its_window_then_ends_with_a_fixed_code() {
    let queued = 1_000;
    let unavailable = ApiError::unavailable("no leader");
    let quota = ApiError::new(429, "QUOTA_EXCEEDED", "full");
    let refused = ApiError::forbidden("WrongKind");
    assert_eq!(
        settle(&Err(unavailable.clone()), queued, queued + 1),
        Settled::Retry
    );
    assert_eq!(
        settle(&Err(unavailable), queued, queued + XCALL_WINDOW_MS),
        Settled::Dead(TIMEOUT)
    );
    assert_eq!(
        settle(&Ok(true), queued, queued + 1),
        Settled::Retry,
        "timed out"
    );
    assert_eq!(
        settle(&Ok(true), queued, queued + XCALL_WINDOW_MS),
        Settled::Dead(TIMEOUT)
    );
    assert_eq!(settle(&Ok(false), queued, queued + 1), Settled::Logged);
    assert_eq!(
        settle(&Err(quota), queued, queued + 1),
        Settled::Dead(QUOTA_EXCEEDED)
    );
    // A refusal before the log is the node's, never the app's method answering.
    assert_eq!(
        settle(&Err(refused.clone()), queued, queued + 1),
        Settled::Retry
    );
    assert_eq!(
        settle(&Err(refused), queued, queued + XCALL_WINDOW_MS),
        Settled::Dead(TIMEOUT)
    );
}

#[test]
fn the_leader_never_ends_a_delivery_as_the_apps_refusal() {
    let (mut w, _) = queued();
    let a = w.push(&ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: APP_REFUSED.into(),
        ts_ms: 9,
    });
    assert!(
        a.status != Status::Ok,
        "only the logged call's answer is the app's: {a:?}"
    );
    assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1);
    assert!(letters(&w).is_empty());
}

#[test]
fn the_leader_proposes_only_the_endings_apply_takes() {
    let from = DeliveryFrom {
        job: "j0-1-0".into(),
        index: 0,
    };
    let codes = [
        APP_REFUSED,
        NO_DELIVERY_METHOD,
        QUOTA_EXCEEDED,
        FILE_GONE,
        TIMEOUT,
        "OTHER",
    ];
    for marked in [true, false] {
        for code in codes {
            let (mut w, _) = queued();
            if !marked {
                upgrade(&mut w, None);
            }
            let would = w.r.machine.may_end_delivery(&from, code);
            let a = w.push(&ComponentCmd::JobDeliveryDone {
                job: "j0-1-0".into(),
                index: 0,
                code: code.into(),
                ts_ms: 9,
            });
            assert_eq!(
                would,
                a.status == Status::Ok,
                "{code}, a method marked: {marked}"
            );
        }
    }
    let (w, _) = queued();
    assert!(!w.r.machine.may_end_delivery(&from, APP_REFUSED));
    assert!(
        !w.r.machine.may_end_delivery(&from, NO_DELIVERY_METHOD),
        "a method is marked"
    );
    assert!(w.r.machine.may_end_delivery(&from, FILE_GONE));
    let gone = DeliveryFrom {
        job: "j0-1-0".into(),
        index: 7,
    };
    assert!(
        !w.r.machine.may_end_delivery(&gone, FILE_GONE),
        "not pending"
    );
}

#[test]
fn the_leader_delivers_the_oldest_pending_file_first() {
    let mut w = submitted(None);
    let (f, g) = (file_mark(4), file_mark(5));
    let list = json!({ "v": 1, "commands": [
        { "deliver": { "file": f.id, "name": "a" } },
        { "deliver": { "file": g.id, "name": "b" } },
    ] });
    end_tick(&mut w, T0, &list, vec![f, g]);
    let next = |w: &World| {
        w.r.machine
            .next_delivery()
            .map(|(from, d)| (from.index, d.name))
    };
    assert_eq!(next(&w), Some((0, "a".into())));
    assert!(w.r.machine.end_delivery(&from(0), None, 1));
    assert_eq!(next(&w), Some((1, "b".into())));
    assert!(w.r.machine.end_delivery(&from(1), None, 1));
    assert_eq!(next(&w), None);
}

/// [`queued`] with a second pending delivery of the same file, as `b.csv`.
fn queued_two() -> World {
    let (w, _) = queued();
    let mut j = job(&w);
    j.delivery_count = 2;
    let row = crate::component::jobs::Delivery {
        name: "b.csv".into(),
        ..w.r.machine.job_deliveries("j0-1-0")[0].clone()
    };
    let _new =
        (w.r.machine.state.component.tables.job_deliveries()).insert(("j0-1-0".into(), 1), row);
    let _old = (w.r.machine.state.component.tables.jobs()).insert("j0-1-0".into(), j);
    w
}

fn upgrade(w: &mut World, job_delivery: Option<&str>) {
    let a = w.push(&ComponentCmd::Upgrade {
        bundle: "b3".into(),
        compute_bundle: None,
        job_delivery: job_delivery.map(str::to_owned),
        base_index: w.last,
    });
    assert!(a.status == Status::Ok, "{a:?}");
}

#[test]
fn a_logged_delivery_the_head_does_not_pair_still_ends_it() {
    // The head lost its method (an Upgrade entry from a leader that predates the field), while
    // the bundle's ABI still marks it: the leader's ABI gate admits the delivery.
    let mut w = queued_two();
    upgrade(&mut w, None);
    let call = CallEntry {
        base_index: w.last,
        idempotency_key: Some("node:job-deliver-j0-1-0-0".into()),
        ..delivery(&w, 0)
    };
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(!a.conflict && !a.timeout, "{a:?}");
    assert_eq!(
        settle(&Ok(a.timeout), 0, 1),
        Settled::Logged,
        "the node stops retrying"
    );
    let reasons: Vec<String> = letters(&w).into_iter().map(|l| l.reason).collect();
    assert_eq!(reasons, [NO_DELIVERY_METHOD], "it ends dead-lettered");
    assert_eq!(
        w.r.machine.next_delivery().map(|(from, _)| from.index),
        Some(1),
        "the next delivery is not blocked"
    );
}

#[test]
fn deliveries_after_an_unpaired_one_still_reach_the_app() {
    let mut w = queued_two();
    upgrade(&mut w, None);
    let call = CallEntry {
        base_index: w.last,
        ..delivery(&w, 0)
    };
    let _a = w.push(&ComponentCmd::Call(Box::new(call)));
    upgrade(&mut w, Some(METHOD));
    let call = CallEntry {
        base_index: w.last,
        ..delivery(&w, 1)
    };
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(job(&w).delivered, 1);
    assert!(w.r.machine.next_delivery().is_none());
}

#[test]
fn a_delivery_to_a_method_the_head_no_longer_marks_is_retried() {
    let (mut w, _) = queued();
    upgrade(&mut w, Some("onFiles"));
    let call = CallEntry {
        base_index: w.last,
        ..delivery(&w, 0)
    };
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(
        a.conflict,
        "the leader retries with the running release: {a:?}"
    );
    assert_eq!(
        w.r.machine.job_deliveries("j0-1-0").len(),
        1,
        "still pending"
    );
    assert!(letters(&w).is_empty());
}

#[test]
fn a_delivery_dead_letter_names_its_job_and_index_and_no_runner_text() {
    let (mut w, _) = queued();
    let a = w.push(&ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: FILE_GONE.into(),
        ts_ms: 9,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    let [letter] = &letters(&w)[..] else {
        panic!("{:?}", letters(&w))
    };
    let shown = serde_json::to_value(letter).unwrap();
    assert_eq!(
        shown,
        json!({ "seq": 0, "job": "j0-1-0", "app": w.r.machine.app_id.to_string(),
                "method": METHOD, "reason": FILE_GONE, "atMs": 9 }),
        "told apart from an xcall's, with nothing the runner wrote"
    );
}

#[test]
fn no_delivery_method_ends_a_delivery_only_while_the_head_has_none() {
    let (mut w, _) = queued();
    let done = ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: NO_DELIVERY_METHOD.into(),
        ts_ms: 9,
    };
    // The leader decided before an upgrade that marks the method landed.
    let a = w.push(&done);
    assert!(a.status != Status::Ok, "{a:?}");
    assert_eq!(
        w.r.machine.job_deliveries("j0-1-0").len(),
        1,
        "left to retry"
    );
    upgrade(&mut w, None);
    let a = w.push(&done);
    assert!(a.status == Status::Ok, "{a:?}");
    assert!(w.r.machine.job_deliveries("j0-1-0").is_empty());
}

#[test]
fn a_backoff_holds_only_for_the_delivery_it_was_made_for() {
    let from = |index| DeliveryFrom {
        job: "j0-1-0".into(),
        index,
    };
    let held = Backoff {
        from: from(0),
        attempts: 3,
        next_at: 900,
    };
    assert_eq!(Backoff::of(Some(&held), &from(0)), Some((3, 900)));
    // Delivery 0 ended elsewhere (apply, another leader): the queue's head is now 1.
    assert_eq!(
        Backoff::of(Some(&held), &from(1)),
        None,
        "a stale backoff holds nothing"
    );
    let other_job = DeliveryFrom {
        job: "j0-2-0".into(),
        index: 0,
    };
    assert_eq!(Backoff::of(Some(&held), &other_job), None);
    assert_eq!(Backoff::of(None, &from(0)), None);
}

/// A job on a release marking [`METHOD`] whose first tick delivers files `4..4 + n` and then
/// does `tail` (a command).
fn ended_with(n: u8, tail: Value) -> World {
    let mut w = submitted(None);
    upgrade(&mut w, Some(METHOD));
    let files: Vec<FileMark> = (4..4 + n).map(file_mark).collect();
    let mut commands: Vec<Value> = (files.iter().enumerate())
        .map(|(i, f)| json!({ "deliver": { "file": f.id, "name": format!("f{i}") } }))
        .collect();
    commands.push(tail);
    end_tick(&mut w, T0, &json!({ "v": 1, "commands": commands }), files);
    w
}

fn finish() -> Value {
    json!({ "finish": {} })
}

/// The final delivery's `end` as its call carries it, when index `index` is one.
fn end_of(w: &World, index: u32) -> Option<Value> {
    let (args, copy) = w.r.machine.delivery_call(&from(index))?;
    assert!(copy.is_none(), "a final delivery carries no file");
    Some(args["end"].clone())
}

fn deliver(w: &mut World, index: u32) -> Applied {
    let call = CallEntry {
        base_index: w.last,
        ..delivery(w, index)
    };
    w.push(&ComponentCmd::Call(Box::new(call)))
}

fn end_json(state: &str, reason: Value, delivered: u32, dropped: u32, codes: &[&str]) -> Value {
    json!({ "state": state, "reason": reason, "delivered": delivered, "dropped": dropped,
            "droppedCodes": codes })
}

#[test]
fn a_job_that_finished_with_no_output_gets_a_final_delivery_of_zero_and_zero() {
    let mut w = ended_with(0, finish());
    assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1);
    let (args, copy) = w.r.machine.delivery_call(&from(0)).unwrap();
    assert!(copy.is_none());
    assert_eq!(
        args,
        json!({ "job": "j0-1-0", "index": 0, "name": "", "submitter": "ada", "via": null,
                "end": end_json("finished", Value::Null, 0, 0, &[]) })
    );
    let a = deliver(&mut w, 0);
    assert!(a.status == Status::Ok, "{a:?}");
    let j = job(&w);
    assert_eq!(
        (j.delivery_count, j.delivered, j.dead_deliveries),
        (0, 0, 0)
    );
    assert!(w
        .r
        .machine
        .state
        .component
        .head
        .releasing
        .contains("j0-1-0"));
}

#[test]
fn the_final_delivery_is_queued_only_after_every_file_delivery_resolved() {
    let mut w = ended_with(3, finish());
    let pending = |w: &World| -> Vec<u32> {
        (w.r.machine.job_deliveries("j0-1-0").iter().enumerate())
            .map(|(i, _)| u32::try_from(i).unwrap())
            .collect()
    };
    assert_eq!(pending(&w), [0, 1, 2], "no final while files are pending");
    assert!(!w
        .r
        .machine
        .state
        .component
        .head
        .releasing
        .contains("j0-1-0"));
    for i in 0..2 {
        assert!(deliver(&mut w, i).status == Status::Ok);
        assert_eq!(
            w.r.machine.job_deliveries("j0-1-0").len(),
            usize::try_from(2 - i).unwrap(),
            "still no final after file {i}"
        );
    }
    assert!(deliver(&mut w, 2).status == Status::Ok);
    assert_eq!(pending(&w), [0], "the final alone");
    assert_eq!(
        end_of(&w, 3),
        Some(end_json("finished", Value::Null, 3, 0, &[]))
    );
    assert_eq!(job(&w).delivered, 3, "the final is not counted");
    assert!(!w
        .r
        .machine
        .state
        .component
        .head
        .releasing
        .contains("j0-1-0"));
    assert!(deliver(&mut w, 3).status == Status::Ok);
    assert_eq!(job(&w).delivered, 3);
    assert!(w
        .r
        .machine
        .state
        .component
        .head
        .releasing
        .contains("j0-1-0"));
}

#[test]
fn a_failed_cancelled_and_expired_job_each_get_a_final_delivery_with_its_end() {
    let failed = ended_with(0, json!({ "fail": { "reason": "no rows" } }));
    assert_eq!(
        end_of(&failed, 0),
        Some(end_json("failed", json!("no rows"), 0, 0, &[]))
    );

    let mut cancelled = submitted(None);
    upgrade(&mut cancelled, Some(METHOD));
    cancelled.r.machine.cancel_running("j0-1-0").unwrap();
    assert_eq!(
        end_of(&cancelled, 0),
        Some(end_json("cancelled", Value::Null, 0, 0, &[]))
    );

    let mut expired = submitted(None);
    upgrade(&mut expired, Some(METHOD));
    let at = job(&expired).expires_ms;
    let a = expired.push(&ComponentCmd::Sweep { ts_ms: at });
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(
        end_of(&expired, 0),
        Some(end_json("failed", json!(EXPIRED), 0, 0, &[]))
    );
    let queued = expired.r.machine.job_deliveries("j0-1-0")[0].queued_ms;
    assert_eq!(queued, at, "queued at the ending entry's time");
}

#[test]
fn a_final_delivery_that_times_out_stays_queued_and_a_dead_one_is_dead_lettered() {
    let mut w = ended_with(0, finish());
    let queued = w.r.machine.job_deliveries("j0-1-0")[0].queued_ms;
    assert_eq!(
        settle(&Ok(true), queued, queued + 1),
        Settled::Retry,
        "the leader retries it with backoff"
    );
    assert_eq!(w.r.machine.next_delivery().map(|(f, _)| f.index), Some(0));
    assert!(
        w.r.machine.may_end_delivery(&from(0), FILE_GONE),
        "a final whose job row is gone can still be ended"
    );
    let a = w.push(&ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: TIMEOUT.into(),
        ts_ms: 9,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    let [letter] = &letters(&w)[..] else {
        panic!("{:?}", letters(&w))
    };
    assert_eq!((letter.seq, letter.job.as_deref()), (0, Some("j0-1-0")));
    assert_eq!(letter.reason, TIMEOUT);
    let j = job(&w);
    assert_eq!((j.delivered, j.dead_deliveries), (0, 0), "not counted");
    assert!(w
        .r
        .machine
        .state
        .component
        .head
        .releasing
        .contains("j0-1-0"));
}

#[test]
fn an_app_error_on_the_final_delivery_dead_letters_it_once() {
    let mut w = ended_with(0, finish());
    let call = CallEntry {
        outcome: Outcome {
            status: Status::AppError,
            ..Outcome::default()
        },
        base_index: w.last,
        ..delivery(&w, 0)
    };
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert!(!a.conflict, "{a:?}");
    let reasons: Vec<String> = letters(&w).into_iter().map(|l| l.reason).collect();
    assert_eq!(reasons, [APP_REFUSED]);
}

#[test]
fn a_job_end_or_delivery_applied_twice_queues_one_final_delivery() {
    let mut w = ended_with(1, finish());
    assert!(deliver(&mut w, 0).status == Status::Ok);
    assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1);
    assert!(
        !w.r.machine.end_delivery(&from(0), None, 9),
        "a file delivery's repeat is not pending"
    );
    assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1);
    assert_eq!(job(&w).delivered, 1);
    // The final is resolved, then every path that could queue one again is tried.
    assert!(deliver(&mut w, 1).status == Status::Ok);
    assert!(!w.r.machine.end_delivery(&from(1), None, 9));
    let mut j = job(&w);
    w.r.machine.queue_final(&mut j, 9);
    assert!(w.r.machine.job_deliveries("j0-1-0").is_empty());
    w.r.machine.end_job(j, JobState::Failed, None);
    assert!(
        w.r.machine.job_deliveries("j0-1-0").is_empty(),
        "an end applied again queues none"
    );
}

#[test]
fn a_dead_lettered_file_is_counted_in_the_final_deliverys_dropped_and_codes() {
    let mut w = ended_with(2, finish());
    let a = w.push(&ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: FILE_GONE.into(),
        ts_ms: 9,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(
        w.r.machine.job_deliveries("j0-1-0").len(),
        1,
        "one file left"
    );
    let a = w.push(&ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 1,
        code: FILE_GONE.into(),
        ts_ms: 9,
    });
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(
        end_of(&w, 2),
        Some(end_json("finished", Value::Null, 0, 2, &[FILE_GONE])),
        "distinct codes"
    );
    assert!(deliver(&mut w, 2).status == Status::Ok, "the final arrives");
}

#[test]
fn a_call_that_is_not_the_rows_final_delivery_is_refused() {
    let mut w = ended_with(0, finish());
    let call = delivery(&w, 0);
    let mut other = call.args.clone();
    other["end"]["delivered"] = json!(9);
    let mut no_end = call.args.clone();
    no_end.as_object_mut().unwrap().remove("end");
    let cases = [
        (
            "another end",
            CallEntry {
                args: other,
                ..call.clone()
            },
        ),
        (
            "no end",
            CallEntry {
                args: no_end,
                ..call.clone()
            },
        ),
        (
            "a file",
            CallEntry {
                received: vec![CallBody {
                    mark: FileMark::fixture(7, 10),
                    uploader: "job:j0-1-0".into(),
                    sources: Vec::new(),
                    known: false,
                }],
                ..call.clone()
            },
        ),
        (
            "a client",
            CallEntry {
                caller: Caller::Account {
                    account: "mallory".into(),
                },
                ..call.clone()
            },
        ),
    ];
    for (what, bad) in cases {
        let a = w.push(&ComponentCmd::Call(Box::new(CallEntry {
            base_index: w.last,
            ..bad
        })));
        assert!(a.conflict || a.status != Status::Ok, "{what}: {a:?}");
        assert!(!w.r.machine.state.component.kv.contains_key(&b"k"[..]));
        assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1, "{what}");
    }
    // An end on a file delivery is no file delivery either.
    let (mut w, _) = queued();
    let call = delivery(&w, 0);
    let mut args = call.args.clone();
    args["end"] = end_json("finished", Value::Null, 0, 0, &[]);
    let a = w.push(&ComponentCmd::Call(Box::new(CallEntry { args, ..call })));
    assert!(a.conflict || a.status != Status::Ok, "{a:?}");
    assert_eq!(w.r.machine.job_deliveries("j0-1-0").len(), 1);
}

#[test]
fn a_job_ending_on_a_release_with_no_delivery_method_queues_no_final_delivery() {
    let mut w = submitted(None);
    end_tick(
        &mut w,
        T0,
        &json!({ "v": 1, "commands": [finish()] }),
        Vec::new(),
    );
    assert_eq!(job(&w).state, JobState::Finished);
    assert!(w.r.machine.job_deliveries("j0-1-0").is_empty());
    assert_eq!(job(&w).final_delivery, None, "nothing owed");
    assert!(w
        .r
        .machine
        .state
        .component
        .head
        .releasing
        .contains("j0-1-0"));
}

#[test]
fn a_final_delivery_is_stamped_at_the_ending_entrys_time_not_the_last_entry_before_it() {
    use crate::component::tests::job_ticks::tick_final;
    let mut w = submitted(None);
    upgrade(&mut w, Some(METHOD));
    let late = 3 * XCALL_WINDOW_MS;
    let list = json!({ "v": 1, "commands": [finish()] });
    let mut entry = tick_final(&mut w, T0, list.to_string().as_bytes(), Vec::new(), None);
    entry.ts_ms = late;
    let a = w.finish(entry);
    assert!(a.status == Status::Ok, "{a:?}");
    let queued = w.r.machine.job_deliveries("j0-1-0")[0].queued_ms;
    assert_eq!(
        queued, late,
        "queued at the run's end, not at the last entry before it"
    );
    assert_eq!(
        settle(&Ok(true), queued, late + 1),
        Settled::Retry,
        "a fresh final is retried, not dead-lettered TIMEOUT on its first failed attempt"
    );
}
