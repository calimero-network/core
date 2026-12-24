//! The `app` macros end to end: the sample guest built into a component, its embedded ABI
//! read by the host, and its generated `handle` run on the wasmtime engine.

#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use calimero_app_build::{build_in_repo_cache, Built};
use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_app_host::{
    Abi, Budget, Caller, ComputeCaps, ComputeCtx, Directory, Engine, HostCore, Invocation,
    InvocationKind, MethodKind, OrgRole, Outcome, Prepared, Status, TimerCtx,
};
use serde_json::{json, Value};

const ENTRY_TS_MS: u64 = 1_700_000_000_000;

fn built() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guests/sample");
        build_in_repo_cache(&dir)
            .unwrap_or_else(|e| panic!("build sample: {e}"))
            .app
    })
}

fn built_compute() -> &'static Built {
    static BUILT: OnceLock<Built> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guests/sample");
        build_in_repo_cache(&dir)
            .unwrap_or_else(|e| panic!("build sample compute: {e}"))
            .compute
            .expect("the sample declares compute methods")
    })
}

struct Dir;

impl Directory for Dir {
    fn org(&self) -> Option<String> {
        Some("acme".to_owned())
    }
    fn app_owner(&self) -> String {
        "owner".to_owned()
    }
    fn org_role(&self, account: &str) -> Option<OrgRole> {
        (account == "alice").then_some(OrgRole::Member)
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        false
    }
    fn team_exists(&self, _team: &str) -> bool {
        false
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        Vec::new()
    }
}

/// The sample app on a fresh engine, with state kept across invocations.
struct App {
    engine: WasmtimeEngine,
    prepared: Prepared,
    state: BTreeMap<Vec<u8>, Vec<u8>>,
    seq: u64,
    budget: Budget,
    _cache: tempfile::TempDir,
}

impl App {
    fn new() -> Self {
        let cache = tempfile::tempdir().expect("tempdir");
        let engine = WasmtimeEngine::new(cache.path().to_path_buf(), &[1; 32]).expect("engine");
        let prepared = engine
            .prepare("sample-hash", &built().component)
            .unwrap_or_else(|e| panic!("prepare sample: {e}"));
        Self {
            engine,
            prepared,
            state: BTreeMap::new(),
            seq: 0,
            budget: Budget::call(),
            _cache: cache,
        }
    }

    fn run(
        &mut self,
        kind: InvocationKind,
        caller: Caller,
        method: &str,
        args: &[u8],
        timer: Option<TimerCtx>,
    ) -> Outcome {
        self.seq += 1;
        let inv = Invocation {
            kind,
            method: method.to_owned(),
            args: args.to_vec(),
            caller,
            entry_ts_ms: ENTRY_TS_MS,
            id_term: 1,
            id_seq: self.seq,
            seed: [7; 32],
            timer,
            compute: None,
        };
        let host = HostCore::new(
            "app-1",
            Arc::new(self.state.clone()),
            self.seq,
            inv,
            Arc::new(Dir),
        )
        .expect("valid invocation");
        let out = self.engine.invoke(&self.prepared, host, self.budget);
        if out.status == Status::Ok {
            for w in &out.diff {
                match &w.value {
                    Some(v) => self.state.insert(w.key.clone(), v.clone()),
                    None => self.state.remove(&w.key),
                };
            }
        }
        out
    }

    fn call(&mut self, method: &str, args: &[u8]) -> Outcome {
        let alice = Caller::Account("alice".to_owned());
        self.run(InvocationKind::Call, alice, method, args, None)
    }

    fn view(&mut self, method: &str, args: &[u8]) -> Outcome {
        let alice = Caller::Account("alice".to_owned());
        self.run(InvocationKind::View, alice, method, args, None)
    }
}

fn ok_json(out: &Outcome) -> Value {
    assert_eq!(out.status, Status::Ok, "{:?}", out.logs);
    serde_json::from_slice(&out.result).expect("result is JSON")
}

