//! `calimero:app/files` on a replica: a call writes, a view is refused, and a node without
//! files answers a soft error.

use std::sync::Arc;

use calimero_app_host::{
    Budget, Engine, HostCore, InvocationKind, MemoryFiles, Outcome, Status, TrapKind,
    FILES_DISABLED,
};
use sha2::{Digest, Sha256};

use crate::common::{assert_ok, assert_trap, host};
use crate::fixture::{file_pattern, heavy, Fixture};

/// `host(kind, method, args)` over `files`.
fn with_files(kind: InvocationKind, method: &str, args: &[u8], files: &MemoryFiles) -> HostCore {
    host(kind, method, args).with_files(Arc::new(files.clone()))
}

/// Fails unless the run ended with the `Files` app error `message`.
#[track_caller]
fn assert_files_error(out: &Outcome, message: &str) {
    match &out.status {
        Status::AppError { code, message: m } => {
            assert_eq!((code.as_str(), m.as_str()), ("Files", message));
        }
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_guest_writes_a_file_in_a_call_and_cannot_read_it_back_outside_a_compute_run() {
    let fx = Fixture::new();
    let app = fx.prepare("files");
    let files = MemoryFiles::default();

    let call = with_files(InvocationKind::Call, "write", b"", &files);
    let out = fx.engine.invoke(&app, call, heavy());
    assert_ok(&out);
    let expected = file_pattern();
    assert_eq!(out.new_files.len(), 1);
    let file = &out.new_files[0];
    assert_eq!(file.size, expected.len() as u64);
    assert_eq!(file.sha256, Sha256::digest(&expected).to_vec());
    assert_eq!(out.result, file.id.as_bytes());
    files.apply(&out.new_files);

    let view = with_files(InvocationKind::View, "read", &out.result, &files);
    assert_trap(&fx.engine.invoke(&app, view, heavy()), TrapKind::HostDenied);
}

#[test]
fn creating_a_file_in_a_view_traps_host_denied() {
    let fx = Fixture::new();
    let app = fx.prepare("files");
    let view = with_files(InvocationKind::View, "make", b"", &MemoryFiles::default());
    let out = fx.engine.invoke(&app, view, Budget::view());
    assert_trap(&out, TrapKind::HostDenied);
}

#[test]
fn a_node_without_files_gives_the_guest_a_soft_error() {
    let fx = Fixture::new();
    let app = fx.prepare("files");
    assert_files_error(&fx.call(&app, "write", b""), FILES_DISABLED);
}
