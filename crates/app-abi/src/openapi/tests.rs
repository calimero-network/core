use serde_json::json;

use super::*;
use crate::test_support::abi;

#[test]
fn publisher_text_stays_out_of_the_enforced_description() {
    let doc = "Books a room.\n\nPublic: callers who are not signed in may call it.";
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": { "book": {
            "kind": "call", "params": [], "returns": null,
            "confirm": false, "public": false, "allowSystem": false, "doc": doc,
        } },
    }));
    let info = Info {
        title: "t".into(),
        version: "1".into(),
        app: None,
    };
    let op = &document(&abi, &info)["paths"]["/apps/{app}/methods/book"]["post"];
    assert_eq!(op["x-calimero-publisher-description"], doc);
    let description = op["description"].as_str().unwrap();
    assert!(!description.contains("Books a room"), "{description}");
    assert!(!description.contains("Public:"), "{description}");
}

fn op(methods: Value, name: &str) -> Value {
    let abi = abi(json!({ "abiVersion": 1, "methods": methods }));
    let info = Info {
        title: "t".into(),
        version: "1".into(),
        app: None,
    };
    document(&abi, &info)["paths"][format!("/apps/{{app}}/methods/{name}")]["post"].clone()
}

/// A byte-body call lists the octet-stream body and the args and key headers, as core's own
/// document does for the call route.
#[test]
fn a_byte_body_call_declares_the_octet_stream_body_and_its_headers() {
    let op = op(
        json!({ "put": { "kind": "call", "params": [], "acceptsBody": true } }),
        "put",
    );
    let content = &op["requestBody"]["content"];
    assert_eq!(
        content["application/octet-stream"]["schema"],
        json!({ "type": "string", "format": "binary" })
    );
    assert!(content["application/json"].is_object());
    let header = |name: &str| {
        op["parameters"]
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["in"] == "header" && p["name"] == name)
            .cloned()
            .unwrap_or_else(|| panic!("no header {name}"))
    };
    assert_eq!(header("x-calimero-args")["schema"]["maxLength"], 8192);
    assert_eq!(header("idempotency-key")["required"], false);
    assert_eq!(op["x-calimero-method"]["acceptsBody"], true);
}

/// A view that answers a stream declares it beside its JSON answer.
#[test]
fn a_stream_view_declares_the_stream_answer() {
    let stream = "application/vnd.calimero.stream";
    for flags in [json!({}), json!({ "publicView": true })] {
        let mut view = json!({ "kind": "view", "params": [], "answersStream": true });
        view.as_object_mut()
            .unwrap()
            .extend(flags.as_object().unwrap().clone());
        let op = op(json!({ "get": view }), "get");
        let ok = &op["responses"]["200"]["content"];
        assert_eq!(
            ok[stream]["schema"],
            json!({ "type": "string", "format": "binary", "contentMediaType": stream })
        );
        assert!(ok["application/json"].is_object());
        assert_eq!(op["x-calimero-method"]["answersStream"], true);
    }
}

#[test]
fn a_plain_method_declares_neither() {
    let op = op(
        json!({ "get": { "kind": "view", "params": [], "returns": "string" } }),
        "get",
    );
    assert!(op["responses"]["200"]["content"]["application/vnd.calimero.stream"].is_null());
    assert!(op["requestBody"]["content"]["application/octet-stream"].is_null());
    assert!(op["x-calimero-method"]["answersStream"].is_null());
}
