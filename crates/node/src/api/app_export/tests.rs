//! Tests of how an export classifies the rows of an app's state.

use serde_json::json;

use super::*;

fn blob_row(seal: serde_json::Value) -> PortableRow {
    let file = serde_json::from_value(seal).unwrap();
    let record = BlobRecord {
        size: 5,
        mime: String::new(),
        refs: 1,
        idle_since_ms: 0,
        file: Some(file),
        charged: false,
        epoch: 0,
        metered: false,
    };
    PortableRow::Hidden {
        tag: rows::CBLOB,
        key: vec![7; 32],
        value: stored::row(&record).unwrap(),
    }
}

fn kind(row: &PortableRow) -> &'static str {
    match classify(row).unwrap() {
        Row::Skip => "skip",
        Row::State => "state",
        Row::PlainBlob(_) => "plain",
        Row::File(_) => "file",
    }
}

#[test]
fn secrets_and_run_scopes_never_leave_and_other_rows_are_state() {
    let hidden = |tag| PortableRow::Hidden {
        tag,
        key: b"k".to_vec(),
        value: b"v".to_vec(),
    };
    assert_eq!(kind(&hidden(rows::CSECRET)), "skip");
    assert_eq!(kind(&hidden(rows::CRUNSCOPE)), "skip");
    assert_eq!(kind(&hidden(rows::CKV)), "state");
    let plain = PortableRow::Plain {
        key: b"k".to_vec(),
        value: b"v".to_vec(),
    };
    assert_eq!(kind(&plain), "state");
}

#[test]
fn a_file_that_may_leave_is_exported_and_a_log_a_held_or_a_scoped_one_is_not() {
    let seal = |extra: serde_json::Value| {
        let mut seal = json!({ "sha256": "", "segments": ["aa"] });
        seal.as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        blob_row(seal)
    };
    assert_eq!(kind(&seal(json!({}))), "file");
    assert_eq!(kind(&seal(json!({ "log": true }))), "skip");
    assert_eq!(kind(&seal(json!({ "held": true }))), "skip");
    assert_eq!(kind(&seal(json!({ "held": true, "finalRefs": 1 }))), "file");
    assert_eq!(kind(&seal(json!({ "scope": "run" }))), "skip");
}

#[test]
fn a_plain_blob_is_listed_with_its_record_kept_in_the_state() {
    let record = BlobRecord {
        size: 5,
        mime: String::new(),
        refs: 1,
        idle_since_ms: 0,
        file: None,
        charged: false,
        epoch: 0,
        metered: false,
    };
    let row = PortableRow::Hidden {
        tag: rows::CBLOB,
        key: vec![7; 32],
        value: stored::row(&record).unwrap(),
    };
    assert_eq!(kind(&row), "plain");
}

#[test]
fn a_blob_record_that_does_not_read_fails_the_export() {
    let row = PortableRow::Hidden {
        tag: rows::CBLOB,
        key: vec![7; 32],
        value: b"not a record".to_vec(),
    };
    assert!(classify(&row).is_err());
}
