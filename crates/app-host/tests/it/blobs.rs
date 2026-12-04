//! `BlobRef`s in stored values.

use std::sync::Arc;

use calimero_app_host::{parse_blob_id, HostDenied, InvocationKind, MemoryFiles, Status, Usage};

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
