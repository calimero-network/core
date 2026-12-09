//! A job's deliveries to its app: only an entry the node's delivery made runs the app's job
//! delivery method, whoever else names it.

use serde_json::json;

use super::job_ticks::{file_mark, job, submitted, tick, T0};
use super::runs::World;
use super::*;
use crate::component::job_deliveries::{
    settle, Backoff, DeliveryFrom, Settled, APP_REFUSED, FILE_GONE, NO_DELIVERY_METHOD,
    QUOTA_EXCEEDED, TIMEOUT,
};
use crate::component::jobs::job_file_id;
use crate::component::xcall::{DeadLetter, XcallFrom, XCALL_WINDOW_MS};
use crate::error::ApiError;

const METHOD: &str = "onDelivered";

/// Applies `cmd`, which must be accepted.
fn pushed(w: &mut World, cmd: &ComponentCmd) -> Applied {
    let a = w.push(cmd);
    assert!(a.status == Status::Ok, "{a:?}");
    a
}

/// An upgrade to `bundle` whose release marks `job_delivery` as its job delivery method.
fn upgrade(w: &mut World, bundle: &str, job_delivery: Option<&str>) {
    let cmd = ComponentCmd::Upgrade {
        bundle: bundle.into(),
        compute_bundle: None,
        job_delivery: job_delivery.map(str::to_owned),
        base_index: w.last,
    };
    pushed(w, &cmd);
}

/// A world whose running release marks `onDelivered` as its job delivery method.
fn delivering() -> World {
    let mut w = World::new();
    upgrade(&mut w, "b2", Some(METHOD));
    w
}

/// A call of `method` by `caller` writing key `k`.
fn calling(w: &World, method: &str, caller: Caller) -> CallEntry {
    let writes = vec![Write {
        key: Bytes(b"k".to_vec()),
        value: Some(Bytes(b"v".to_vec())),
    }];
    let ComponentCmd::Call(c) =
        crate::component::decode_entry(&super::call(w.last, None, writes)).unwrap()
    else {
        unreachable!()
    };
    CallEntry {
        method: method.into(),
        caller,
        ..*c
    }
}

/// Applies `call` at the world's current index, expecting it to change nothing.
fn push_call(w: &mut World, call: CallEntry) -> Applied {
    w.push(&ComponentCmd::Call(Box::new(CallEntry {
        base_index: w.last,
        ..call
    })))
}

fn wrote(w: &World) -> bool {
    w.r.machine.state.component.kv.contains_key(&b"k"[..])
}

#[test]
fn the_running_releases_job_delivery_method_is_in_the_head() {
    let mut w = delivering();
    let head = |w: &World| w.r.machine.state.component.head.job_delivery.clone();
    assert_eq!(head(&w), Some(METHOD.to_owned()));
    upgrade(&mut w, "b3", None);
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
        let a = push_call(&mut w, call);
        assert_eq!(
            (a.status, a.error),
            (Status::AppError, json!("WrongKind")),
            "{what}"
        );
        assert!(!wrote(&w), "{what} wrote");
        let blobs = &w.r.machine.state.component.blobs.records;
        assert!(
            !blobs.contains_key(&FileMark::fixture_id(7)),
            "{what} kept its body"
        );
    }
}

#[test]
fn a_delivery_runs_no_other_method() {
    let mut w = delivering();
    let call = CallEntry {
        delivery: Some(from(0)),
        ..calling(&w, "plain", Caller::System)
    };
    let a = push_call(&mut w, call);
    assert!(a.conflict, "{a:?}");
    assert!(!wrote(&w));
}

/// Job `j1`, on a release marking [`METHOD`], whose first tick delivered file 4 as `report.csv`.
fn queued() -> (World, FileMark) {
    let mut w = submitted(None);
    upgrade(&mut w, "b2", Some(METHOD));
    let f = file_mark(4);
    let deliver = json!({ "deliver": { "file": f.id, "name": "report.csv" } });
    tick(&mut w, T0, vec![deliver], vec![f.clone()]);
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
        received: vec![copy],
        delivery: Some(from(index)),
        ..calling(w, METHOD, Caller::System)
    }
}

