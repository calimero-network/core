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
fn a_byte_body_call_takes_the_bytes_and_sends_them_as_the_body() {
    let ts = module(&bytes_abi(), "AppClient");
    assert!(
        ts.contains("async put(this: AppClient<AppBytesTransport>, args: PutArgs, data: Uint8Array | Blob, options: BodyCallOptions = {}): Promise<string> {"),
        "{ts}"
    );
    assert!(
        ts.contains("callWithBody(this.#app, method, args, data,"),
        "{ts}"
    );
}

#[test]
fn a_stream_view_returns_the_verified_stream() {
    let ts = module(&bytes_abi(), "AppClient");
    assert!(
        ts.contains("get(this: AppClient<AppBytesTransport>, args: GetArgs, options: StreamOptions = {}): AsyncGenerator<Uint8Array, StreamedView> {"),
        "{ts}"
    );
    assert!(
        ts.contains("this.#client.viewStream(this.#app, method, args, options)"),
        "{ts}"
    );
}

#[test]
fn a_public_stream_view_is_read_from_the_public_route() {
    let ts = module(&bytes_abi(), "AppClient");
    assert!(
        ts.contains("shown(this: AppClient<AppBytesTransport>, options: StreamOptions = {}): Promise<Blob> {"),
        "{ts}"
    );
    assert!(ts.contains("this.#client.apps.publicViewRead("), "{ts}");
}

#[test]
fn an_app_without_byte_methods_declares_no_byte_transport() {
    let ts = module(
        &abi(json!({
            "abiVersion": 1,
            "methods": { "plain": { "kind": "view", "params": [], "returns": "string" } },
        })),
        "AppClient",
    );
    assert!(
        !ts.contains("AppBytesTransport") && !ts.contains("callWithBody"),
        "{ts}"
    );
}
