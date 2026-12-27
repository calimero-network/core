//! `BlobRef`s in stored values.

use std::sync::Arc;

use calimero_app_host::{
    parse_blob_id, HostDenied, InvocationKind, MemoryFiles, RunLimit, RunLimitKind, Status, Usage,
    MAX_RUN_BYTES, MAX_WRITES,
};

use crate::common::{base, blob_ref, core_for, empty_host, inv};

#[test]
fn a_value_may_refer_only_to_the_apps_own_files() {
    let state = base(&[]);
    let files = MemoryFiles::default();
    let held = parse_blob_id(&files.insert(b"abc")).unwrap();
    let mut host = core_for(&state, &inv(InvocationKind::Call)).with_files(Arc::new(files.clone()));
    host.storage_put(b"held", &blob_ref(held)).unwrap().unwrap();
    assert!(matches!(
        host.storage_put(b"other", &blob_ref([8; 32])),
        Err(HostDenied(_))
    ));
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.diff.len(), 1);
}

/// An attempt ends before a large value is decoded to find its references; one with none is
/// not decoded, and a small one costs little.
#[test]
fn an_attempt_decodes_no_large_value() {
    let state = base(&[]);
    let files = MemoryFiles::default();
    let held = blob_ref(parse_blob_id(&files.insert(b"abc")).unwrap());
    let host = || core_for(&state, &inv(InvocationKind::Call)).with_files(Arc::new(files.clone()));
    let far = std::time::Instant::now() + std::time::Duration::from_secs(60);
    let large = calimero_cbor::to_vec(&calimero_cbor::Value::Array(vec![
        calimero_cbor::from_slice(&held).unwrap(),
        calimero_cbor::Value::Bytes(vec![0; 100_000]),
    ]))
    .unwrap();
    let mut attempt = host().with_attempt(far);
    attempt.storage_put(b"small", &held).unwrap().unwrap();
    attempt
        .storage_put(b"plain", &[0; 100_000])
        .unwrap()
        .unwrap();
    assert!(attempt.storage_put(b"large", &large).is_err());
    // One past what a run may write is not even looked through; the run in full refuses it.
    let past = vec![0; MAX_RUN_BYTES + 1];
    assert!(attempt.storage_put(b"past", &past).is_err());
    assert!(host().storage_put(b"past", &past).unwrap().is_err());
    host().storage_put(b"large", &large).unwrap().unwrap();
}

/// A write past a run limit is answered with the limit before its value is decoded, so a
/// value that also names an unknown file never gets that far.
#[test]
fn a_write_past_a_run_limit_is_refused_before_its_files_are_looked_for() {
    let mut host = empty_host(&inv(InvocationKind::Call));
    let mut value = blob_ref([8; 32]);
    value.resize(MAX_RUN_BYTES, 0);
    let over = RunLimit {
        limit: RunLimitKind::Bytes,
        max: MAX_RUN_BYTES as u64,
        attempted: MAX_RUN_BYTES as u64 + 1,
    };
    assert_eq!(host.storage_put(b"k", &value), Ok(Err(over)));

    for i in 0..MAX_WRITES {
        host.storage_put(&i.to_be_bytes(), b"v").unwrap().unwrap();
    }
    let over = RunLimit {
        limit: RunLimitKind::Writes,
        max: u64::from(MAX_WRITES),
        attempted: u64::from(MAX_WRITES) + 1,
    };
    assert_eq!(host.storage_put(b"k", &blob_ref([8; 32])), Ok(Err(over)));
}

#[test]
fn a_write_refused_for_an_unknown_file_counts_nothing() {
    let mut host = empty_host(&inv(InvocationKind::Call));
    let unknown = Err(HostDenied("unknown blob".to_owned()));
    assert_eq!(host.storage_put(b"k", &blob_ref([8; 32])), unknown);
    let fills_the_run = vec![0; MAX_RUN_BYTES - 1];
    assert_eq!(host.storage_put(b"k", &fills_the_run), Ok(Ok(())));
}