/// The leader's ending of job `j1`'s delivery 0 with `code`.
fn done(code: &str) -> ComponentCmd {
    ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: code.into(),
        ts_ms: 9,
    }
}

/// Applies the node's call of delivery `index` at the world's current index.
fn deliver(w: &mut World, index: u32) -> Applied {
    let call = delivery(w, index);
    push_call(w, call)
}

fn pending(w: &World) -> usize {
    w.r.machine.job_deliveries("j0-1-0").len()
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
    pushed(&mut w, &ComponentCmd::Call(Box::new(call)));
    let blobs = &w.r.machine.state.component.blobs.records;
    let own = &blobs[&FileMark::fixture_id(4)];
    assert_eq!(
        own.file.uploader.as_deref(),
        Some("job:j0-1-0"),
        "the app's own copy"
    );
    let kept = parse_hex32(&job_file_id("j0-1-0", &f.id)).unwrap();
    assert!(blobs.contains_key(&kept), "the job keeps its own file");
    assert_eq!(pending(&w), 0, "the row goes");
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
    assert_eq!(pending(&w), 0);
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
    let with = |edit: &dyn Fn(&mut CallEntry)| {
        let mut c = call.clone();
        edit(&mut c);
        c
    };
    let cases = [
        ("other args", with(&|c| c.args = renamed.clone())),
        (
            "another uploader",
            with(&|c| c.received = vec![resent.clone()]),
        ),
        ("no copy", with(&|c| c.received = Vec::new())),
        ("a body", with(&|c| c.body = Some(call.received[0].clone()))),
        ("no such delivery", with(&|c| c.delivery = Some(from(7)))),
    ];
    for (what, bad) in cases {
        let a = w.push(&ComponentCmd::Call(Box::new(bad)));
        assert!(a.conflict || a.status != Status::Ok, "{what}: {a:?}");
        assert!(!wrote(&w), "{what} wrote");
        assert_eq!(pending(&w), 1, "{what}");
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
fn a_delivery_the_node_ended_is_dead_lettered_once_with_its_code_and_the_leader_never_ends_one_as_the_apps_refusal(
) {
    let (mut w, _) = queued();
    for code in ["whatever the leader says", APP_REFUSED] {
        let a = w.push(&done(code));
        assert!(
            a.status != Status::Ok,
            "{code}: only the logged call's answer is the app's: {a:?}"
        );
        assert_eq!(pending(&w), 1, "{code}");
        assert!(letters(&w).is_empty(), "{code}");
    }
    pushed(&mut w, &done(FILE_GONE));
    assert_eq!(pending(&w), 0);
    let a = w.push(&done(FILE_GONE));
    assert!(a.status != Status::Ok, "a repeat: {a:?}");
    let reasons: Vec<String> = letters(&w).into_iter().map(|l| l.reason).collect();
    assert_eq!(reasons, [FILE_GONE]);
}

#[test]
fn a_failed_delivery_is_retried_within_its_window_then_ends_with_a_fixed_code() {
    let queued = 1_000;
    let (soon, late) = (queued + 1, queued + XCALL_WINDOW_MS);
    // A refusal before the log is the node's, never the app's method answering.
    let unavailable: Result<bool, ApiError> = Err(ApiError::unavailable("no leader"));
    let refused: Result<bool, ApiError> = Err(ApiError::forbidden("WrongKind"));
    let quota: Result<bool, ApiError> = Err(ApiError::new(429, "QUOTA_EXCEEDED", "full"));
    let cases = [
        ("no leader", &unavailable, soon, Settled::Retry),
        (
            "no leader past the window",
            &unavailable,
            late,
            Settled::Dead(TIMEOUT),
        ),
        ("timed out", &Ok(true), soon, Settled::Retry),
        (
            "timed out past the window",
            &Ok(true),
            late,
            Settled::Dead(TIMEOUT),
        ),
        ("logged", &Ok(false), soon, Settled::Logged),
        ("over quota", &quota, soon, Settled::Dead(QUOTA_EXCEEDED)),
        ("refused before the log", &refused, soon, Settled::Retry),
        (
            "refused past the window",
            &refused,
            late,
            Settled::Dead(TIMEOUT),
        ),
    ];
    for (case, result, now, want) in cases {
        assert_eq!(settle(result, queued, now), want, "{case}");
    }
}

#[test]
fn the_leader_proposes_only_the_endings_apply_takes() {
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
                upgrade(&mut w, "b3", None);
            }
            let would = w.r.machine.may_end_delivery(&from(0), code);
            let a = w.push(&done(code));
            assert_eq!(
                would,
                a.status == Status::Ok,
                "{code}, a method marked: {marked}"
            );
        }
    }
    let (w, _) = queued();
    let may = |index, code| w.r.machine.may_end_delivery(&from(index), code);
    assert!(!may(0, APP_REFUSED));
    assert!(!may(0, NO_DELIVERY_METHOD), "a method is marked");
    assert!(may(0, FILE_GONE));
    assert!(!may(7, FILE_GONE), "not pending");
}

