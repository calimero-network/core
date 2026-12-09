//! Web origins a package's manager registers for its frontend: the records and rules are the
//! control plane's ([`calimero_control_plane::origins`], re-exported here whole); a new
//! registration's random id is drawn here, where the API takes the request.
//!
//! Design: [Custom domains](https://calimero-network.github.io/core/protocol/applications/#custom-domains).

pub use calimero_control_plane::origins::*;

/// A new registration's id ([`PackageOrigin::registration`]).
#[must_use]
pub fn new_registration() -> String {
    calimero_identity::b64url(&calimero_identity::random::<16>())
}
