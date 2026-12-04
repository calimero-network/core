use super::*;

/// A page session's key keeps the retention class of the key it was made from.
#[test]
fn a_page_sessions_key_keeps_its_class() {
    assert_eq!(class_of("node:c-1"), 1);
    assert_eq!(class_of("page:node:c-1"), 1);
    assert_eq!(class_of("k"), 0);
    assert_eq!(class_of("page:k"), 0);
    assert_eq!(class_of("page:sync-node:42"), 0);
    assert_eq!(class_of("page:page:node:k"), 0);
}
