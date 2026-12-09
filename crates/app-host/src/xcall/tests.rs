//! Unit tests of synchronous xcall keys.

use super::*;

#[test]
fn sync_keys_differ_by_every_part() {
    let a = sync_xcall_key("k", "app", "m", b"{}", 0);
    assert_eq!(a, sync_xcall_key("k", "app", "m", b"{}", 0));
    assert_ne!(a, sync_xcall_key("j", "app", "m", b"{}", 0));
    assert_ne!(a, sync_xcall_key("k", "other", "m", b"{}", 0));
    assert_ne!(a, sync_xcall_key("k", "app", "n", b"{}", 0));
    assert_ne!(a, sync_xcall_key("k", "app", "m", b"{\"a\":1}", 0));
    assert_ne!(a, sync_xcall_key("k", "app", "m", b"{}", 1));
    // Length-prefixed: shifting bytes between parts makes another key.
    assert_ne!(
        sync_xcall_key("ka", "pp", "m", b"{}", 0),
        sync_xcall_key("k", "app", "m", b"{}", 0)
    );
    assert!(a.starts_with("xc:"));
}
