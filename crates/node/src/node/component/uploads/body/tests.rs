//! Tests of the refusals a call's byte body meets at its caps.

use serde_json::json;

use super::*;

#[test]
fn a_body_refused_at_the_in_flight_cap_says_when_to_try_again() {
    for (bodies, bytes, size) in [(2, 0, 1), (0, 2 * PART_BYTES as u64, 1)] {
        let e = body_room(bodies, bytes, size, 2).unwrap_err();
        assert_eq!((e.status, e.code.as_str()), (429, "TOO_MANY_BODIES"));
        assert_eq!(e.retry_after, Some(1));
        assert_eq!(*e.details, json!({ "retryAfter": 1 }));
    }
    body_room(1, 0, 1, 2).expect("room for one more");
}

#[test]
fn the_cap_on_bodies_in_flight_is_the_one_given() {
    assert_eq!(body_room(1, 0, 1, 1).unwrap_err().code, "TOO_MANY_BODIES");
    body_room(2, 2 * PART_BYTES as u64, 1, 3).expect("a raised cap admits a third");
}

#[test]
fn a_refusal_for_bodies_no_call_kept_does_not_say_to_try_again() {
    let e = unused_room(10, 10, 0, 1).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (429, "TOO_MANY_UNUSED_BODIES"));
    assert_eq!(e.retry_after, None);
    assert!(e.details.is_null());
}
