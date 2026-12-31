//! `tests/fixtures/recovery-order.json` says which of an app's recovery files is the newest:
//! `sort_oldest_first` here, `holderRecoveryBody` in mero-js and `holder_recovery_body` in mero-py
//! are each held to it.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use calimero_client::recovery::{sort_oldest_first, Header};
use serde::Deserialize;
use serde_json::{json, Value};

#[derive(Deserialize)]
struct Case {
    name: String,
    files: Vec<Value>,
    newest: usize,
}

/// A header with `file`'s group, index and time.
fn header(file: &Value) -> Header {
    let mut header = json!({
        "format": 1, "kind": "app", "holder": { "kind": "operator" }, "cluster": "", "app": "a",
        "merod": "", "release": "", "node": 1, "recipient": "", "enc": "", "wrappedKey": "",
        "size": 0, "sha256": "", "bodyBytes": 0, "bodySha256": "", "signingKey": "",
        "attestation": null,
    });
    let fields = file.as_object().unwrap().clone();
    header.as_object_mut().unwrap().extend(fields);
    serde_json::from_value(header).unwrap()
}

#[test]
fn the_newest_recovery_file_is_the_one_every_client_takes() {
    let cases: Vec<Case> =
        serde_json::from_str(include_str!("fixtures/recovery-order.json")).unwrap();
    for case in cases {
        let mut files: Vec<_> = case.files.iter().map(header).enumerate().collect();
        sort_oldest_first(&mut files, |(_, h)| h);
        assert_eq!(files.last().unwrap().0, case.newest, "{}", case.name);
    }
}
