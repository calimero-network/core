use serde_json::{json, Value};

use crate::diff::{diff, Report, Severity};
use crate::AppAbi;

/// An ABI whose method `send` takes `In`, view `read` returns `Out`, `both` takes and
/// returns `Both`, and `internal` (called by no one outside) takes `Hidden`.
fn abi(types: Value) -> AppAbi {
    AppAbi::from_json(&json!({
        "abiVersion": 1,
        "methods": {
            "send": { "kind": "call", "params": [["v", "In"]] },
            "read": { "kind": "view", "params": [], "returns": "option<list<Out>>" },
            "both": { "kind": "call", "params": [["v", "Both"]], "returns": "Both" },
            "internal": { "kind": "call", "params": [["v", "Hidden"]], "allowAction": true },
        },
        "events": { "Seen": { "what": "Ev" } },
        "errors": { "Bad": { "why": "BTreeMap<String,Er>" } },
        "types": types,
    }))
    .unwrap()
}

fn lines(r: &Report, severity: Severity) -> Vec<String> {
    let mut out: Vec<String> = r
        .changes
        .iter()
        .filter(|c| c.severity == severity)
        .map(|c| format!("{}: {}", c.subject, c.message))
        .collect();
    out.sort();
    out
}

fn record(fields: Value) -> Value {
    json!({ "kind": "record", "fields": fields })
}

fn enumeration(variants: Value) -> Value {
    json!({ "kind": "enum", "variants": variants })
}

/// The same change applied to the sent, read and two-way records.
fn each_way(old: &Value, new: &Value) -> Report {
    let all = |r: &Value| json!({ "In": r, "Out": r, "Both": r, "Ev": r, "Er": r, "Hidden": r });
    diff(&abi(all(old)), &abi(all(new)))
}

#[test]
fn an_unchanged_shape_has_no_changes() {
    let t = record(json!([["a", "u32"]]));
    let r = each_way(&t, &t);
    assert!(r.changes.is_empty(), "{r}");
}

#[test]
fn a_field_added() {
    let old = record(json!([["a", "u32"]]));
    let r = each_way(&old, &record(json!([["a", "u32"], ["b", "string"]])));
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: required field `b` added (string): callers that leave it out fail",
            "type In: required field `b` added (string): callers that leave it out fail",
        ]
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        [
            "type Er: required field `b` added (string)",
            "type Ev: required field `b` added (string)",
            "type Out: required field `b` added (string)",
        ]
    );
    // `option<..>` or `optional`: senders may leave it out.
    for added in [
        json!(["b", "option<string>"]),
        json!(["b", "string", { "optional": true }]),
    ] {
        let r = each_way(&old, &record(json!([["a", "u32"], added])));
        assert!(!r.is_breaking(), "{r}");
        assert_eq!(r.changes.len(), 5, "{r}");
    }
}

#[test]
fn a_field_removed() {
    let r = each_way(
        &record(json!([["a", "u32"], ["b", "string"]])),
        &record(json!([["a", "u32"]])),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: field `b` removed: callers that send it are no longer heard",
            "type Er: field `b` removed: clients that read it break",
            "type Ev: field `b` removed: clients that read it break",
            "type In: field `b` removed: callers that send it are no longer heard",
            "type Out: field `b` removed: clients that read it break",
        ]
    );
    // Readers already handled a missing `optional` field.
    let r = each_way(
        &record(json!([["a", "u32"], ["b", "string", { "optional": true }]])),
        &record(json!([["a", "u32"]])),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: field `b` removed: callers that send it are no longer heard",
            "type In: field `b` removed: callers that send it are no longer heard",
        ]
    );
}

#[test]
fn a_field_retyped_widens_when_sent_and_narrows_when_read() {
    let r = each_way(
        &record(json!([["a", "u16"]])),
        &record(json!([["a", "u32"]])),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: field `a` widened: u16 -> u32: clients get values outside the old type",
            "type Er: field `a` widened: u16 -> u32: clients get values outside the old type",
            "type Ev: field `a` widened: u16 -> u32: clients get values outside the old type",
            "type Out: field `a` widened: u16 -> u32: clients get values outside the old type",
        ]
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["type In: field `a` widened: u16 -> u32"]
    );
    let r = each_way(
        &record(json!([["a", "option<string>"]])),
        &record(json!([["a", "string"]])),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: field `a` narrowed: option<string> -> string: values callers send in the old type are refused",
            "type In: field `a` narrowed: option<string> -> string: values callers send in the old type are refused",
        ]
    );
    // A number becoming a decimal string holds neither way.
    let r = each_way(
        &record(json!([["a", "u32"]])),
        &record(json!([["a", "u64"]])),
    );
    assert_eq!(lines(&r, Severity::Breaking).len(), 5, "{r}");
    assert!(r
        .to_string()
        .contains("type In: field `a` changed: u32 -> u64"));
}

