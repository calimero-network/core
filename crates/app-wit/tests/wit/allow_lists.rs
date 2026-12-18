//! The stubbed WASI interfaces: accepted at install, refused when called, in neither world.

use calimero_app_wit::{allowed_imports, compute_allowed_imports, stubbed_imports};

use crate::common::{set, Wit};

#[test]
fn sixteen_wasi_interfaces_are_stubbed() {
    let stubbed = stubbed_imports();
    assert_eq!(stubbed.len(), 16);
    assert!(stubbed.iter().all(|s| s.starts_with("wasi:")));
}

/// Code that can reach for the network imports some of `wasi:sockets`, so every interface of
/// the vendored package is a stub: no import of it is refused at install, and none opens a socket.
#[test]
fn every_wasi_sockets_interface_is_stubbed() {
    let sockets = Wit::load().package_interfaces("wasi", "sockets");
    assert_eq!(sockets.len(), 7, "{sockets:?}");
    assert!(sockets.is_subset(&set(stubbed_imports())), "{sockets:?}");
}

#[test]
fn no_stubbed_interface_is_in_either_world() {
    for stub in stubbed_imports() {
        assert!(!allowed_imports().contains(stub), "{stub}");
        assert!(!compute_allowed_imports().contains(stub), "{stub}");
    }
}
