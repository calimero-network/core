//! `BlobRef`s in stored values.

use std::sync::Arc;

use calimero_app_host::{
    parse_blob_id, HostDenied, InvocationKind, MemoryFiles, Status, Usage, MAX_RUN_BYTES,
};

use crate::common::{base, blob_ref, core_for, inv};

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
