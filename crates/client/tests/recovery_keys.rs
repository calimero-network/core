//! A recovery file's data key opens with its holder's secret, whichever release sealed it: the
//! fixture is a file an earlier Rust release wrote, which mero-js and mero-py open too.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use calimero_client::recovery::{new_keypair, open_key, public_of, seal_key, Header};
use serde_json::Value;

fn fixture() -> Value {
    serde_json::from_str(include_str!(
        "../../../sdks/clients/mero-js/src/recovery/rust-fixture.json"
    ))
    .unwrap()
}

fn key(fixture: &Value, name: &str) -> [u8; 32] {
    let hex = fixture[name].as_str().unwrap();
    hex::decode(hex).unwrap().try_into().unwrap()
}

fn header(fixture: &Value) -> Header {
    serde_json::from_str(fixture["header"].as_str().unwrap()).unwrap()
}

#[test]
fn a_file_an_earlier_release_sealed_still_opens() {
    let fixture = fixture();
    let secret = key(&fixture, "secret");
    assert_eq!(public_of(&secret).unwrap(), key(&fixture, "public"));
    let opened = open_key(&header(&fixture), &secret).unwrap();
    assert_eq!(*opened, key(&fixture, "dataKey"));
}

#[test]
fn a_new_key_pair_opens_what_is_sealed_to_it_and_no_other_does() {
    let (secret, public) = new_keypair();
    let (enc, wrapped) = seal_key(&public, &[7; 32]).unwrap();
    let mut header = header(&fixture());
    header.enc = hex::encode(enc);
    header.wrapped_key = hex::encode(wrapped);
    assert_eq!(*open_key(&header, &secret).unwrap(), [7; 32]);
    assert!(open_key(&header, &new_keypair().0).is_err());
}
