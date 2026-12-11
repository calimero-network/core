use std::collections::BTreeMap;

use calimero_bundle::{sign_deny_list, verify_deny_list, DenyEntry, DenyList};
use ed25519_dalek::SigningKey;

use super::{accept, Accepted, TRUSTED_SIGNERS};

fn list(key: &SigningKey, sequence: u64, versions: &[&str]) -> DenyList {
    let entries: Vec<DenyEntry> = versions
        .iter()
        .map(|v| DenyEntry {
            package: "com.a".to_owned(),
            version: (*v).to_owned(),
            reason: None,
        })
        .collect();
    verify_deny_list(&sign_deny_list(sequence, &entries, key).expect("signs")).expect("verifies")
}

#[test]
fn the_sequence_only_moves_forward() {
    let key = SigningKey::from_bytes(&[1; 32]);
    let mut held = BTreeMap::new();

    assert_eq!(
        accept(&mut held, list(&key, 2, &["1.0.0"])),
        Accepted::Newer
    );
    assert_eq!(accept(&mut held, list(&key, 2, &["1.0.0"])), Accepted::Same);
    // A registry serving an older list strips nothing.
    assert_eq!(
        accept(&mut held, list(&key, 1, &[])),
        Accepted::Older { held: 2 }
    );
    // Two lists under one sequence: the first stays.
    assert_eq!(
        accept(&mut held, list(&key, 2, &["1.0.1"])),
        Accepted::Conflicting
    );
    let signer = list(&key, 1, &[]).signer_id;
    assert!(held[&signer].denies("com.a", "1.0.0").is_some());
    assert!(held[&signer].denies("com.a", "1.0.1").is_none());

    assert_eq!(
        accept(&mut held, list(&key, 3, &["1.0.0", "1.0.1"])),
        Accepted::Newer
    );
    assert_eq!(held[&signer].sequence, 3);
}

#[test]
fn each_signer_keeps_its_own_sequence() {
    let (a, b) = (
        SigningKey::from_bytes(&[1; 32]),
        SigningKey::from_bytes(&[2; 32]),
    );
    let mut held = BTreeMap::new();
    assert_eq!(accept(&mut held, list(&a, 5, &[])), Accepted::Newer);
    assert_eq!(accept(&mut held, list(&b, 1, &[])), Accepted::Newer);
    assert_eq!(held.len(), 2);
}

#[test]
fn the_compiled_in_signers_are_did_keys() {
    assert!(!TRUSTED_SIGNERS.is_empty());
    for signer in TRUSTED_SIGNERS {
        assert!(calimero_bundle::is_signer_id_did_key(signer), "{signer}");
        assert_ne!(*signer, calimero_bundle::DEV_SIGNER_ID);
    }
}
