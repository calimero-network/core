use serde_json::json;

use super::*;

fn abi(methods: Value) -> AppAbi {
    abi_with(
        methods,
        json!({}),
        json!({}),
        json!({ "fields": {}, "version": 1 }),
    )
}

fn abi_with(methods: Value, errors: Value, events: Value, state: Value) -> AppAbi {
    AppAbi::from_json(&json!({
        "abiVersion": 1,
        "world": "calimero:app@1.0.8",
        "methods": methods,
        "errors": errors,
        "events": events,
        "state": state,
    }))
    .unwrap()
}

fn call(params: Value, returns: Value) -> Value {
    json!({ "kind": "call", "params": params, "returns": returns })
}

fn breaking(r: &Report) -> Vec<String> {
    r.changes
        .iter()
        .filter(|c| c.severity == Severity::Breaking)
        .map(|c| format!("{}: {}", c.subject, c.message))
        .collect()
}

#[test]
fn the_same_abi_has_no_changes() {
    let a = abi(json!({ "set": call(json!([["key", "string"]]), Value::Null) }));
    let r = diff(&a, &a);
    assert!(r.changes.is_empty());
    assert_eq!(r.to_string(), "no changes\n");
}

#[test]
fn a_removed_method_breaks_and_a_rename_is_named() {
    let old = abi(json!({ "set": call(json!([["key", "string"]]), Value::Null) }));
    let new = abi(json!({ "put": call(json!([["key", "string"]]), Value::Null) }));
    let r = diff(&old, &new);
    assert_eq!(breaking(&r), ["method set: removed (renamed to put?)"]);
    assert!(r.is_breaking());
}

#[test]
fn a_timer_removed_is_compatible() {
    let old = abi(json!({ "tick": { "kind": "timer", "params": [], "every": "30s" } }));
    let new = abi(json!({}));
    assert!(!diff(&old, &new).is_breaking());
}

#[test]
fn params() {
    let old = abi(
        json!({ "m": call(json!([["a", "u32"], ["b", "string"], ["c", "u32"]]), Value::Null) }),
    );
    let new = abi(json!({ "m": call(json!([
        ["a", "u64"],            // number -> decimal string
        ["b", "option<string>"], // widened
        ["d", "string"],         // required, new
        ["e", "option<u32>"],    // optional, new
    ]), Value::Null) }));
    let r = diff(&old, &new);
    assert_eq!(
        breaking(&r),
        [
            "method m: param `a` changed: u32 -> u64",
            "method m: param `c` removed: callers that pass it are no longer heard",
            "method m: required param `d` added (string): callers that leave it out fail",
        ]
    );
    let all = r.to_string();
    assert!(all.contains("compatible method m: param `b` widened: string -> option<string>"));
    assert!(all.contains("compatible method m: optional param `e` added (option<u32>)"));
}

#[test]
fn integers_widen_within_their_json_form() {
    let t = |s: &str| Type::parse(s);
    assert!(widens(&t("u8"), &t("u32")));
    assert!(!widens(&t("u32"), &t("i64")));
    assert!(widens(&t("i32"), &t("f64")));
    assert!(!widens(&t("u64"), &t("i64")));
    assert!(widens(&t("i64"), &t("option<i64>")));
    assert!(!widens(&t("u32"), &t("u16")));
    assert!(widens(&t("list<u16>"), &t("list<u32>")));
    assert!(widens(&t("char"), &t("string")));
    // A JSON number and the SDK's decimal string are different forms.
    assert!(!widens(&t("u64"), &t("u64_number")));
    assert!(!widens(&t("u64_number"), &t("u64")));
    assert!(widens(&t("u32"), &t("u64_number")));
    assert!(widens(&t("u64_number"), &t("u128")));
    assert!(!widens(&t("u64_number"), &t("f64")));
    // An array of byte numbers is not base64url, and widens as a list.
    assert!(!widens(&t("bytes"), &t("byte_list")));
    assert!(!widens(&t("byte_list"), &t("bytes")));
    assert!(widens(&t("byte_list"), &t("list<u16>")));
}

#[test]
fn results_may_narrow_not_widen() {
    let old = abi(json!({
        "a": call(json!([]), json!("option<string>")),
        "b": call(json!([]), json!("string")),
        "c": call(json!([]), Value::Null),
        "d": call(json!([]), json!("u16")),
    }));
    let new = abi(json!({
        "a": call(json!([]), json!("string")),
        "b": call(json!([]), json!("option<string>")),
        "c": call(json!([]), json!("bool")),
        "d": call(json!([]), json!("u32")),
    }));
    assert_eq!(
        breaking(&diff(&old, &new)),
        [
            "method b: result changed: string -> option<string>",
            "method d: result changed: u16 -> u32",
        ]
    );
}

#[test]
fn kinds_and_flags() {
    let old = abi(json!({
        "a": { "kind": "call", "params": [] },
        "b": { "kind": "call", "params": [] },
        "c": { "kind": "view", "params": [], "public": true },
        "d": { "kind": "call", "params": [], "allowApps": ["x", "y"] },
        "e": { "kind": "call", "params": [], "confirm": true },
    }));
    let new = abi(json!({
        "a": { "kind": "view", "params": [] },
        "b": { "kind": "call", "params": [], "confirm": true },
        "c": { "kind": "view", "params": [] },
        "d": { "kind": "call", "params": [], "allowApps": ["x"] },
        "e": { "kind": "call", "params": [] },
    }));
    assert_eq!(
        breaking(&diff(&old, &new)),
        [
            "method a: kind call -> view",
            "method b: now needs a passkey (confirm): callers get 412 CONFIRM_REQUIRED",
            "method c: no longer public: callers who are not signed in are refused",
            "method d: no longer accepts xcalls from y",
        ]
    );
}