#[test]
fn a_field_optional_or_required() {
    let required = record(json!([["a", "string"]]));
    let optional = record(json!([["a", "string", { "optional": true }]]));
    let r = each_way(&required, &optional);
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: field `a` may now be left out: clients that expect it break",
            "type Er: field `a` may now be left out: clients that expect it break",
            "type Ev: field `a` may now be left out: clients that expect it break",
            "type Out: field `a` may now be left out: clients that expect it break",
        ]
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["type In: field `a` may now be left out"]
    );
    let r = each_way(&optional, &required);
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: field `a` is now always written: callers that leave it out fail",
            "type In: field `a` is now always written: callers that leave it out fail",
        ]
    );
    // An `option<..>` field stays one a sender may leave out.
    let r = each_way(
        &record(json!([["a", "option<string>", { "optional": true }]])),
        &record(json!([["a", "option<string>"]])),
    );
    assert!(!r.is_breaking(), "{r}");
}

#[test]
fn fields_reordered_are_compatible() {
    let r = each_way(
        &record(json!([["a", "u32"], ["b", "u32"]])),
        &record(json!([["b", "u32"], ["a", "u32"]])),
    );
    assert!(!r.is_breaking(), "{r}");
    assert!(r
        .to_string()
        .contains("type In: fields reordered (JSON names them)"));
}

#[test]
fn a_variant_added_or_removed() {
    let two = enumeration(json!([{ "name": "A" }, { "name": "B" }]));
    let three = enumeration(json!([{ "name": "A" }, { "name": "B" }, { "name": "C" }]));
    let r = each_way(&two, &three);
    let exhaustive = "a client that decodes the enum exhaustively (Swift, Kotlin, a TypeScript switch) has no case for it";
    assert_eq!(
        lines(&r, Severity::Breaking),
        ["Both", "Er", "Ev", "Out"].map(|t| format!("type {t}: variant `C` added: {exhaustive}"))
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["type In: variant `C` added"]
    );
    let r = each_way(&three, &two);
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type Both: variant `C` removed: callers that send it are refused",
            "type In: variant `C` removed: callers that send it are refused",
        ]
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["Er", "Ev", "Out"].map(|t| format!("type {t}: variant `C` removed"))
    );
}

#[test]
fn variant_payloads() {
    let old = enumeration(json!([
        { "name": "N", "type": "u16" },
        { "name": "T", "items": ["u32", "string"] },
        { "name": "R", "fields": [["at", "u32"]] },
        { "name": "K" },
    ]));
    let new = enumeration(json!([
        { "name": "N", "type": "u32" },
        { "name": "T", "items": ["u32", "string", "bool"] },
        { "name": "R", "fields": [["at", "u32"], ["by", "string"]] },
        { "name": "K", "type": "string" },
    ]));
    let types = |t: &Value| json!({ "In": t, "Out": t });
    let r = diff(&abi(types(&old)), &abi(types(&new)));
    assert_eq!(
        lines(&r, Severity::Breaking),
        [
            "type In: variant `K` payload unit -> newtype",
            "type In: variant `R` required field `by` added (string): callers that leave it out fail",
            "type In: variant `T` 2 items -> 3",
            "type Out: variant `K` payload unit -> newtype",
            "type Out: variant `N` payload widened: u16 -> u32: clients get values outside the old type",
            "type Out: variant `T` 2 items -> 3",
        ]
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        [
            "type In: variant `N` payload widened: u16 -> u32",
            "type Out: variant `R` required field `by` added (string)",
        ]
    );
}

#[test]
fn a_tagging_style_change_breaks() {
    let variants = json!([{ "name": "A" }, { "name": "B", "fields": [["x", "u32"]] }]);
    let styles = [
        json!({ "kind": "enum", "variants": variants }),
        json!({ "kind": "enum", "tag": "type", "variants": variants }),
        json!({ "kind": "enum", "tag": "t", "content": "c", "variants": variants }),
        json!({ "kind": "enum", "untagged": true, "variants": variants }),
    ];
    for (i, o) in styles.iter().enumerate() {
        for (j, n) in styles.iter().enumerate() {
            let r = diff(&abi(json!({ "Out": o })), &abi(json!({ "Out": n })));
            assert_eq!(r.is_breaking(), i != j, "{i} -> {j}: {r}");
        }
    }
    let r = diff(
        &abi(json!({ "In": styles[0] })),
        &abi(json!({ "In": styles[2] })),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        ["type In: tagging external -> adjacent (tag `t`, content `c`): the JSON of every variant changes"]
    );
}

#[test]
fn untagged_variants_reordered_break_senders() {
    let ab = json!({ "kind": "enum", "untagged": true, "variants": [{ "name": "A", "type": "u32" }, { "name": "B", "type": "string" }] });
    let ba = json!({ "kind": "enum", "untagged": true, "variants": [{ "name": "B", "type": "string" }, { "name": "A", "type": "u32" }] });
    let r = diff(
        &abi(json!({ "In": ab, "Out": ab })),
        &abi(json!({ "In": ba, "Out": ba })),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        ["type In: variants reordered: serde tries untagged variants in order, so a value callers send may read as another variant"]
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["type Out: variants reordered"]
    );
    let tagged = |v: &Value| json!({ "kind": "enum", "variants": v["variants"] });
    let r = diff(
        &abi(json!({ "In": tagged(&ab) })),
        &abi(json!({ "In": tagged(&ba) })),
    );
    assert!(!r.is_breaking(), "{r}");
}

