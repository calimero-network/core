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
