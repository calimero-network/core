use serde_json::json;

use super::*;
use crate::test_support::abi;

fn bytes_abi() -> AppAbi {
    abi(json!({
        "abiVersion": 1,
        "methods": {
            "put": { "kind": "call", "params": [["name", "string"], ["tag", "option<string>"]], "returns": "string", "acceptsBody": true },
            "get": { "kind": "view", "params": [["id", "string"]], "answersStream": true },
            "shown": { "kind": "view", "params": [], "answersStream": true, "publicView": true },
            "plain": { "kind": "view", "params": [], "returns": "string" },
        },
    }))
}

#[test]
fn a_byte_body_call_takes_the_bytes_after_the_required_arguments() {
    let py = module(&bytes_abi(), "AppClient");
    assert!(
        py.contains("def put(self, name: str, data: bytes, tag: Optional[str] = None, *, idempotency_key: Optional[str] = None) -> str:"),
        "{py}"
    );
    assert!(
        py.contains("self._call_body(\"put\", args, data, idempotency_key)"),
        "{py}"
    );
}

#[test]
fn a_stream_view_returns_the_verified_stream() {
    let py = module(&bytes_abi(), "AppClient");
    assert!(
        py.contains("def get(self, id: str, *, min_index: Optional[int] = None) -> ViewStream:"),
        "{py}"
    );
    assert!(
        py.contains("self._client.view_stream(self._app, \"get\", args, min_index)"),
        "{py}"
    );
    assert!(
        py.contains("from calimero_client_py.byte_calls import ViewStream"),
        "{py}"
    );
}

#[test]
fn a_public_stream_view_is_read_from_the_public_route() {
    let py = module(&bytes_abi(), "AppClient");
    assert!(
        py.contains("def shown(self, *, min_index: Optional[int] = None) -> bytes:"),
        "{py}"
    );
    assert!(
        py.contains("self._client.json.apps.public_view_read("),
        "{py}"
    );
    assert!(py.contains("\nimport json\n"), "{py}");
}

#[test]
fn an_app_without_byte_methods_declares_no_byte_senders() {
    let py = module(
        &abi(json!({
            "abiVersion": 1,
            "methods": { "plain": { "kind": "view", "params": [], "returns": "string" } },
        })),
        "AppClient",
    );
    assert!(
        !py.contains("_call_body") && !py.contains("ViewStream") && !py.contains("import json"),
        "{py}"
    );
}