#[test]
fn a_shape_kind_change_breaks() {
    let r = each_way(
        &json!({ "kind": "newtype", "type": "string" }),
        &record(json!([["value", "string"]])),
    );
    assert_eq!(lines(&r, Severity::Breaking).len(), 5, "{r}");
    assert!(r.to_string().contains("type In: shape newtype -> record"));
    let r = each_way(
        &json!({ "kind": "newtype", "type": "u16" }),
        &json!({ "kind": "newtype", "type": "u32" }),
    );
    assert!(r
        .to_string()
        .contains("compatible type In: inner type widened: u16 -> u32"));
    let r = each_way(
        &json!({ "kind": "tuple", "items": ["f64", "f64"] }),
        &json!({ "kind": "tuple", "items": ["f64", "f64", "f64"] }),
    );
    assert!(r.to_string().contains("type Out: 2 items -> 3"));
}

#[test]
fn a_shape_gained_is_compatible_and_one_lost_breaks() {
    let t = record(json!([["a", "u32"]]));
    let r = diff(&abi(json!({})), &abi(json!({ "In": t, "Out": t })));
    assert!(!r.is_breaking(), "{r}");
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["In", "Out"]
            .map(|n| format!("type {n}: shape now described (clients typed it as any JSON)"))
    );
    let r = diff(&abi(json!({ "In": t, "Out": t })), &abi(json!({})));
    assert_eq!(lines(&r, Severity::Breaking).len(), 2, "{r}");
    assert!(r
        .to_string()
        .contains("type Out: shape no longer described"));
}

#[test]
fn types_no_caller_exchanges_are_not_compared() {
    let r = diff(
        &abi(json!({ "Hidden": record(json!([["a", "u32"]])), "Spare": record(json!([])) })),
        &abi(json!({ "Hidden": record(json!([["b", "u32"]])) })),
    );
    assert!(r.changes.is_empty(), "{r}");
}

#[test]
fn nested_types_take_the_direction_they_travel() {
    // `Out` holds `Inner`, which is read; `In` holds `Page<Arg>`, so `Page` and `Arg` are
    // sent.
    let types = |inner: Value, arg: Value| {
        json!({
            "Out": record(json!([["inner", "option<Inner>"]])),
            "Inner": inner,
            "In": record(json!([["page", "Page<Arg>"]])),
            "Page": { "kind": "record", "params": ["T"], "fields": [["items", "list<T>"]] },
            "Arg": arg,
        })
    };
    let old = types(record(json!([["a", "u32"]])), record(json!([["a", "u32"]])));
    let new = types(
        record(json!([["a", "u32"], ["b", "u32"]])),
        record(json!([["a", "u32"], ["b", "u32"]])),
    );
    let r = diff(&abi(old), &abi(new));
    assert_eq!(
        lines(&r, Severity::Breaking),
        ["type Arg: required field `b` added (u32): callers that leave it out fail"]
    );
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["type Inner: required field `b` added (u32)"]
    );
}

#[test]
fn generic_parameters() {
    let page = |params: Value, fields: Value| json!({ "Out": record(json!([["p", "Page<u32>"]])), "Page": { "kind": "record", "params": params, "fields": fields } });
    let old = page(json!(["T"]), json!([["items", "list<T>"]]));
    let r = diff(
        &abi(old.clone()),
        &abi(page(
            json!(["T", "U"]),
            json!([["items", "list<T>"], ["more", "U"]]),
        )),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        ["type Page: generic parameters <T> -> <T, U>"]
    );
    let r = diff(
        &abi(old.clone()),
        &abi(page(json!(["Item"]), json!([["items", "list<Item>"]]))),
    );
    assert!(!r.is_breaking(), "{r}");
    assert_eq!(
        lines(&r, Severity::Compatible),
        ["type Page: generic parameters renamed <T> -> <Item>"]
    );
    let r = diff(
        &abi(old),
        &abi(page(json!(["T"]), json!([["items", "option<T>"]]))),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        ["type Page: field `items` changed: list<T> -> option<T>: clients get values outside the old type"]
    );
}

#[test]
fn recursive_types_end() {
    let tree = |extra: Value| {
        json!({
            "Out": { "kind": "record", "fields": [["value", "u32"], ["children", "list<Out>"], ["other", "option<Node>"]] },
            "Node": { "kind": "enum", "variants": [{ "name": "Leaf" }, { "name": "Branch", "type": "Out" }, extra] },
        })
    };
    let r = diff(
        &abi(tree(json!({ "name": "Self", "type": "Node" }))),
        &abi(tree(json!({ "name": "Self", "type": "list<Node>" }))),
    );
    assert_eq!(
        lines(&r, Severity::Breaking),
        ["type Node: variant `Self` payload changed: Node -> list<Node>: clients get values outside the old type"]
    );
}
