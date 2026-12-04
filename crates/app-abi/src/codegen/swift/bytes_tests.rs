use serde_json::json;

use super::*;
use crate::test_support::abi;

fn bytes_abi() -> AppAbi {
    abi(json!({
        "abiVersion": 1,
        "methods": {
            "put": { "kind": "call", "params": [["name", "string"]], "returns": "string", "acceptsBody": true },
            "get": { "kind": "view", "params": [["id", "string"]], "answersStream": true },
            "shown": { "kind": "view", "params": [], "answersStream": true, "publicView": true },
            "plain": { "kind": "view", "params": [], "returns": "string" },
        },
    }))
}

#[test]
fn a_byte_body_call_takes_the_bytes_as_data() {
    let sw = module(&bytes_abi(), "AppClient");
    assert!(sw.contains("        name: String,\n        data: Data,\n        idempotencyKey: String? = nil\n    ) async throws -> String {"), "{sw}");
    assert!(sw.contains("try await invokeCallBody(\"put\", args, data: data, idempotencyKey: idempotencyKey, as: "), "{sw}");
    assert!(sw.contains("client.callWithBody(app: app, method: method, args: value, data: data, idempotencyKey: idempotencyKey)"), "{sw}");
}

#[test]
fn a_stream_view_returns_the_verified_stream() {
    let sw = module(&bytes_abi(), "AppClient");
    assert!(sw.contains("        id: String,\n        minIndex: Int? = nil\n    ) async throws -> StreamedView {"), "{sw}");
    assert!(
        sw.contains("client.viewStream(app: app, method: method, args: value, minIndex: minIndex)"),
        "{sw}"
    );
}

#[test]
fn a_public_stream_view_is_read_from_the_public_route() {
    let sw = module(&bytes_abi(), "AppClient");
    assert!(
        sw.contains("        minIndex: Int? = nil\n    ) async throws -> Data {"),
        "{sw}"
    );
    assert!(
        sw.contains("client.apps.publicViewRead(app: app, method: method, args: query,"),
        "{sw}"
    );
}

#[test]
fn an_app_without_byte_methods_declares_no_byte_senders() {
    let sw = module(
        &abi(json!({
            "abiVersion": 1,
            "methods": { "plain": { "kind": "view", "params": [], "returns": "string" } },
        })),
        "AppClient",
    );
    assert!(
        !sw.contains("invokeCallBody") && !sw.contains("StreamedView"),
        "{sw}"
    );
}
