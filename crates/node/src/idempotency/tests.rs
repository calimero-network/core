use super::*;

/// A marked page session's key keeps the retention class of the key it was made from; an
/// unmarked one is classed by its own prefix, as before.
#[test]
fn a_marked_page_sessions_key_keeps_its_class() {
    assert_eq!(class_of("node:c-1", false), 1);
    assert_eq!(class_of("node:c-1", true), 1);
    assert_eq!(class_of("page:node:c-1", true), 1);
    assert_eq!(class_of("page:node:c-1", false), 0);
    assert_eq!(class_of("k", true), 0);
    assert_eq!(class_of("page:k", true), 0);
    assert_eq!(class_of("page:sync-node:42", true), 0);
    assert_eq!(class_of("page:page:node:k", true), 0);
}
