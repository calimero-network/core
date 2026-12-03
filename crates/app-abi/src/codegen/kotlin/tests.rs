use serde_json::json;

use super::*;
use crate::test_support::{abi, empty_abi};

fn kt() -> Kt<'static> {
    let abi = empty_abi();
    Kt::new(abi, Names::new(abi), false)
}

#[test]
fn types_and_their_serializers() {
    let mut kt = kt();
    let cases = [
        ("u64", "ULong", "U64AsString"),
        ("i64", "Long", "I64AsString"),
        ("u32", "UInt", "UInt.serializer()"),
        ("bytes", "ByteArray", "Base64Url"),
        (
            "[u8;32]",
            "List<UByte>",
            "ListSerializer(UByte.serializer())",
        ),
        ("option<u64>", "ULong?", "U64AsString.nullable"),
        (
            "option<option<string>>",
            "String?",
            "String.serializer().nullable",
        ),
        (
            "list<string>",
            "List<String>",
            "ListSerializer(String.serializer())",
        ),
        (
            "BTreeSet<u8>",
            "List<UByte>",
            "ListSerializer(UByte.serializer())",
        ),
        (
            "BTreeMap<String,i64>",
            "Map<String, Long>",
            "MapSerializer(String.serializer(), I64AsString)",
        ),
        (
            "tuple<u32, string>",
            "Tuple2<UInt, String>",
            "Tuple2Serializer(UInt.serializer(), String.serializer())",
        ),
        ("Item", "JsonElement", "JsonElement.serializer()"),
        ("Page<Item>", "JsonElement", "JsonElement.serializer()"),
        ("u64_number", "ULong", "ULong.serializer()"),
        ("option<i64_number>", "Long?", "Long.serializer().nullable"),
        (
            "byte_list",
            "List<UByte>",
            "ListSerializer(UByte.serializer())",
        ),
        ("unit", "JsonElement", "JsonElement.serializer()"),
    ];
    for (abi, ty, ser) in cases {
        let t = Type::parse(abi);
        assert_eq!(kt.ty(&t), ty, "{abi}");
        assert_eq!(kt.ser(&t), ser, "{abi}");
    }
    assert_eq!(kt.tuples, BTreeSet::from([2]));
}

#[test]
fn identifiers_and_literals() {
    assert_eq!(ident("in"), "`in`");
    assert_eq!(ident("0"), "_0");
    assert_eq!(string_literal("a\"$b"), "\"a\\\"\\$b\"");
}

#[test]
fn an_app_type_named_like_a_kotlin_type_is_renamed() {
    let mut kt = kt();
    kt.names.reserve(RESERVED_TYPES.iter().copied());
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": {},
        "types": { "Flow": { "kind": "unit" }, "String2": { "kind": "unit" } },
    }));
    kt.abi = Box::leak(Box::new(abi));
    assert_eq!(kt.ty(&Type::parse("String2")), "String2");
    assert_eq!(kt.ty(&Type::Named("Flow".into())), "FlowType");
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
    let out = module(&abi, "AppClient", "calimero.generated.app", false);
    for expected in [
        r#"        data class NotFound(\n            val id: ULong,\n        ) : Refusal"#,
        r#"        data class Rejected(\n            val _0: String,\n        ) : Refusal"#,
        r#"        data object Unknown : Refusal"#,
        r#"        data class Unknown_("#,
        r#""Default" -> Default(blob = field(data, "blob", Base64Url.nullable))"#,
        r#"fun appEvents(from: Long = 0)"#,
        r#"    suspend fun events(\n        `in`: String,"#,
    ] {
        let expected = expected.replace("\\n", "\n");
        assert!(out.contains(&expected), "{expected} not in\n{out}");
    }
}

/// A described type is a nested data class or sealed interface with its own serializer
/// (generic where the Rust type is); a variant class does not shadow a type it names; a type
/// without a shape stays `JsonElement`.
#[test]
fn described_types_are_nested_types() {
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": { "get": { "kind": "view", "params": [["page", "Page<Item>"], ["raw", "Raw"]], "returns": "Either" } },
        "types": {
            "Item": { "kind": "record", "fields": [["id", "u64"], ["raw", "Raw"]] },
            "Page": { "kind": "record", "params": ["T"], "fields": [["items", "list<T>"]] },
            "Either": { "kind": "enum", "untagged": true, "variants": [{ "name": "Item", "type": "Item" }, { "name": "String", "type": "string" }] },
        },
    }));
    let out = module(&abi, "AppClient", "calimero.generated.app", false);
    for expected in [
        "    @Serializable(with = Item.Companion.Wire::class)\n    data class Item(\n        val id: ULong,\n        val raw: JsonElement,\n    ) {",
        "    @Serializable(with = Page.Companion.Wire::class)\n    data class Page<T>(",
        "    @Serializable(with = Either.Companion.Wire::class)\n    sealed interface Either {",
        "internal object Wire : KSerializer<Item>",
        "internal class Wire<T>(",
        r#"put("raw", encode(JsonElement.serializer(), value.raw))"#,
        "    data class Page<T>(",
        "fun <T> serializer(tSerializer: KSerializer<T>): KSerializer<Page<T>> = Wire(tSerializer)",
        "        data class Item_(\n            val value: Item,\n        ) : Either",
        "        data class String_(\n            val value: String,\n        ) : Either",
        r#"put("page", encode(Page.serializer(Item.serializer()), page))"#,
        "private fun <T> attempt(",
    ] {
        assert!(out.contains(expected), "{expected} not in\n{out}");
    }
    assert!(!out.contains("private fun external("), "{out}");
    // No top-level alias that an app type of the same name in the package would clash with.
    assert!(!out.contains("typealias"), "{out}");
}

/// An optional argument left `null` is not sent; a required one always is.
#[test]
fn unset_optional_arguments_are_left_out() {
    let abi = abi(json!({
        "abiVersion": 1,
        "methods": { "set": { "kind": "call", "params": [["id", "u64"], ["note", "option<string>"]] } },
    }));
    let out = module(&abi, "AppClient", "calimero.generated.app", false);
    assert!(
        out.contains(r#"put("id", encode(U64AsString, id))"#),
        "{out}"
    );
    assert!(
        out.contains(
            r#"if (note != null) put("note", encode(String.serializer().nullable, note))"#
        ),
        "{out}"
    );
}