fn app_error(out: &Outcome) -> (String, String) {
    match &out.status {
        Status::AppError { code, message } => (code.clone(), message.clone()),
        other => panic!("expected an AppError, got {other:?} ({:?})", out.logs),
    }
}

fn args(v: Value) -> Vec<u8> {
    serde_json::to_vec(&v).unwrap()
}

#[test]
fn abi_lists_every_method_with_its_attributes() {
    let abi_json = built().abi.clone().expect("component carries an ABI");
    let abi = Abi::from_json(&abi_json).expect("host reads the ABI");

    let m = |name: &str| {
        abi.methods
            .get(name)
            .unwrap_or_else(|| panic!("{name} missing from {abi_json}"))
    };
    assert_eq!(m("book").kind, MethodKind::Call);
    assert_eq!(m("availability").kind, MethodKind::View);
    assert_eq!(m("init").kind, MethodKind::Init);
    assert!(m("adminRelease").confirm);
    assert_eq!(m("releaseNoShows").kind, MethodKind::Timer);
    assert_eq!(m("releaseNoShows").every, Some(Duration::from_secs(60)));
    assert!(m("releaseNoShows").allow_system);
    assert!(m("roomCount").public);
    assert_eq!(
        m("checksum").kind,
        MethodKind::Compute(ComputeCaps {
            fuel: 5_000_000_000,
            memory_mib: 512,
            wall_secs: 60,
            result: "onChecksum".to_owned()
        })
    );
    assert!(m("onChecksum").compute_result && m("onChecksum").allow_system);
    assert!(!m("checksum").compute_result);
    assert!(m("hasBody").accepts_body && !m("book").accepts_body);
    assert!(m("roomFile").public_view);
    assert_eq!(abi_json["methods"]["roomFile"]["answersStream"], true);
    assert!(abi_json["methods"]["roomCount"]["answersStream"].is_null());
    assert!(!m("book").public && !m("book").confirm && !m("book").allow_system);
    assert!(
        !abi.methods.contains_key("slotTaken"),
        "private helpers stay out"
    );

    assert_eq!(abi_json["abiVersion"], 1);
    assert_eq!(abi_json["world"], "calimero:app@1.1.0");
    assert_eq!(
        abi_json["state"],
        json!({
            "fields": {
                "blobs": "table",
                "bookings": "table",
                "nextId": "counter",
                "outcomes": "unorderedMap",
                "titles": "unorderedMap",
            },
            "version": 3,
        })
    );
    assert_eq!(
        abi_json["methods"]["book"]["params"],
        json!([["roomId", "string"], ["start", "u64"], ["title", "string"]])
    );
    assert_eq!(abi_json["methods"]["book"]["returns"], "string");
    assert_eq!(abi_json["methods"]["adminRelease"]["returns"], Value::Null);
    assert_eq!(abi_json["methods"]["releaseNoShows"]["every"], "1m");
    assert_eq!(
        abi_json["methods"]["adminRelease"]["doc"],
        "Removes a booking; needs a fresh passkey confirmation."
    );
    assert_eq!(
        abi_json["methods"]["init"]["doc"],
        "Sets up the org's rooms; `welcome` is the greeting and `opens_at` the first bookable\ntime. Both are optional."
    );
    assert_eq!(
        abi_json["errors"],
        json!({ "NotFound": {}, "Taken": { "start": "u64" }, "Invalid": { "reason": "string" } })
    );
    assert_eq!(
        abi_json["events"],
        json!({
            "Booked": { "id": "string", "roomId": "string", "start": "u64" },
            "Released": { "id": "string" },
            "Stored": { "id": "string", "data": "bytes" },
        })
    );
}

