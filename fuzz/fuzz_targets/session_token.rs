#![no_main]
//! Session tokens: every request with a passkey session carries one, and the
//! node reads it before it knows who sent it.
//!
//! A token is either refused or verifies under exactly the key that minted
//! it: one that verifies under the node's hybrid key never verifies under
//! another's, and a `v2` token (Ed25519 alone) never verifies
//! ([Hybrid session tokens](https://calimero-network.github.io/core/protocol/identities/#hybrid-session-tokens)).

use std::sync::LazyLock;

use calimero_identity::hybrid::HybridKeyPair;
use calimero_identity::{peek_session, verify_session};
use libfuzzer_sys::fuzz_target;

static KEY: LazyLock<HybridKeyPair> = LazyLock::new(|| HybridKeyPair::from_seed(&[7; 32]));
static OTHER: LazyLock<HybridKeyPair> = LazyLock::new(|| HybridKeyPair::from_seed(&[8; 32]));

fuzz_target!(|data: &[u8]| {
    let token = String::from_utf8_lossy(data);
    let _ = peek_session(&token);
    for now in [0, u64::MAX] {
        if verify_session(KEY.public_key(), &token, now).is_ok() {
            assert!(
                !token.starts_with("v2."),
                "a v2 token verified"
            );
            assert!(
                verify_session(OTHER.public_key(), &token, now).is_err(),
                "a token verified under two keys"
            );
        }
    }
});
