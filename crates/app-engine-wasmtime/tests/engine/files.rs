//! `calimero:app/files` and run outputs on a replica: a call writes and publishes, a view is
//! refused, and a node without files answers a soft error.

use std::sync::Arc;

use calimero_app_host::{
    Budget, Engine, HostCore, InvocationKind, MemoryFiles, Outcome, Status, TrapKind,
    FILES_DISABLED, NOT_A_RUN_OUTPUT,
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
fn a_guest_publishes_a_run_output_in_a_call_and_is_denied_in_a_view() {
    let fx = Fixture::new();
    let app = fx.prepare("files");
    let files = MemoryFiles::default();
    let output = files.insert(b"sealed output");
    files.mark_output(&output);

    let call = with_files(InvocationKind::Call, "publish", output.as_bytes(), &files);
    let out = fx.engine.invoke(&app, call, Budget::call());
    assert_ok(&out);
    let blob = hex::encode(Sha256::digest(b"sealed output"));
    assert_eq!(out.result, blob.as_bytes());
    assert_eq!(out.published.len(), 1);
    assert_eq!(out.published[0].bytes, b"sealed output");

    let view = with_files(InvocationKind::View, "peek", output.as_bytes(), &files);
    let out = fx.engine.invoke(&app, view, Budget::view());
    assert_trap(&out, TrapKind::HostDenied);

    let other = files.insert(b"uploaded");
    let call = with_files(InvocationKind::Call, "publish", other.as_bytes(), &files);
    let out = fx.engine.invoke(&app, call, Budget::call());
    assert_files_error(&out, NOT_A_RUN_OUTPUT);
}

#[test]
fn a_guest_reads_who_uploaded_a_file() {
    let fx = Fixture::new();
    let app = fx.prepare("files");
    let files = MemoryFiles::default();
    let uploaded = files.insert_by(b"theirs", "bob");
    let made = files.insert(b"made by a call");
    for (id, expected) in [
        (uploaded.as_str(), "bob"),
        (made.as_str(), ""),
        ("nope", ""),
    ] {
        let view = with_files(InvocationKind::View, "uploader", id.as_bytes(), &files);
        let out = fx.engine.invoke(&app, view, Budget::view());
        assert_ok(&out);
        assert_eq!(out.result, expected.as_bytes(), "{id}");
    }
}

#[test]
fn a_node_without_files_gives_the_guest_a_soft_error() {
    let fx = Fixture::new();
    let app = fx.prepare("files");
    assert_files_error(&fx.call(&app, "write", b""), FILES_DISABLED);
}
