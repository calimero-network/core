use serde_json::json;

use super::*;
use crate::test_support::{abi, empty_abi};

fn sw() -> Sw<'static> {
    let abi = empty_abi();
    Sw::new(abi, Names::new(abi))
}

#[test]
fn types_at_the_top_and_on_the_wire() {
    let mut sw = sw();
    // ABI type, Swift type, wire type.
    let cases = [
        ("u64", "UInt64", "DecimalString<UInt64>"),
        ("i64", "Int64", "DecimalString<Int64>"),
        ("bytes", "Data", "Base64URL"),
        ("option<u64>", "UInt64?", "DecimalString<UInt64>?"),
        ("option<bytes>", "Data?", "Base64URL?"),
        ("u32", "UInt32", "UInt32"),
        ("[u8;32]", "[UInt8]", "[UInt8]"),
        (
            "list<u64>",
            "[DecimalString<UInt64>]",
            "[DecimalString<UInt64>]",
        ),
        (
            "option<option<u64>>",
            "DecimalString<UInt64>??",
            "DecimalString<UInt64>??",
        ),
        (
            "BTreeMap<String,u32>",
            "[String: UInt32]",
            "[String: UInt32]",
        ),
        (
            "tuple<u32, string>",
            "Tuple2<UInt32, String>",
            "Tuple2<UInt32, String>",
        ),
        ("Item", "Item", "Item"),
        ("Page<Item>", "Page_Item", "Page_Item"),
        ("unit", "JSONValue", "JSONValue"),
    ];
    for (abi, native, wire) in cases {
        let t = Type::parse(abi);
        assert_eq!(sw.ty(&t, true), native, "{abi}");
        assert_eq!(sw.wire(&t), wire, "{abi}");
    }
    assert_eq!(sw.tuples, BTreeSet::from([2]));
}

#[test]
fn conversions_between_swift_and_wire() {
    let u64 = Type::parse("u64");
    let opt = Type::parse("option<bytes>");
    assert_eq!(to_wire(&u64, "big"), "DecimalString(big)");
    assert_eq!(from_wire(&u64, "result"), "result.value");
    assert_eq!(to_wire(&opt, "blob"), "blob.map { Base64URL($0) }");
    assert_eq!(from_wire(&opt, "result"), "result?.data");
    let list = Type::parse("list<string>");
    assert_eq!(to_wire(&list, "names"), "names");
}

#[test]
fn identifiers() {
    assert_eq!(ident("default"), "`default`");
    assert_eq!(ident("0"), "_0");
    assert_eq!(string_literal("a\"b\\"), "\"a\\\"b\\\\\"");
}

/// Errors and events become cases with typed fields, named clear of keywords and of the
/// fallback case; a method named `events` moves the stream to `appEvents`.
#[test]
fn errors_events_and_names() {
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": { "events": { "kind": "call", "params": [["in", "string"]] } },
        "errors": { "NotFound": { "id": "u64" }, "Rejected": { "0": "string" }, "Unknown": {} },
        "events": { "Default": { "blob": "option<bytes>" } },
    }));
    let out = module(&abi, "AppClient");
    for expected in [
        r#"        case notFound(id: UInt64)"#,
        r#"        case rejected(_0: String)"#,
        r#"        case `default`(blob: Data?)"#,
        r#"        case unknown\n"#,
        r#"        case unknown_(code: String, fields: [String: JSONValue])"#,
        r#"case "Default": self = try .`default`(blob: fields.decode("blob", Base64URL?.self)?.data)"#,
        r#"public func appEvents(from: Int = 0)"#,
        r#"    public func events(\n        `in`: String,"#,
    ] {
        let expected = expected.replace("\\n", "\n");
        assert!(out.contains(&expected), "{expected} not in\n{out}");
    }
}

/// A described type is a nested Codable type (generic where the Rust type is, boxed where it
/// holds itself); a type without a shape stays `JSONValue`.
#[test]
fn described_types_are_nested_types() {
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": { "get": { "kind": "view", "params": [["page", "Page<Node>"], ["raw", "Raw"]], "returns": "Shape" } },
        "types": {
            "Node": { "kind": "record", "fields": [["id", "u64"], ["next", "option<Node>", { "optional": true }]] },
            "Page": { "kind": "record", "params": ["T"], "fields": [["items", "list<T>"]] },
            "Shape": { "kind": "enum", "tag": "kind", "variants": [{ "name": "dot" }, { "name": "box", "fields": [["inner", "Shape"]] }] },
        },
    }));
    let out = module(&abi, "AppClient");
    for expected in [
        "    public typealias Raw = JSONValue",
        "    public struct Node: Codable, Sendable, Equatable {\n        public var id: UInt64\n        @Indirect public var next: Node?",
        "    public struct Page<T: Codable & Sendable & Equatable>: Codable, Sendable, Equatable {",
        "    public indirect enum Shape: Codable, Sendable, Equatable {",
        "        case box(inner: Shape)",
        r#"let tag = try container.decode(String.self, forKey: Key("kind"))"#,
        "        page: Page<Node>,",
        "    public enum Indirect<Value: Sendable & Equatable>",
    ] {
        assert!(out.contains(expected), "{expected} not in\n{out}");
    }
    assert!(!out.contains("typealias Node"), "{out}");
}
