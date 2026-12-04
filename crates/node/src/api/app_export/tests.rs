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
        file,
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
    let group = |final_refs: u32| json!({ "held": true, "grouped": true, "finalRefs": final_refs });
    assert_eq!(kind(&seal(group(0))), "skip", "a group's non-final output");
    assert_eq!(
        kind(&seal(group(1))),
        "file",
        "the owner exports a group's final"
    );
}

#[test]
fn a_blob_record_without_a_file_does_not_read() {
    let record = json!({ "size": 5, "mime": "", "refs": 1, "idleSinceMs": 0 });
    let row = PortableRow::Hidden {
        tag: rows::CBLOB,
        key: vec![7; 32],
        value: stored::row(&record).unwrap(),
    };
    assert!(classify(&row).is_err());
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
