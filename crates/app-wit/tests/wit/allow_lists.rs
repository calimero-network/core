//! The stubbed WASI interfaces: accepted at install, refused when called, in neither world.

use calimero_app_wit::{allowed_imports, compute_allowed_imports, stubbed_imports};

#[test]
fn nine_wasi_interfaces_are_stubbed_and_none_is_sockets() {
    let stubbed = stubbed_imports();
    assert_eq!(stubbed.len(), 9);
    assert!(stubbed.iter().all(|s| s.starts_with("wasi:")));
    assert!(stubbed.iter().all(|s| !s.starts_with("wasi:sockets/")));
}

#[test]
fn no_stubbed_interface_is_in_either_world() {
    for stub in stubbed_imports() {
        assert!(!allowed_imports().contains(stub), "{stub}");
        assert!(!compute_allowed_imports().contains(stub), "{stub}");
    }
}