#[test]
fn abi_types_carry_the_shapes_methods_answer_and_the_json_matches() {
    let abi_json = built().abi.clone().expect("component carries an ABI");
    assert_eq!(
        abi_json["types"],
        json!({
            "Blob": { "kind": "record", "fields": [["id", "string"], ["data", "bytes"]] },
            "BlobRef": { "kind": "newtype", "type": "string" },
            "Booking": {
                "kind": "record",
                "fields": [
                    ["id", "string"],
                    ["roomId", "string"],
                    ["start", "u64"],
                    ["title", "string"],
                    ["checkedIn", "bool"],
                ],
            },
            "ComputeOutcome": {
                "kind": "record",
                "fields": [
                    ["run", "RunId"],
                    ["method", "string"],
                    ["attempt", "u32"],
                    ["status", "ComputeStatus"],
                    ["reason", "option<string>"],
                    ["result", "option<string>"],
                    ["outputs", "list<ComputeOutput>"],
                    ["usage", "ComputeUsage"],
                ],
            },
            "ComputeOutput": {
                "kind": "record",
                "fields": [["id", "BlobRef"], ["size", "u64"], ["sha256", "string"]],
            },
            "ComputeStatus": {
                "kind": "enum",
                "variants": [{ "name": "done" }, { "name": "failed" }, { "name": "cancelled" }],
            },
            "ComputeUsage": {
                "kind": "record",
                "fields": [["cpuSeconds", "f64"], ["gibSeconds", "f64"], ["fuel", "u64"]],
            },
            "RunId": { "kind": "newtype", "type": "string" },
            "JobDelivery": {
                "kind": "record",
                "fields": [
                    ["job", "string"],
                    ["index", "u32"],
                    ["name", "string"],
                    ["submitter", "string"],
                    ["via", "option<string>"],
                    ["end", "option<JobEnd>", { "optional": true }],
                ],
            },
            "JobEnd": {
                "kind": "record",
                "fields": [
                    ["state", "string"],
                    ["reason", "option<string>"],
                    ["delivered", "u32"],
                    ["dropped", "u32"],
                    ["droppedCodes", "list<string>"],
                ],
            },
            "Meter": { "kind": "record", "fields": [["readings", "list<Reading>"]] },
            "Reading": {
                "kind": "record",
                "fields": [["total", "u64"], ["delta", "option<i64>", { "optional": true }]],
            },
            "Listing": {
                "kind": "record",
                "params": ["T"],
                "fields": [["items", "list<T>"], ["nextCursor", "option<string>"]],
            },
            "Tally": {
                "kind": "record",
                "fields": [
                    ["total", "u64_number"],
                    ["shots", "byte_list"],
                    ["note", "option<string>", { "optional": true }],
                ],
            },
            "Slot": {
                "kind": "enum",
                "tag": "state",
                "variants": [
                    { "name": "free" },
                    { "name": "held", "fields": [["booking", "Booking"]] },
                ],
            },
        })
    );
    assert_eq!(abi_json["methods"]["slot"]["returns"], "Listing<Slot>");

    // What the method answers is what the shapes say.
    let mut app = App::new();
    let id = ok_json(&app.call(
        "book",
        &args(json!({ "roomId": "r1", "start": "7", "title": "standup" })),
    ));
    assert_eq!(
        ok_json(&app.view("slot", &args(json!({ "id": id })))),
        json!({
            "items": [{
                "state": "held",
                "booking": {
                    "id": id,
                    "roomId": "r1",
                    "start": "7",
                    "title": "standup",
                    "checkedIn": false,
                },
            }],
            "nextCursor": null,
        })
    );
    assert_eq!(
        ok_json(&app.view("slot", &args(json!({ "id": "none" })))),
        json!({ "items": [{ "state": "free" }], "nextCursor": null })
    );
}

#[test]
fn plain_serde_types_travel_as_their_abi_says() {
    let abi_json = built().abi.clone().expect("component carries an ABI");
    assert_eq!(
        abi_json["methods"]["echoTally"]["params"],
        json!([["tally", "Tally"]])
    );
    // `u64_number`: a JSON number past 2^53; `byte_list`: an array of numbers; `note`
    // (`default`) left out.
    let mut app = App::new();
    assert_eq!(
        ok_json(&app.view(
            "echoTally",
            &args(json!({ "tally": { "total": 9_007_199_254_740_993_u64, "shots": [0, 255] } })),
        )),
        json!({ "total": 9_007_199_254_740_993_u64, "shots": [0, 255], "note": null })
    );
}

