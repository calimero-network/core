use serde_json::json;

use super::*;

fn abi() -> AppAbi {
    AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "get": { "kind": "view", "params": [["bucket", "string"], ["key", "string"]], "returns": "option<Entry>", "allowApps": ["*"] },
            "set": { "kind": "call", "params": [["key", "string"], ["ttlMs", "option<u64>"]], "returns": "u64", "allowApps": ["*"] },
            "grant": { "kind": "call", "params": [["bucket", "string"]], "confirm": true, "allowApps": ["*"] },
            "buckets": { "kind": "view", "params": [], "returns": "list<string>" },
            "store": { "kind": "call", "params": [["price", "u64"]], "allowApps": ["*"], "allowAction": true },
        },
        "errors": { "NotGranted": { "bucket": "string" }, "EmptyKey": {} },
        "types": {
            "Entry": { "kind": "record", "fields": [["key", "string"], ["version", "u64"], ["note", "option<string>", { "optional": true }], ["next", "option<Entry>", { "optional": true }]] },
        },
    }))
    .unwrap()
}

fn reference<'a>(methods: &'a [String]) -> Use<'a> {
    Use {
        name: "kv",
        package: "com.example.kv",
        version: "0.1.0",
        range: "^0.1",
        mode: "create",
        methods,
    }
}

#[test]
fn only_what_an_app_may_call_gets_a_method() {
    let abi = abi();
    let code = uses_module(&[(reference(&[]), &abi)]).unwrap();
    assert!(
        code.contains(
            "pub fn get(&self, bucket: &str, key: &str) -> ::calimero_sdk::xcall::Pending<Result<Option<Entry>, Error>>"
        ),
        "{code}"
    );
    assert!(
        code.contains(
            "pub fn set(&self, key: &str, ttl_ms: Option<u64>) -> ::calimero_sdk::xcall::Pending<Result<u64, Error>>"
        ),
        "{code}"
    );
    assert!(code.contains("opt_u64_str::serialize"), "{code}");
    assert!(code.contains("next: Option<Box<Entry>>"), "{code}");
    // A passkey method, one no app may call and one only actions call are left out.
    for left_out in ["fn grant(", "fn buckets(", "fn store("] {
        assert!(!code.contains(left_out), "{left_out}: {code}");
    }
    assert!(code.contains("NotGranted {"), "{code}");
    assert!(code.contains("EmptyKey,"), "{code}");
    assert!(code.contains("pub fn kv() ->"), "{code}");
}

#[test]
fn a_reference_listing_methods_gets_only_those() {
    let abi = abi();
    let methods = ["get".to_owned()];
    let code = uses_module(&[(reference(&methods), &abi)]).unwrap();
    assert!(code.contains("pub fn get("), "{code}");
    assert!(!code.contains("pub fn set("), "{code}");
}

#[test]
fn an_undescribed_type_is_its_json_and_nested_u64_is_refused() {
    let abi = AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "list": { "kind": "view", "returns": "Vec<Event>", "allowApps": ["*"] },
        },
    }))
    .unwrap();
    let code = uses_module(&[(reference(&[]), &abi)]).unwrap();
    assert!(code.contains("pub type Event = "), "{code}");
    assert!(code.contains("Result<Vec<Event>, Error>"), "{code}");
    let bad = AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": { "ids": { "kind": "view", "returns": "list<u64>", "allowApps": ["*"] } },
    }))
    .unwrap();
    let err = uses_module(&[(reference(&[]), &bad)]).unwrap_err();
    assert!(err.to_string().contains("no JSON form"), "{err}");
}

#[test]
fn described_types_derive_abi_type_so_an_app_may_answer_them() {
    let abi = AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "get": { "kind": "view", "returns": "Stats", "allowApps": ["*"] },
            "raw": { "kind": "view", "returns": "Wrapped", "allowApps": ["*"] },
        },
        "types": {
            "Stats": { "kind": "record", "fields": [["at", "u64"], ["views", "u64_number"], ["peaks", "list<i64_number>"], ["shots", "byte_list"]] },
            "Shot": { "kind": "tuple", "items": ["u64_number", "string"] },
            "Wrapped": { "kind": "record", "fields": [["inner", "Opaque"]] },
            "Wide": { "kind": "record", "fields": [["n", "usize"]] },
            "Page": { "kind": "record", "params": ["T"], "fields": [["items", "list<T>"]] },
        },
    }))
    .unwrap();
    let code = uses_module(&[(reference(&[]), &abi)]).unwrap();
    let decl = |name: &str| {
        let end = code.find(&format!("pub struct {name}")).unwrap();
        code[..end].rsplit("#[derive(").next().unwrap().to_owned()
    };
    assert!(decl("Stats").contains("::calimero_sdk::AbiType"), "{code}");
    assert!(decl("Shot").contains("::calimero_sdk::AbiType"), "{code}");
    assert!(
        decl("Page<T>").contains("::calimero_sdk::AbiType"),
        "{code}"
    );
    // A decimal-string or base64url field keeps its `with`; a plain number is marked as one.
    assert!(
        code.contains("#[serde(rename = \"at\", with = \"::calimero_sdk::json::u64_str\")]"),
        "{code}"
    );
    assert!(
        code.contains("#[abi(plain)]\n        #[serde(rename = \"views\")]"),
        "{code}"
    );
    assert!(
        code.contains("#[abi(plain)]\n        #[serde(rename = \"peaks\")]"),
        "{code}"
    );
    assert!(
        code.contains("#[abi(plain)]\n        #[serde(rename = \"shots\")]"),
        "{code}"
    );
    assert!(
        code.contains("pub struct Shot(#[abi(plain)] pub u64, pub String);"),
        "{code}"
    );
    // What reaches an undescribed type, or an integer with no JSON form, derives serde only.
    assert!(!decl("Wrapped").contains("AbiType"), "{code}");
    assert!(!decl("Wide").contains("AbiType"), "{code}");
}

#[test]
fn identifiers() {
    assert_eq!(snake("addEvent"), "add_event");
    assert_eq!(snake("ttlMs"), "ttl_ms");
    assert_eq!(snake("type"), "r#type");
    assert_eq!(snake("self"), "self_");
    assert_eq!(snake("0"), "_0");
    assert!(!is_reference_name("Kv"));
    assert!(!is_reference_name("type"));
}
