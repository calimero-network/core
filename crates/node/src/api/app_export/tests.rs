//! Tests of how an export classifies the rows of an app's state and judges its files as it goes.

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
        uncharged: false,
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

fn app() -> AppRecord {
    serde_json::from_value(json!({
        "appId": "a", "name": "n", "group": 2, "bundle": "b", "owner": "alice",
        "org": "o", "replicas": [1], "createdAt": 0,
    }))
    .unwrap()
}

fn seal(extra: serde_json::Value) -> FileSeal {
    let mut seal = json!({ "sha256": "", "segments": ["aa"] });
    seal.as_object_mut()
        .unwrap()
        .extend(extra.as_object().unwrap().clone());
    serde_json::from_value(seal).unwrap()
}

#[test]
fn the_leaders_record_decides_whether_a_file_still_leaves() {
    let held = |extra| judge(Some(Some((5, seal(extra)))));
    assert_eq!(held(json!({})), Leader::Yes);
    assert_eq!(held(json!({ "held": true, "finalRefs": 1 })), Leader::Yes);
    assert_eq!(held(json!({ "scope": "run" })), Leader::No);
    assert_eq!(held(json!({ "log": true })), Leader::No);
    assert_eq!(held(json!({ "held": true })), Leader::No);
    assert_eq!(
        judge(Some(None)),
        Leader::No,
        "a file the app no longer holds"
    );
    assert_eq!(judge(None), Leader::Silent, "no replica answered as leader");
}

#[test]
fn an_export_lives_through_two_silent_checks_in_a_row_and_no_refusal() {
    let mut silent = 0;
    assert!(tolerate(&mut silent, Leader::Silent));
    assert!(tolerate(&mut silent, Leader::Silent));
    assert!(
        tolerate(&mut silent, Leader::Yes),
        "an answer resets the count"
    );
    assert!(tolerate(&mut silent, Leader::Silent));
    assert!(tolerate(&mut silent, Leader::Silent));
    assert!(
        !tolerate(&mut silent, Leader::Silent),
        "a third in a row cuts"
    );
    let mut silent = 1;
    assert!(!tolerate(&mut silent, Leader::No), "a refusal cuts at once");
}

#[test]
fn a_holder_maps_every_segment_the_stream_sends_to_its_files() {
    let (a, b) = (hex::encode([1; 32]), hex::encode([2; 32]));
    let state = vec!["s1".to_owned()];
    let (fa, fb) = (
        vec!["x".to_owned(), "shared".to_owned()],
        vec!["shared".to_owned()],
    );
    let files = [(a.as_str(), &fa[..]), (b.as_str(), &fb[..])];
    let holder = Holder::new(&app(), "alice".into(), true, &state, files.into_iter()).unwrap();
    assert_eq!(
        &holder.owners["s1"][..],
        &[] as &[[u8; 32]],
        "the state has no file"
    );
    assert_eq!(&holder.owners["x"][..], &[[1; 32]]);
    assert_eq!(
        &holder.owners["shared"][..],
        &[[1; 32], [2; 32]],
        "a segment two files share is judged for both"
    );
    assert!(holder.owner_of(Some("unknown")).is_none(), "fails closed");
    assert!(holder.owner_of(None).is_none(), "fails closed");
    assert!(holder.owner_of(Some("x")).is_some());
}

#[test]
fn a_holder_refuses_a_file_id_it_cannot_map() {
    let segments = ["x".to_owned()];
    for id in ["zz", "abcd", ""] {
        let files = std::iter::once((id, &segments[..]));
        assert!(
            Holder::new(&app(), "alice".into(), true, &[], files).is_err(),
            "{id:?}"
        );
    }
}
