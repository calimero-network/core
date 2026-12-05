use serde_json::json;

use super::*;

#[test]
fn reads_the_node_answer_and_the_bare_abi() {
    let abi = json!({
        "abiVersion": 1,
        "methods": { "get": { "kind": "view", "params": [["key", "string"]], "returns": "option<string>" } },
    });
    let bare = AppAbi::from_json(&abi).unwrap();
    let wrapped = AppAbi::from_json(&json!({ "bundle": "ab", "abi": abi })).unwrap();
    assert_eq!(bare, wrapped);
    assert!(bare.methods["get"].runs_as_view());
    assert!(AppAbi::from_json(&json!({ "bundle": "ab", "abi": null })).is_err());
}

#[test]
fn node_only_methods_are_not_client_methods() {
    let abi = AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "a": { "kind": "call", "params": [] },
            "b": { "kind": "call", "params": [], "computeResult": true },
            "c": { "kind": "call", "params": [], "allowAction": true },
            "d": { "kind": "timer", "params": [], "every": "30s" },
            "e": { "kind": "init", "params": [] },
            "f": { "kind": "view", "params": [], "confirm": true },
            "g": { "kind": "call", "params": [], "jobDelivery": true },
        },
    }))
    .unwrap();
    let names: Vec<_> = abi.client_methods().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["a", "f"]);
    assert!(abi.methods["g"].job_delivery);
    assert!(!abi.methods["f"].runs_as_view());
}

#[test]
fn the_byte_body_and_stream_flags_are_read() {
    let abi = AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "put": { "kind": "call", "params": [], "acceptsBody": true },
            "get": { "kind": "view", "params": [], "answersStream": true },
            "shown": { "kind": "view", "params": [], "answersStream": true, "publicView": true },
            "plain": { "kind": "view", "params": [] },
        },
    }))
    .unwrap();
    let m = &abi.methods;
    assert!(m["put"].accepts_body && !m["put"].answers_stream);
    assert!(m["get"].answers_stream && !m["get"].public_view);
    assert!(m["shown"].answers_stream && m["shown"].public_view);
    assert!(!m["plain"].accepts_body && !m["plain"].answers_stream && !m["plain"].public_view);
}

#[test]
fn types_are_read_and_an_unreadable_entry_is_left_out() {
    let abi = AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": { "page": { "kind": "view", "returns": "Page<Item>" } },
        "types": {
            "Item": { "kind": "record", "fields": [["id", "u64"], ["note", "option<string>", { "optional": true }]] },
            "Page": { "kind": "record", "params": ["T"], "fields": [["items", "list<T>"]] },
            "Status": {
                "kind": "enum", "tag": "type",
                "variants": [{ "name": "open" }, { "name": "at", "fields": [["t", "u32"]] }],
            },
            "Broken": { "kind": "record", "fields": "nope" },
            "Future": { "kind": "intersection" },
        },
    }))
    .unwrap();
    assert_eq!(
        abi.types.keys().collect::<Vec<_>>(),
        ["Item", "Page", "Status"]
    );
    let (name, def, args) = abi.shape_of(&abi.methods["page"].returns).unwrap();
    assert_eq!(name, "Page");
    assert_eq!(
        def.instantiate(&args),
        Shape::Record(vec![Field {
            name: "items".to_owned(),
            ty: Type::List(Box::new(Type::Named("Item".to_owned()))),
            optional: false,
        }])
    );
    assert!(matches!(
        &abi.types["Status"].shape,
        Shape::Enum { repr: EnumRepr::Internal { tag }, variants } if tag == "type" && variants.len() == 2
    ));
    assert!(abi.types["Item"].shape != Shape::Unit);
    // An ABI without `types` reads, with no type described.
    let old = AppAbi::from_json(&json!({ "abiVersion": 1, "methods": {} })).unwrap();
    assert!(old.types.is_empty());
}

#[test]
fn a_wrong_shape_is_refused() {
    let bad = json!({ "abiVersion": 1, "methods": { "a": { "kind": "call", "params": [["x"]] } } });
    assert!(AppAbi::from_json(&bad).is_err());
    let bad = json!({ "abiVersion": 1, "methods": { "a": { "kind": "call", "confirm": "yes" } } });
    assert!(AppAbi::from_json(&bad).is_err());
}

#[test]
fn a_method_is_sent_by_what_it_takes_and_answers() {
    let abi = AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "call": { "kind": "call", "params": [] },
            "put": { "kind": "call", "params": [], "acceptsBody": true },
            "view": { "kind": "view", "params": [] },
            "get": { "kind": "view", "params": [], "answersStream": true },
            "shown": { "kind": "view", "params": [], "answersStream": true, "publicView": true },
            "plainPublic": { "kind": "view", "params": [], "publicView": true },
            "confirmed": { "kind": "view", "params": [], "answersStream": true, "confirm": true },
        },
    }))
    .unwrap();
    let wire = |name: &str| abi.methods[name].wire();
    assert_eq!(wire("call"), Wire::Call);
    assert_eq!(wire("put"), Wire::CallBody);
    assert_eq!(wire("view"), Wire::View);
    assert_eq!(wire("get"), Wire::ViewStream);
    assert_eq!(wire("shown"), Wire::PublicRead);
    assert_eq!(wire("plainPublic"), Wire::View);
    assert_eq!(wire("confirmed"), Wire::Call);
}
