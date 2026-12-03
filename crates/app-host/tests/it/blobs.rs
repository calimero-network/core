//! Blob metadata, download grants and `BlobRef`s in stored values.

use std::sync::Arc;

use calimero_app_host::{
    BlobHost, BlobInfo, HostDenied, InvocationKind, Status, Usage, MAX_GRANT_TTL_SECS,
};

use crate::common::{base, blob_ref, core_for, inv};

#[test]
fn blobs_answer_from_the_nodes_record_and_grants_expire_from_the_run_clock() {
    let state = base(&[]);
    for kind in [
        InvocationKind::Call,
        InvocationKind::View,
        InvocationKind::Timer,
    ] {
        let mut host = core_for(&state, &inv(kind)).with_blobs(Arc::new(OneBlob));
        let id = "09".repeat(32);
        assert_eq!(host.blobs_info(&id).unwrap().unwrap().size, 3);
        assert_eq!(host.blobs_info(&"08".repeat(32)), Ok(None));
        assert_eq!(host.blobs_info("not hex"), Ok(None));
        assert_eq!(host.blobs_grant(&id, 60).unwrap(), "grant@61000");
        assert!(host.blobs_grant(&id, 0).is_err());
        assert!(host.blobs_grant(&id, MAX_GRANT_TTL_SECS + 1).is_err());
        assert!(host.blobs_grant(&"08".repeat(32), 60).is_err());
    }
    for kind in [InvocationKind::Action, InvocationKind::Migrate] {
        let host = core_for(&state, &inv(kind)).with_blobs(Arc::new(OneBlob));
        assert!(host.blobs_info(&"09".repeat(32)).is_err(), "{kind:?}");
    }
}

#[test]
fn a_published_blob_is_granted_only_in_logged_writes() {
    let state = base(&[]);
    let id = "09".repeat(32);
    for kind in [
        InvocationKind::Call,
        InvocationKind::Init,
        InvocationKind::XcallDeliver,
    ] {
        let mut host = core_for(&state, &inv(kind)).with_blobs(Arc::new(PublishedBlob));
        assert!(host.blobs_grant(&id, 60).is_ok(), "{kind:?}");
    }
    for kind in [InvocationKind::View, InvocationKind::Action] {
        let mut host = core_for(&state, &inv(kind)).with_blobs(Arc::new(PublishedBlob));
        assert!(host.blobs_grant(&id, 60).is_err(), "{kind:?}");
    }
}

#[test]
fn a_value_may_refer_only_to_the_apps_own_blobs() {
    let state = base(&[]);
    let mut host = core_for(&state, &inv(InvocationKind::Call)).with_blobs(Arc::new(OneBlob));
    host.storage_put(b"held", &blob_ref([9; 32]))
        .unwrap()
        .unwrap();
    assert!(matches!(
        host.storage_put(b"other", &blob_ref([8; 32])),
        Err(HostDenied(_))
    ));
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.diff.len(), 1);
}

/// One blob, `[9; 32]`, granted as `"<hex>@<expires_ms>"`.
struct OneBlob;

/// [`OneBlob`], published: its grants are minted only where the log records the caller.
struct PublishedBlob;

impl BlobHost for OneBlob {
    fn info(&self, id: &[u8; 32]) -> Option<BlobInfo> {
        (*id == [9; 32]).then(|| BlobInfo {
            size: 3,
            sha256: vec![9; 32],
            mime: "text/plain".to_owned(),
        })
    }
    fn grant(&self, _id: &[u8; 32], expires_ms: u64) -> String {
        format!("grant@{expires_ms}")
    }
}

impl BlobHost for PublishedBlob {
    fn info(&self, id: &[u8; 32]) -> Option<BlobInfo> {
        OneBlob.info(id)
    }
    fn grant(&self, id: &[u8; 32], expires_ms: u64) -> String {
        OneBlob.grant(id, expires_ms)
    }
    fn published(&self, _id: &[u8; 32]) -> bool {
        true
    }
}
