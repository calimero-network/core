#![no_main]
//! Session tokens: every request with a passkey session carries one, and the
//! node reads it before it knows who sent it.
//!
//! A token is either refused or verifies under exactly the keys that minted
//! it: one that verifies under the node's keys never verifies under another's,
//! a `v2` token under the Ed25519 key and a `v3` one under the hybrid key
//! ([Hybrid session tokens](https://calimero-network.github.io/core/protocol/identities/#hybrid-session-tokens)).

use std::sync::LazyLock;

use calimero_identity::hybrid::HybridKeyPair;
use calimero_identity::{peek_session, verify_session, IssuerKeys};
use libfuzzer_sys::fuzz_target;

static KEY: LazyLock<HybridKeyPair> = LazyLock::new(|| HybridKeyPair::from_seed(&[7; 32]));
static OTHER: LazyLock<HybridKeyPair> = LazyLock::new(|| HybridKeyPair::from_seed(&[8; 32]));

fuzz_target!(|data: &[u8]| {
    let token = String::from_utf8_lossy(data);
    let _ = peek_session(&token);
    let (key, other) = (KEY.public_key(), OTHER.public_key());
    let (key_ed25519, other_ed25519) = (key.ed25519(), other.ed25519());
    for now in [0, u64::MAX] {
        for hybrid in [false, true] {
            let keys = IssuerKeys {
                ed25519: &key_ed25519,
                hybrid: hybrid.then_some(key),
            };
            if verify_session(keys, &token, now).is_ok() {
                let others = IssuerKeys {
                    ed25519: &other_ed25519,
                    hybrid: hybrid.then_some(other),
                };
                assert!(
                    verify_session(others, &token, now).is_err(),
                    "a token verified under two keys"
                );
            }
        }
    }
});
