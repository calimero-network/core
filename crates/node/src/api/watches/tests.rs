use super::*;
use crate::node::app_refusal;

/// A view the app no longer lets the holder watch ends its watches: an upgrade that drops
/// `subscribable`, removes the view or makes it something else; a passing failure does not.
#[test]
fn a_view_no_longer_watchable_is_refused_not_retried() {
    let not_subscribable = ApiError::bad_request("NOT_SUBSCRIBABLE", "get is not subscribable");
    assert!(refuses(&not_subscribable));
    for code in ["UnknownMethod", "WrongKind", "NotAView", "Forbidden"] {
        assert!(refuses(&app_refusal(code)), "{code}");
    }
    assert!(refuses(&ApiError::new(403, "FORBIDDEN", "no")));
    assert!(!refuses(&ApiError::unavailable(
        "the app is not initialized yet"
    )));
    assert!(!refuses(&ApiError::bad_request("BAD_ARGS", "args")));
}

/// Only the egress log's refusals reach the watcher; a failure of the node's own is retried.
#[test]
fn only_the_logs_refusals_are_told_to_the_watcher() {
    assert!(told(&ApiError::not_found("no such stream")));
    assert!(told(&ApiError::new(429, "RATE_LIMITED", "slow down")));
    for e in [
        ApiError::unavailable("not logged"),
        ApiError::internal("boom"),
        ApiError::new(403, "FORBIDDEN", "no"),
        ApiError::bad_request("BAD_ARGS", "args"),
    ] {
        assert!(!told(&e), "{}", e.status);
    }
}
