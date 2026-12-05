//! A job's deliveries to its app: only an entry the node's delivery made runs the app's job
//! delivery method, whoever else names it.

use serde_json::json;

use super::runs::World;
use super::*;
use crate::component::job_deliveries::DeliveryFrom;
use crate::component::xcall::XcallFrom;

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
            job: "j1".into(),
            index: 0,
        }),
        ..calling(&w, "plain", Caller::System)
    };
    let a = w.push(&ComponentCmd::Call(Box::new(call)));
    assert_eq!((a.status, a.error), (Status::AppError, json!("WrongKind")));
    assert!(!w.r.machine.state.component.kv.contains_key(&b"k"[..]));
}