#[test]
fn the_leader_delivers_the_oldest_pending_file_first() {
    let mut w = submitted(None);
    let (f, g) = (file_mark(4), file_mark(5));
    let list = vec![
        json!({ "deliver": { "file": f.id, "name": "a" } }),
        json!({ "deliver": { "file": g.id, "name": "b" } }),
    ];
    tick(&mut w, T0, list, vec![f, g]);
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

#[test]
fn a_logged_delivery_the_head_does_not_pair_still_ends_it_and_later_ones_reach_the_app() {
    // The head lost its method (an Upgrade entry from a leader that predates the field), while
    // the bundle's ABI still marks it: the leader's ABI gate admits the delivery.
    let mut w = queued_two();
    upgrade(&mut w, "b3", None);
    let call = CallEntry {
        idempotency_key: Some("node:job-deliver-j0-1-0-0".into()),
        ..delivery(&w, 0)
    };
    let a = push_call(&mut w, call);
    assert!(!a.conflict && !a.timeout, "{a:?}");
    assert_eq!(
        settle(&Ok(a.timeout), 0, 1),
        Settled::Logged,
        "the node stops retrying"
    );
    let reasons: Vec<String> = letters(&w).into_iter().map(|l| l.reason).collect();
    assert_eq!(reasons, [NO_DELIVERY_METHOD], "it ends dead-lettered");
    let next = |w: &World| w.r.machine.next_delivery().map(|(from, _)| from.index);
    assert_eq!(next(&w), Some(1), "the next delivery is not blocked");

    upgrade(&mut w, "b4", Some(METHOD));
    let a = deliver(&mut w, 1);
    assert!(a.status == Status::Ok, "{a:?}");
    assert_eq!(job(&w).delivered, 1);
    assert!(next(&w).is_none());
}

#[test]
fn a_delivery_to_a_method_the_head_no_longer_marks_is_retried() {
    let (mut w, _) = queued();
    upgrade(&mut w, "b3", Some("onFiles"));
    let a = deliver(&mut w, 0);
    assert!(
        a.conflict,
        "the leader retries with the running release: {a:?}"
    );
    assert_eq!(pending(&w), 1, "still pending");
    assert!(letters(&w).is_empty());
}

#[test]
fn a_delivery_dead_letter_names_its_job_and_index_and_no_runner_text() {
    let (mut w, _) = queued();
    pushed(&mut w, &done(FILE_GONE));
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
    // The leader decided before an upgrade that marks the method landed.
    let a = w.push(&done(NO_DELIVERY_METHOD));
    assert!(a.status != Status::Ok, "{a:?}");
    assert_eq!(pending(&w), 1, "left to retry");
    upgrade(&mut w, "b3", None);
    pushed(&mut w, &done(NO_DELIVERY_METHOD));
    assert_eq!(pending(&w), 0);
}

#[test]
fn a_backoff_holds_only_for_the_delivery_it_was_made_for() {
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
