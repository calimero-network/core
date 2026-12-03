use super::*;

#[test]
fn identifiers() {
    assert_eq!(sanitize("0"), "_0");
    assert_eq!(sanitize("a-b"), "a_b");
    assert_eq!(sanitize("roomId"), "roomId");
    assert_eq!(lower_first("NotFound"), "notFound");
    let mut scope = Scope::new(&["events"]);
    assert_eq!(scope.take("events".into()), "events_");
    assert_eq!(scope.take("get".into()), "get");
    assert_eq!(scope.take("get".into()), "get_");
}