#[test]
fn nested_wrapped_integers_round_trip_as_decimal_strings_past_2_pow_53() {
    let abi_json = built().abi.clone().expect("component carries an ABI");
    assert_eq!(abi_json["methods"]["echoMeter"]["returns"], json!("Meter"));
    // 2^53 + 1 and i64::MIN: a JSON number would round the first; the string is exact.
    let meter = json!({ "readings": [
        { "total": "9007199254740993", "delta": "-9223372036854775808" },
        { "total": "18446744073709551615", "delta": null },
    ] });
    let mut app = App::new();
    assert_eq!(
        ok_json(&app.view("echoMeter", &args(json!({ "meter": meter.clone() })))),
        meter
    );
    // A number where the ABI says a decimal string is refused, not rounded.
    let (code, message) = app_error(&app.view(
        "echoMeter",
        &args(json!({ "meter": { "readings": [{ "total": 9_007_199_254_740_993_u64 }] } })),
    ));
    assert_eq!(code, "BadArgs");
    assert!(message.contains("meter.readings[0].total"), "{message}");
    assert!(message.contains("decimal string"), "{message}");
}

#[test]
fn unknown_method_is_an_app_error() {
    let mut app = App::new();
    let out = app.call("noSuchMethod", b"{}");
    assert_eq!(app_error(&out).0, "UnknownMethod");
    // The Rust name is not the ABI name.
    let out = app.call("admin_release", b"{}");
    assert_eq!(app_error(&out).0, "UnknownMethod");
}

#[test]
fn malformed_args_is_an_app_error() {
    let mut app = App::new();
    assert_eq!(app_error(&app.call("book", b"{")).0, "BadArgs");
    assert_eq!(app_error(&app.call("book", b"[1]")).0, "BadArgs");
    let missing = args(json!({ "roomId": "r1", "title": "t" }));
    assert_eq!(app_error(&app.call("book", &missing)).0, "BadArgs");
    let snake = args(json!({ "room_id": "r1", "start": "1", "title": "t" }));
    assert_eq!(app_error(&app.call("book", &snake)).0, "BadArgs");
}

