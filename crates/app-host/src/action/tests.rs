//! Unit tests of subcall keys.

use super::*;

#[test]
fn subcall_keys_differ_by_method_args_and_occurrence() {
    let a = subcall_key("k", "m", b"{}", 0);
    assert_eq!(a, subcall_key("k", "m", b"{}", 0));
    assert_ne!(a, subcall_key("k", "m", b"{}", 1));
    assert_ne!(a, subcall_key("k", "n", b"{}", 0));
    assert_ne!(a, subcall_key("k", "m", b"{\"a\":1}", 0));
    assert_ne!(a, subcall_key("j", "m", b"{}", 0));
    assert!(a.starts_with("act:"));
}
