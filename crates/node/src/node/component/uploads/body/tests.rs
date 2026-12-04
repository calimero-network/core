//! Tests of the refusals a call's byte body meets at its caps.

use serde_json::json;

use super::*;

#[test]
fn a_body_refused_at_the_in_flight_cap_says_when_to_try_again() {
    for (bodies, bytes, size) in [(MAX_CALLER_BODIES, 0, 1), (0, MAX_CALLER_BODY_BYTES, 1)] {
        let e = body_room(bodies, bytes, size).unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (429, "TOO_MANY_BODIES"));
        assert_eq!(e.retry_after, Some(1));
        assert_eq!(*e.details, json!({ "retryAfter": 1 }));
    }
    body_room(MAX_CALLER_BODIES - 1, 0, 1).expect("room for one more");
}

#[test]
fn a_refusal_for_bodies_no_call_kept_does_not_say_to_try_again() {
    let e = unused_room(10, 10, 0, 1).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (429, "TOO_MANY_UNUSED_BODIES"));
    assert_eq!(e.retry_after, None);
    assert!(e.details.is_null());
}