#[test]
fn u64_args_are_decimal_strings() {
    let mut app = App::new();
    let out = app.view("echoStart", br#"{"start": "18446744073709551615"}"#);
    assert_eq!(ok_json(&out), json!("18446744073709551615"));
    let out = app.view("echoStart", br#"{"start": 1}"#);
    let (code, fields) = app_error(&out);
    assert_eq!(code, "BadArgs");
    assert_eq!(
        serde_json::from_str::<Value>(&fields).unwrap(),
        json!({
            "message": "start: invalid type: integer `1`, expected a u64 as a decimal string",
            "param": "start",
        })
    );
    let out = app.view("echoStart", br#"{"start": "1", "label": "x"}"#);
    assert_eq!(ok_json(&out), json!("1"));
}

#[test]
fn declared_error_carries_fields() {
    let mut app = App::new();
    let book = args(json!({ "roomId": "r1", "start": "7", "title": "standup" }));
    let id = ok_json(&app.call("book", &book));
    assert!(id.is_string(), "{id}");
    let out = app.call("book", &book);
    assert_eq!(
        app_error(&out),
        ("Taken".to_owned(), r#"{"start":"7"}"#.to_owned())
    );
    let empty = args(json!({ "roomId": "r1", "start": "8", "title": "" }));
    assert_eq!(
        app_error(&app.call("book", &empty)),
        (
            "Invalid".to_owned(),
            r#"{"reason":"empty title"}"#.to_owned()
        )
    );
    let out = app.call("adminRelease", &args(json!({ "id": "nope" })));
    assert_eq!(app_error(&out), ("NotFound".to_owned(), "{}".to_owned()));
}

#[test]
fn a_call_method_is_not_a_view() {
    let mut app = App::new();
    let book = args(json!({ "roomId": "r1", "start": "7", "title": "t" }));
    assert_eq!(app_error(&app.view("book", &book)).0, "NotAView");
    // A view may be invoked as a call.
    let free = args(json!({ "roomId": "r1", "start": "7" }));
    assert_eq!(ok_json(&app.call("availability", &free)), json!(true));
}

#[test]
fn events_and_records_use_camel_case_and_decimal_u64() {
    let mut app = App::new();
    let book = args(json!({ "roomId": "r1", "start": "42", "title": "t" }));
    let out = app.call("book", &book);
    let id = ok_json(&out);
    assert_eq!(out.events.len(), 1);
    assert_eq!(out.events[0].name, "Booked");
    let data: Value = serde_json::from_slice(&out.events[0].data).unwrap();
    assert_eq!(data, json!({ "id": id, "roomId": "r1", "start": "42" }));

    let rec = ok_json(&app.view("booking", &args(json!({ "id": id }))));
    assert_eq!(
        rec,
        json!({ "id": id, "roomId": "r1", "start": "42", "title": "t", "checkedIn": false })
    );
    let count = app.view("roomCount", &args(json!({ "roomId": "r1" })));
    assert_eq!(ok_json(&count), json!("1"));
    let free = args(json!({ "roomId": "r1", "start": "42" }));
    assert_eq!(ok_json(&app.view("availability", &free)), json!(false));
}

#[test]
fn callers_follow_d13() {
    let mut app = App::new();
    // A method without `allow(system)` refuses System.
    let out = app.run(InvocationKind::Call, Caller::System, "bump", b"{}", None);
    assert_eq!(app_error(&out).0, "Forbidden");
    // Public callers reach only public methods.
    let out = app.run(
        InvocationKind::View,
        Caller::Public,
        "availability",
        &args(json!({ "roomId": "r", "start": "1" })),
        None,
    );
    assert_eq!(app_error(&out).0, "LoginRequired");
    let out = app.run(
        InvocationKind::View,
        Caller::Public,
        "roomCount",
        &args(json!({ "roomId": "r" })),
        None,
    );
    assert_eq!(ok_json(&out), json!("0"));
    // Another app is refused by default.
    let out = app.run(
        InvocationKind::Call,
        Caller::App("com.x".into()),
        "bump",
        b"{}",
        None,
    );
    assert_eq!(app_error(&out).0, "Forbidden");
    // init runs as the owner.
    let owner = Caller::Account("owner".into());
    let out = app.run(InvocationKind::Init, owner, "init", b"{}", None);
    assert_eq!(ok_json(&out), Value::Null);
    // A timer method is not callable as a call, and init only as init.
    assert_eq!(app_error(&app.call("releaseNoShows", b"{}")).0, "WrongKind");
    assert_eq!(app_error(&app.call("init", b"{}")).0, "WrongKind");
}

/// A `#[app::job_delivery]` method runs only as the system's call, the node's delivery, with the
/// delivery as its one parameter; the app refuses every other invocation of it.
#[test]
fn a_job_delivery_method_runs_only_as_the_systems_call() {
    let abi = Abi::from_json(&built().abi.clone().unwrap()).unwrap();
    assert!(abi.methods["onDelivered"].job_delivery);
    let mut app = App::new();
    let delivery = args(json!({
        "job": "j1", "index": 0, "name": "out.txt", "submitter": "alice", "via": null,
    }));
    let out = app.run(
        InvocationKind::Call,
        Caller::System,
        "onDelivered",
        &delivery,
        None,
    );
    assert_eq!(ok_json(&out), json!(0));
    for (kind, caller, code) in [
        (
            InvocationKind::Call,
            Caller::Account("alice".into()),
            "WrongKind",
        ),
        (
            InvocationKind::Call,
            Caller::App("com.x".into()),
            "WrongKind",
        ),
        (InvocationKind::Call, Caller::Public, "WrongKind"),
        (InvocationKind::XcallDeliver, Caller::System, "WrongKind"),
        (
            InvocationKind::XcallDeliver,
            Caller::App("com.x".into()),
            "WrongKind",
        ),
        (InvocationKind::Timer, Caller::System, "WrongKind"),
        (InvocationKind::View, Caller::System, "NotAView"),
    ] {
        let slot = (kind == InvocationKind::Timer).then_some(TimerCtx {
            scheduled_ms: ENTRY_TS_MS,
            previous_ms: None,
        });
        let out = app.run(kind, caller.clone(), "onDelivered", &delivery, slot);
        assert_eq!(app_error(&out).0, code, "{kind:?} {caller:?}");
    }
}

/// `init` takes arguments by name, like a call: what the node passes from `POST /apps`
/// `initArgs` (`meroctl instance create --params`) reaches it, the ABI lists its parameters, and
/// bad arguments fail it with `BadArgs`.
#[test]
fn init_takes_arguments_like_a_call() {
    let abi_json = built().abi.clone().expect("component carries an ABI");
    assert_eq!(
        abi_json["methods"]["init"]["params"],
        json!([["welcome", "option<string>"], ["opensAt", "option<u64>"]]),
        "{abi_json}"
    );
    let owner = || Caller::Account("owner".into());
    let title =
        |app: &mut App, key: &str| ok_json(&app.view("title", &args(json!({ "key": key }))));

    // Delivered, by camelCase name, a `u64` as a decimal string.
    let mut app = App::new();
    let init = args(json!({ "welcome": "hello", "opensAt": "1700" }));
    let out = app.run(InvocationKind::Init, owner(), "init", &init, None);
    assert_eq!(ok_json(&out), Value::Null);
    assert_eq!(title(&mut app, "welcome"), json!("hello"));
    assert_eq!(title(&mut app, "opensAt"), json!("1700"));

    // No arguments (the node sends none when `initArgs` is absent): optional params are `None`.
    let mut app = App::new();
    let out = app.run(InvocationKind::Init, owner(), "init", b"", None);
    assert_eq!(ok_json(&out), Value::Null);
    assert_eq!(title(&mut app, "welcome"), Value::Null);

    // Wrong type, unknown name, not an object: `BadArgs`, and nothing is written.
    for (bad, says) in [
        (json!({ "welcome": 5 }), "invalid type"),
        (json!({ "opensAt": 1700 }), "invalid type: integer"),
        (json!({ "welcom": "x" }), "unknown field `welcom`"),
        (json!("hello"), "arguments are a JSON object"),
    ] {
        let mut app = App::new();
        let out = app.run(
            InvocationKind::Init,
            owner(),
            "init",
            &args(bad.clone()),
            None,
        );
        let (code, message) = app_error(&out);
        assert_eq!(code, "BadArgs", "{bad}");
        assert!(message.contains(says), "{bad}: {message}");
        assert!(out.diff.is_empty(), "{bad}: a failed init writes nothing");
    }
}

#[test]
fn timer_sees_its_tick() {
    let mut app = App::new();
    let book = args(json!({ "roomId": "r1", "start": "100", "title": "t" }));
    ok_json(&app.call("book", &book));
    let tick = TimerCtx {
        scheduled_ms: 500,
        previous_ms: Some(440),
    };
    let out = app.run(
        InvocationKind::Timer,
        Caller::System,
        "releaseNoShows",
        b"",
        Some(tick),
    );
    assert_eq!(ok_json(&out), json!("500"));
    let free = args(json!({ "roomId": "r1", "start": "100" }));
    assert_eq!(ok_json(&app.view("availability", &free)), json!(true));
    let count = app.view("roomCount", &args(json!({ "roomId": "r1" })));
    assert_eq!(ok_json(&count), json!("0"));
}

#[test]
fn unit_and_counter_results() {
    let mut app = App::new();
    assert_eq!(ok_json(&app.call("bump", b"")), json!("1"));
    assert_eq!(ok_json(&app.call("bump", b"{}")), json!("2"));
}

/// The raw `calimero:abi` text of the built component.
fn raw_abi() -> &'static str {
    let bytes = &built().component;
    let needle = br#"{"abiVersion""#;
    let start = bytes
        .windows(needle.len())
        .position(|w| w == needle)
        .expect("ABI in the component");
    let mut stream =
        serde_json::Deserializer::from_slice(&bytes[start..]).into_iter::<serde::de::IgnoredAny>();
    let _ = stream.next().expect("one JSON value").expect("valid JSON");
    std::str::from_utf8(&bytes[start..start + stream.byte_offset()]).unwrap()
}

/// `v` with every object's keys in sorted order, compact.
fn sorted(v: &Value) -> String {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<_> = map.keys().collect();
            keys.sort();
            let parts: Vec<String> = keys
                .into_iter()
                .map(|k| format!("{}:{}", Value::String(k.clone()), sorted(&map[k])))
                .collect();
            format!("{{{}}}", parts.join(","))
        }
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(sorted).collect();
            format!("[{}]", parts.join(","))
        }
        other => other.to_string(),
    }
}

