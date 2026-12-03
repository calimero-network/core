//! Tests of how a log row names its caller.

use super::*;

#[test]
fn a_row_names_anonymous_callers_as_a_visitor_key_or_public() {
    let visitor = Caller::Visitor {
        link: "l".to_owned(),
        key: "ab".to_owned(),
    };
    assert_eq!(named(&visitor), "visitor:ab");
    assert_eq!(named(&Caller::Public), "public");
}
