//! Tests of which releases count as built on a WIT minor this build does not link.

use super::*;

#[test]
fn only_a_calimero_app_import_of_another_wit_minor_is_unlinked() {
    let world = "calimero:app/app@1.2.0";
    assert!(is_unlinked_wit("calimero:app/storage@0.6.1", world));
    assert!(is_unlinked_wit("calimero:app/storage@0.8.0", world));
    assert!(is_unlinked_wit("calimero:app/storage@0.7.3", world));
    assert!(is_unlinked_wit("calimero:app/storage@1.0.8", world));
    assert!(is_unlinked_wit("calimero:app/storage@1.1.0", world));
    assert!(is_unlinked_wit("calimero:app/storage@1.3.0", world));
    assert!(!is_unlinked_wit("calimero:app/storage@1.2.0", world));
    assert!(!is_unlinked_wit("wasi:sockets/tcp@0.2.12", world));
    assert!(!is_unlinked_wit("calimero:app/storage", world));
}

#[test]
fn a_component_that_is_not_one_is_not_skipped() {
    assert!(!skip_unlinked_release("0.1.0", b"not a component"));
}