#[test]
fn abi_bytes_have_sorted_keys() {
    let raw = raw_abi();
    let parsed: Value = serde_json::from_str(raw).unwrap();
    assert_eq!(raw, sorted(&parsed));
}

#[test]
fn every_implies_allow_system() {
    let abi = Abi::from_json(built().abi.as_ref().unwrap()).unwrap();
    assert!(abi.methods["heartbeat"].allow_system);
    let mut app = App::new();
    let tick = TimerCtx {
        scheduled_ms: 30_000,
        previous_ms: None,
    };
    let out = app.run(
        InvocationKind::Timer,
        Caller::System,
        "heartbeat",
        b"",
        Some(tick),
    );
    assert_eq!(ok_json(&out), Value::Null);
}

#[test]
fn bytes_are_base64url_in_json_and_cbor_bytes_in_storage() {
    let abi = built().abi.clone().unwrap();
    assert_eq!(
        abi["methods"]["putBlob"]["params"],
        json!([["id", "string"], ["data", "bytes"]])
    );
    assert_eq!(
        abi["events"]["Stored"],
        json!({ "id": "string", "data": "bytes" })
    );

    let mut app = App::new();
    let out = app.view("echoBytes", br#"{"data": "AQL_", "extra": "AA"}"#);
    assert_eq!(ok_json(&out), json!("AQL_"));
    for bad in [
        &br#"{"data": "!!"}"#[..],
        br#"{"data": [1, 2]}"#,
        br#"{"data": "AQL_", "extra": "A"}"#,
    ] {
        assert_eq!(app_error(&app.view("echoBytes", bad)).0, "BadArgs");
    }

    let out = app.call("putBlob", br#"{"id": "b1", "data": "AQL_"}"#);
    assert_eq!(ok_json(&out), Value::Null);
    let data: Value = serde_json::from_slice(&out.events[0].data).unwrap();
    assert_eq!(data, json!({ "id": "b1", "data": "AQL_" }));
    // The record: {"id": "b1", "data": h'0102ff'}, keys in encoded-byte order.
    let cbor: &[u8] = &[
        0xa2, 0x62, b'i', b'd', 0x62, b'b', b'1', 0x64, b'd', b'a', b't', b'a', 0x43, 0x01, 0x02,
        0xff,
    ];
    assert!(
        out.diff.iter().any(|w| w.value.as_deref() == Some(cbor)),
        "{:?}",
        out.diff
    );
    let rec = ok_json(&app.view("blob", br#"{"id": "b1"}"#));
    assert_eq!(rec, json!({ "id": "b1", "data": "AQL_" }));
}

#[test]
fn wide_integers_refuse_leading_zeros_and_plus() {
    let mut app = App::new();
    for bad in ["01", "+1", "-0", " 1", ""] {
        let args = args(json!({ "start": bad }));
        assert_eq!(
            app_error(&app.view("echoStart", &args)).0,
            "BadArgs",
            "{bad:?}"
        );
    }
    let out = app.view("echoStart", br#"{"start": "0"}"#);
    assert_eq!(ok_json(&out), json!("0"));
}

/// Runs `method` as a compute run of the sample's compute component on a compute engine.
fn compute_run(kind: InvocationKind, caller: Caller, method: &str, args: &[u8]) -> Outcome {
    let engine = WasmtimeEngine::for_compute().expect("compute engine");
    let prepared = engine
        .prepare("sample-compute-hash", &built_compute().component)
        .unwrap_or_else(|e| panic!("prepare sample compute: {e}"));
    let inv = Invocation {
        kind,
        method: method.to_owned(),
        args: args.to_vec(),
        caller,
        entry_ts_ms: ENTRY_TS_MS,
        id_term: 0,
        id_seq: 0,
        seed: [7; 32],
        timer: None,
        compute: (kind == InvocationKind::Action).then(|| ComputeCtx {
            run_id: "run-9".to_owned(),
            owner: "owner".to_owned(),
            inputs: vec!["a".repeat(64), "b".repeat(64)],
        }),
    };
    let state: BTreeMap<Vec<u8>, Vec<u8>> = BTreeMap::new();
    let host = HostCore::new("app-1", Arc::new(state), 0, inv, Arc::new(Dir)).expect("valid");
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    let host = host.with_progress(Arc::new(move |p, s| {
        sink.lock().unwrap().push((p, s.to_owned()));
    }));
    let budget = Budget {
        fuel: 5_000_000_000,
        wall_clock: Duration::from_secs(60),
        memory_pages: 1_024,
    };
    let out = engine.invoke(&prepared, host, budget);
    if out.status == Status::Ok {
        assert_eq!(*seen.lock().unwrap(), vec![(50, "halfway".to_owned())]);
    }
    out
}

#[test]
fn a_compute_method_runs_as_an_action_whatever_the_caller() {
    let public = compute_run(
        InvocationKind::Action,
        Caller::Public,
        "checksum",
        br#"{"rounds":3}"#,
    );
    assert_eq!(ok_json(&public), json!("run-9:2:3"));
    let system = compute_run(
        InvocationKind::Action,
        Caller::System,
        "checksum",
        br#"{"rounds":3}"#,
    );
    assert_eq!(ok_json(&system), json!("run-9:2:3"));

    let other = compute_run(InvocationKind::Action, Caller::System, "bump", b"{}");
    assert_eq!(app_error(&other).0, "UnknownMethod");
}

#[test]
fn a_compute_method_asking_a_host_call_its_world_lacks_traps() {
    let compute = built_compute();
    assert!(compute
        .imports
        .iter()
        .all(|i| !i.starts_with("calimero:app/context")));
    let out = compute_run(InvocationKind::Action, Caller::System, "peek", b"{}");
    assert!(
        matches!(out.status, Status::Trap { .. }),
        "{:?}",
        out.status
    );
}

#[test]
fn the_app_component_leaves_compute_methods_to_the_compute_component() {
    let mut app = App::new();
    let call = app.call("checksum", br#"{"rounds":3}"#);
    assert_eq!(app_error(&call).0, "UnknownMethod");
    let view = app.view("checksum", br#"{"rounds":3}"#);
    assert_eq!(app_error(&view).0, "UnknownMethod");
    let abi = Abi::from_json(built().abi.as_ref().unwrap()).unwrap();
    assert!(matches!(
        abi.methods["checksum"].kind,
        MethodKind::Compute(_)
    ));

    let compute = Abi::from_json(built_compute().abi.as_ref().unwrap()).unwrap();
    assert_eq!(
        compute.methods.keys().collect::<Vec<_>>(),
        ["checksum", "peek"],
        "the compute ABI lists compute methods only"
    );
}

#[test]
fn random_bytes_past_the_hosts_per_call_limit_are_asked_in_pieces() {
    let mut app = App::new();
    // Megabytes of guest work outlast the default deadline on a loaded runner.
    app.budget.wall_clock = Duration::from_secs(30);
    let out = app.call("rollLen", br#"{"len": "3145733"}"#);
    assert_eq!(ok_json(&out), json!("3145733"));
}
