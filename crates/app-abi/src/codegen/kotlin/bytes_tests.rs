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

fn kt(abi: &AppAbi) -> String {
    module(abi, "AppClient", "p", false)
}

#[test]
fn a_byte_body_call_takes_the_bytes_as_a_byte_array() {
    let kt = kt(&bytes_abi());
    assert!(kt.contains("    suspend fun put(\n        name: String,\n        data: ByteArray,\n        idempotencyKey: String? = null,\n    ): String ="), "{kt}");
    assert!(
        kt.contains("node.callWithBody(app, method, args, data, idempotencyKey)"),
        "{kt}"
    );
}

#[test]
fn a_stream_view_returns_the_verified_stream() {
    let kt = kt(&bytes_abi());
    assert!(kt.contains("    fun get(\n        id: String,\n        minIndex: Long? = null,\n    ): ViewStream ="), "{kt}");
    assert!(kt.contains("import com.calimero.mero.ViewStream\n"), "{kt}");
    assert!(
        kt.contains("node.viewStream(app, method, args, minIndex)"),
        "{kt}"
    );
}

#[test]
fn a_public_stream_view_is_read_from_the_public_route() {
    let kt = kt(&bytes_abi());
    assert!(
        kt.contains("    suspend fun shown(\n        minIndex: Long? = null,\n    ): ByteArray ="),
        "{kt}"
    );
    assert!(
        kt.contains("node.apps.publicViewRead(app, method, args.toString(), minIndex)"),
        "{kt}"
    );
}

#[test]
fn an_app_without_byte_methods_declares_no_byte_senders() {
    let kt = kt(&abi(json!({
        "abiVersion": 1,
        "methods": { "plain": { "kind": "view", "params": [], "returns": "string" } },
    })));
    assert!(
        !kt.contains("invokeCallBody") && !kt.contains("ViewStream"),
        "{kt}"
    );
}