/// Watches of a view that is no longer subscribable end, and new ones are refused; a
/// new watch rate is the app's to set, and clients get it on their next frame.
#[test]
fn a_view_no_longer_subscribable_breaks_and_a_new_rate_does_not() {
    let old = abi(json!({
        "a": { "kind": "view", "params": [], "subscribable": true },
        "b": { "kind": "view", "params": [] },
        "c": { "kind": "view", "params": [], "subscribable": true, "watchIntervalMs": 250 },
    }));
    let new = abi(json!({
        "a": { "kind": "view", "params": [] },
        "b": { "kind": "view", "params": [], "subscribable": true },
        "c": { "kind": "view", "params": [], "subscribable": true, "watchIntervalMs": 2000 },
    }));
    let r = diff(&old, &new);
    assert_eq!(
        breaking(&r),
        ["method a: no longer subscribable: its watches end and new ones are refused"]
    );
    let all = r.to_string();
    assert!(
        all.contains("compatible method b: now subscribable"),
        "{all}"
    );
    assert!(
        all.contains("compatible method c: watch interval 250ms -> 2000ms"),
        "{all}"
    );
}

/// A stream replaces the JSON answer, so a flip either way breaks readers; a call that starts
/// taking a byte body breaks nobody, one that stops refuses the callers who send it.
#[test]
fn a_stream_answer_or_a_lost_byte_body_breaks() {
    let old = abi(json!({
        "a": { "kind": "view", "params": [] },
        "b": { "kind": "view", "params": [], "answersStream": true },
        "c": { "kind": "call", "params": [], "acceptsBody": true },
        "d": { "kind": "call", "params": [] },
    }));
    let new = abi(json!({
        "a": { "kind": "view", "params": [], "answersStream": true },
        "b": { "kind": "view", "params": [] },
        "c": { "kind": "call", "params": [] },
        "d": { "kind": "call", "params": [], "acceptsBody": true },
    }));
    let r = diff(&old, &new);
    assert_eq!(
        breaking(&r),
        [
            "method a: now answers a stream in place of its value",
            "method b: no longer answers a stream: callers read its value",
            "method c: no longer takes a byte body",
        ]
    );
    assert!(r
        .to_string()
        .contains("compatible method d: now takes a byte body"));
}

#[test]
fn errors_and_events() {
    let old = abi_with(
        json!({}),
        json!({ "NotFound": { "key": "string" }, "Gone": {} }),
        json!({ "Set": { "key": "string", "at": "u64" } }),
        json!({ "fields": {}, "version": 1 }),
    );
    let new = abi_with(
        json!({}),
        json!({ "NotFound": { "key": "string", "hint": "string" }, "Taken": {} }),
        json!({ "Set": { "key": "string", "at": "u64" } }),
        json!({ "fields": {}, "version": 1 }),
    );
    let r = diff(&old, &new);
    assert_eq!(
        breaking(&r),
        ["error Gone: removed: code that handles it, and clients generated with it, break"]
    );
    // u64 (string) -> u32 (number) is not a narrowing of the JSON form.
    let new_event = abi_with(
        json!({}),
        json!({ "NotFound": { "key": "string" }, "Gone": {} }),
        json!({ "Set": { "key": "string", "at": "u32" } }),
        json!({ "fields": {}, "version": 1 }),
    );
    assert_eq!(
        breaking(&diff(&old, &new_event)),
        ["event Set: field `at` changed: u64 -> u32"]
    );
}

#[test]
fn state_without_a_version_bump_is_an_error() {
    let state = |fields: Value, version: u64| {
        abi_with(
            json!({}),
            json!({}),
            json!({}),
            json!({ "fields": fields, "version": version }),
        )
    };
    let old = state(json!({ "items": "table", "count": "counter" }), 3);

    let r = diff(
        &old,
        &state(json!({ "items": "unorderedMap", "count": "counter" }), 3),
    );
    assert!(r
        .state_error
        .as_deref()
        .is_some_and(|e| e.contains("`items` changed from table to unorderedMap")
            && e.contains("version = 4")));

    let r = diff(&old, &state(json!({ "count": "counter" }), 4));
    assert_eq!(r.state_error, None);
    assert!(r.to_string().contains("state: version 3 -> 4"));

    let r = diff(
        &old,
        &state(
            json!({ "items": "table", "count": "counter", "more": "cell" }),
            3,
        ),
    );
    assert_eq!(r.state_error, None);
    assert!(!r.is_breaking());

    let r = diff(
        &old,
        &state(json!({ "items": "table", "count": "counter" }), 5),
    );
    assert_eq!(
        breaking(&r),
        ["state: version 3 -> 5: the node upgrades one state version at a time"]
    );
    let r = diff(
        &old,
        &state(json!({ "items": "table", "count": "counter" }), 2),
    );
    assert_eq!(
        breaking(&r),
        ["state: version 3 -> 2: the node refuses a downgrade"]
    );
}

#[test]
fn world_patch_is_compatible_minor_breaks() {
    let mut a = abi(json!({}));
    let mut b = a.clone();
    b.world = Some("calimero:app@1.0.8".into());
    assert!(!diff(&a, &b).is_breaking());
    a.world = Some("calimero:app@0.8.0".into());
    assert!(diff(&b, &a).is_breaking());
}
