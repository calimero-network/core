//! The test harness on the sample guest: the real component on the real engine.

#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use calimero_app_build::build_in_repo_cache;
use calimero_sdk::testing::{run_scenario, Failure, Org, TestApp};
use calimero_sdk::BlobRef;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

fn app_code(r: Result<Value, Failure>) -> String {
    match r {
        Err(Failure::App { code, .. }) => code,
        other => panic!("expected an app failure, got {other:?}"),
    }
}

const T0: u64 = 1_700_000_000_000;

/// `name` in the test binary's scratch dir (`CARGO_TARGET_TMPDIR`), made if it is missing.
fn tmp_file(name: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"));
    std::fs::create_dir_all(&dir).expect("the scratch dir");
    dir.join(name)
}

fn component() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guests/sample");
        build_in_repo_cache(&dir)
            .unwrap_or_else(|e| panic!("build sample: {e}"))
            .app
            .component
    })
}

fn app() -> TestApp {
    TestApp::new(component(), Org::new().admins(["ada"]).members(["bob"]), T0)
}

fn book(t: &mut TestApp, who: &str, start: &str) -> Result<Value, Failure> {
    t.as_(who).call(
        "book",
        json!({ "roomId": "r1", "start": start, "title": "t" }),
    )
}

#[test]
fn harness_runs_the_real_component() {
    let mut t = app();
    let id = book(&mut t, "bob", "10").expect("book");
    assert!(id.is_string());
    let free = t
        .as_("bob")
        .view("availability", json!({ "roomId": "r1", "start": "10" }));
    assert_eq!(free, Ok(json!(false)));
    let err = book(&mut t, "bob", "10").unwrap_err();
    assert_eq!(
        err,
        Failure::App {
            code: "Taken".into(),
            fields: json!({ "start": "10" })
        }
    );
    assert!(t.last_usage().fuel > 0);
    assert_eq!(
        t.as_("bob").view("roomCount", json!({ "roomId": "r1" })),
        Ok(json!("1"))
    );
}

#[test]
fn files_made_in_calls_are_kept_after_they_commit_and_a_view_cannot_read_them() {
    let mut t = app();
    let id = t
        .as_("bob")
        .call("saveFile", json!({ "data": "aGVsbG8" }))
        .unwrap();
    let id: BlobRef = serde_json::from_value(id).unwrap();
    assert_eq!(t.file(&id), Some(b"hello".to_vec()));
    // Only a compute run opens a sealed file.
    let read = t.as_("bob").view("fileLen", json!({ "id": id }));
    assert!(matches!(read, Err(Failure::Trap(_))), "{read:?}");

    let seeded = t.add_file(b"seeded bytes");
    assert_eq!(t.file(&seeded), Some(b"seeded bytes".to_vec()));
}

#[test]
fn a_file_answers_who_uploaded_it_and_a_call_made_file_answers_none() {
    let mut t = app();
    let theirs = t.add_file_by(b"theirs", "bob");
    let made: BlobRef = serde_json::from_value(
        t.as_("bob")
            .call("saveFile", json!({ "data": "aGVsbG8" }))
            .unwrap(),
    )
    .unwrap();
    let ask = |t: &mut TestApp, id: &BlobRef| t.as_("bob").view("uploaderOf", json!({ "id": id }));
    assert_eq!(ask(&mut t, &theirs), Ok(json!("bob")));
    assert_eq!(ask(&mut t, &made), Ok(Value::Null));
    let unknown = BlobRef::from_sha256([7; 32]);
    assert_eq!(ask(&mut t, &unknown), Ok(Value::Null));
}

/// An export grant is the harness's only once the app plays a release that declares grants,
/// and names the caller it was made for.
#[test]
fn an_export_grant_needs_the_declaration_and_names_its_caller() {
    let mut t = app();
    let file = t.add_file(b"report");
    let ask = |t: &mut TestApp| {
        t.as_("bob")
            .view("grantExport", json!({ "id": file, "ttl": 60 }))
    };
    assert!(ask(&mut t).is_err(), "a release that declares no grants");
    t.grant_exports();
    assert_eq!(
        ask(&mut t),
        Ok(json!(format!("grant.account:bob.{}.60", file.id())))
    );
}

/// A call and a view sign alike, and verify accepts only the tag of the same data.
#[test]
fn sign_and_verify_work_in_a_call_and_a_view_and_refuse_a_tampered_tag_or_data() {
    let mut t = app();
    let args = json!({ "data": "ZGF0YQ" });
    let by_call = t.as_("bob").call("macSign", args.clone()).unwrap();
    let by_view = t.as_("ada").view("macSign", args).unwrap();
    assert_eq!(by_call, by_view);
    let tag = by_view.as_str().unwrap().to_owned();
    assert_eq!(tag.len(), 43, "32 bytes, base64url");
    let verify = |t: &mut TestApp, data: &str, tag: &str| {
        t.as_("bob")
            .call("macVerify", json!({ "data": data, "tag": tag }))
            .unwrap()
    };
    assert_eq!(verify(&mut t, "ZGF0YQ", &tag), json!(true));
    assert_eq!(verify(&mut t, "ZGF0Yg", &tag), json!(false));
    let flipped = format!(
        "{}{}",
        if tag.starts_with('A') { 'B' } else { 'A' },
        &tag[1..]
    );
    assert_eq!(verify(&mut t, "ZGF0YQ", &flipped), json!(false));
    assert_eq!(verify(&mut t, "ZGF0YQ", ""), json!(false));
}

#[test]
fn signing_data_over_the_cap_is_an_app_error() {
    use base64::Engine as _;
    let mut t = app();
    let big = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(vec![0_u8; 512 * 1024 + 1]);
    let r = t.as_("bob").view("macSign", json!({ "data": big }));
    assert_eq!(app_code(r), "Crypto");
}

#[test]
fn publishing_a_run_output_makes_a_plain_blob_and_nothing_else_publishes() {
    let mut t = app();
    let output = t.add_run_output(b"the report");
    let blob: BlobRef = serde_json::from_value(
        t.as_("bob")
            .call("publishOutput", json!({ "id": output }))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(
        blob,
        BlobRef::from_sha256(Sha256::digest(b"the report").into())
    );

    let uploaded = t.add_file(b"secret");
    let Err(Failure::App { code, fields }) = t
        .as_("bob")
        .call("publishOutput", json!({ "id": uploaded }))
    else {
        panic!("an uploaded file was published");
    };
    assert_eq!(
        (code.as_str(), fields["message"].as_str()),
        ("Compute", Some("NOT_A_RUN_OUTPUT"))
    );
}

#[test]
fn confirm_needs_confirmed() {
    let mut t = app();
    let id = book(&mut t, "bob", "10").unwrap();
    let args = json!({ "id": id });
    assert_eq!(
        t.as_("ada").call("adminRelease", args.clone()),
        Err(Failure::ConfirmRequired)
    );
    assert_eq!(
        t.as_("ada").confirmed().call("adminRelease", args.clone()),
        Ok(Value::Null)
    );
    // A confirm method is never a view, with the node's code; nor is a timer or `init`
    // reached by a client, as a view or a call (`WrongKind`), nor a reserved name.
    let refused = |code: &str| {
        Err(Failure::App {
            code: code.to_owned(),
            fields: json!({}),
        })
    };
    assert_eq!(
        t.as_("ada").confirmed().view("adminRelease", args),
        refused("ConfirmNotAView")
    );
    for method in ["releaseNoShows", "init"] {
        assert_eq!(t.as_("ada").view(method, json!({})), refused("WrongKind"));
        assert_eq!(t.as_("ada").call(method, json!({})), refused("WrongKind"));
    }
    assert_eq!(
        t.as_("ada").call("__upgrade", json!({})),
        refused("UnknownMethod")
    );
    // Call arguments over the node's 512 KiB are refused before running.
    assert_eq!(
        t.as_("ada")
            .call("adminRelease", json!({ "id": "x".repeat(512 * 1024) })),
        Err(Failure::Refused {
            status: 413,
            code: "ARGS_TOO_LARGE".to_owned()
        })
    );
    // Host-side ABI checks: public and allowSystem.
    assert_eq!(
        t.anonymous()
            .view("availability", json!({ "roomId": "r", "start": "1" })),
        Err(unauthenticated()),
        "anonymous reached a non-public view"
    );
    let Err(Failure::App { code, .. }) = t.system().call("bump", json!({})) else {
        panic!("system reached a method without allow(system)");
    };
    assert_eq!(code, "Forbidden");
}

#[test]
fn tick_carries_previous_slot() {
    let mut t = app();
    t.set_time(T0 + 60_000);
    assert_eq!(t.tick("tickInfo"), Ok(json!(format!("{}/-", T0 + 60_000))));
    t.advance(60_000);
    assert_eq!(
        t.tick("tickInfo"),
        Ok(json!(format!("{}/{}", T0 + 120_000, T0 + 60_000)))
    );
}

#[test]
fn events_resolve_audience_at_delivery() {
    let mut t = app();
    t.as_("ada")
        .call("announce", json!({ "id": "one" }))
        .unwrap();
    assert_eq!(t.events_for("bob").len(), 1);
    assert_eq!(t.events_for("cy").len(), 0, "cy was never in the org");
    t.remove_member("bob");
    t.as_("ada")
        .call("announce", json!({ "id": "two" }))
        .unwrap();
    let bob: Vec<_> = t
        .events_for("bob")
        .into_iter()
        .map(|(_, d)| d["id"].clone())
        .collect();
    assert_eq!(bob, [json!("one")], "bob sees the first only");
    assert_eq!(t.events_for("ada").len(), 2);
}

#[test]
fn export_state_is_stable_across_runs() {
    let run = || {
        let mut t = app();
        t.seed(42);
        book(&mut t, "bob", "10").unwrap();
        book(&mut t, "ada", "20").unwrap();
        t.export_state()
    };
    let a = run();
    assert!(!a.is_empty());
    assert_eq!(a, run());
}

#[test]
fn scenario_file_runs() {
    let mut t = app();
    let path = tmp_file("scenario.json");
    let steps = json!([
        { "as": "bob", "op": "call", "method": "bump", "args": {}, "expect": { "ok": "1" } },
        { "as": "@anonymous", "op": "view", "method": "roomCount", "args": { "roomId": "x" }, "expect": { "refused": "UNAUTHENTICATED" } },
        { "as": "ada", "confirmed": true, "op": "call", "method": "adminRelease", "args": { "id": "nope" }, "expect": { "error": "NotFound" } },
        { "op": "advance", "args": 5 },
    ]);
    std::fs::write(&path, steps.to_string()).unwrap();
    run_scenario(&mut t, &path).unwrap();
}

#[test]
fn scenario_variables_carry_minted_ids() {
    let mut t = app();
    let path = tmp_file("scenario-vars.json");
    let steps = json!([
        { "as": "bob", "op": "call", "method": "book", "save": "id",
          "args": { "roomId": "r1", "start": "10", "title": "t" } },
        { "as": "bob", "op": "view", "method": "booking", "args": { "id": "$id" },
          "expect": { "ok": { "id": "$id", "roomId": "r1", "start": "10", "title": "t", "checkedIn": false } } },
    ]);
    std::fs::write(&path, steps.to_string()).unwrap();
    run_scenario(&mut t, &path).unwrap();

    let steps = json!([
        { "as": "bob", "op": "view", "method": "booking", "args": { "id": "$nope" } },
    ]);
    std::fs::write(&path, steps.to_string()).unwrap();
    let err = run_scenario(&mut t, &path).unwrap_err();
    assert!(format!("{err:#}").contains("unknown variable $nope"));
}

#[test]
fn scenario_dollar_strings_are_variables_only_when_exactly_a_name() {
    let mut t = app();
    let path = tmp_file("scenario-dollar.json");
    let steps = json!([
        { "as": "bob", "op": "call", "method": "book", "save": "id",
          "args": { "roomId": "r1", "start": "10", "title": "$5 lunch" } },
        { "as": "bob", "op": "view", "method": "booking", "args": { "id": "$id" },
          "expect": { "ok": { "id": "$id", "roomId": "r1", "start": "10", "title": "$5 lunch", "checkedIn": false } } },
    ]);
    std::fs::write(&path, steps.to_string()).unwrap();
    run_scenario(&mut t, &path).unwrap();

    let steps =
        json!([{ "as": "bob", "op": "view", "method": "booking", "args": { "id": "$nope" } }]);
    std::fs::write(&path, steps.to_string()).unwrap();
    let err = run_scenario(&mut t, &path).unwrap_err();
    assert!(format!("{err:#}").contains("unknown variable $nope"));
}

#[test]
fn scenario_save_on_a_step_without_a_result_is_an_error() {
    let mut t = app();
    let path = tmp_file("scenario-save.json");
    for step in [
        json!({ "op": "tick", "method": "tickInfo", "save": "x" }),
        json!({ "op": "advance", "args": 5, "save": "x" }),
        json!({ "op": "removeMember", "args": "bob", "save": "x" }),
    ] {
        std::fs::write(&path, json!([step]).to_string()).unwrap();
        let err = run_scenario(&mut t, &path).unwrap_err();
        assert!(format!("{err:#}").contains("save"), "{err:#}");
    }
}

fn roll(seed: u64) -> Value {
    let mut t = app();
    t.seed(seed);
    let a = t.as_("bob").call("roll", json!({ "len": "16" })).unwrap();
    let b = t.as_("bob").call("roll", json!({ "len": "16" })).unwrap();
    assert_ne!(a, b, "two runs draw different bytes");
    json!([a, b])
}

#[test]
fn seed_makes_randomness_repeat() {
    assert_eq!(roll(7), roll(7));
    assert_ne!(roll(7), roll(8));
}

#[test]
fn failed_calls_leave_state_unchanged() {
    let mut t = app();
    book(&mut t, "bob", "10").unwrap();
    let before = t.export_state();
    assert_eq!(
        app_code(t.as_("bob").call("writeThenFail", json!({}))),
        "NotFound"
    );
    assert_eq!(t.export_state(), before, "app error");
    let r = t.as_("bob").call("writeThenTrap", json!({}));
    assert!(matches!(r, Err(Failure::Trap(_))), "{r:?}");
    assert_eq!(t.export_state(), before, "trap");
}

#[test]
fn views_see_the_last_entry_time() {
    let mut t = app();
    let now = |t: &mut TestApp| t.as_("bob").view("now", json!({})).unwrap();
    assert_eq!(now(&mut t), json!(T0.to_string()), "init is the last entry");
    t.set_time(T0 + 500);
    assert_eq!(
        now(&mut t),
        json!(T0.to_string()),
        "set_time alone moves nothing"
    );
    book(&mut t, "bob", "10").unwrap();
    assert_eq!(now(&mut t), json!((T0 + 500).to_string()));
    t.advance(1_000);
    assert_eq!(now(&mut t), json!((T0 + 500).to_string()), "no new entry");
}

#[test]
fn unique_ids_differ_between_calls() {
    let mut t = app();
    let a = t.as_("bob").call("newId", json!({})).unwrap();
    let b = t.as_("bob").call("newId", json!({})).unwrap();
    assert_ne!(a, b);
}

#[test]
fn failed_tick_still_advances_previous() {
    let mut t = app();
    t.set_time(T0 + 60_000);
    assert_eq!(t.tick("flaky"), Ok(json!(format!("{}/-", T0 + 60_000))));
    t.as_("ada")
        .call("putTitle", json!({ "key": "fail", "value": "x" }))
        .unwrap();
    t.advance(60_000);
    assert_eq!(app_code(t.tick("flaky")), "Invalid");
    t.as_("ada")
        .call("clearTitle", json!({ "key": "fail" }))
        .unwrap();
    t.advance(60_000);
    assert_eq!(
        t.tick("flaky"),
        Ok(json!(format!("{}/{}", T0 + 180_000, T0 + 120_000)))
    );
}

#[test]
fn org_events_skip_guests() {
    let mut t = TestApp::new(
        component(),
        Org::new().admins(["ada"]).members(["bob"]).guests(["gus"]),
        T0,
    );
    t.as_("ada").call("announce", json!({ "id": "x" })).unwrap();
    assert_eq!(t.events_for("ada").len(), 1);
    assert_eq!(t.events_for("bob").len(), 1);
    assert_eq!(t.events_for("gus").len(), 0);
}

#[test]
fn team_events_reach_team_members() {
    let mut t = TestApp::new(
        component(),
        Org::new()
            .members(["bob", "cy"])
            .teams([("sales", ["bob"])]),
        T0,
    );
    let args = json!({ "team": "sales", "id": "x" });
    t.as_("cy").call("announceTeam", args).unwrap();
    assert_eq!(t.events_for("bob").len(), 1);
    assert_eq!(t.events_for("cy").len(), 0);
    let unknown = json!({ "team": "nope", "id": "x" });
    assert!(t.as_("cy").call("announceTeam", unknown).is_err());
    t.remove_member("bob");
    t.as_("cy")
        .call("announceTeam", json!({ "team": "sales", "id": "y" }))
        .unwrap();
    assert_eq!(t.events_for("bob").len(), 1, "bob left before the second");
}

/// The harness runs the node's `HostCore`, so an event naming more than 1,000 accounts
/// gets the same soft error as on a node.
#[test]
fn an_event_names_at_most_a_thousand_accounts() {
    let mut t = app();
    let accounts = |n: usize| (0..n).map(|i| format!("acct-{i}")).collect::<Vec<_>>();
    t.as_("bob")
        .call("notify", json!({ "accounts": accounts(1_000), "id": "x" }))
        .unwrap();
    let r = t
        .as_("bob")
        .call("notify", json!({ "accounts": accounts(1_001), "id": "x" }));
    let Err(Failure::App { code, fields }) = r else {
        panic!("{r:?}");
    };
    assert_eq!(code, "Emit");
    assert_eq!(fields["message"], "too many audience accounts");
}

#[test]
fn caller_checks_come_before_confirmation() {
    let mut t = app();
    let r = t.anonymous().call("adminRelease", json!({ "id": "x" }));
    assert_eq!(r, Err(unauthenticated()));
}

fn unauthenticated() -> Failure {
    Failure::Refused {
        status: 401,
        code: "UNAUTHENTICATED".into(),
    }
}

fn not_found() -> Failure {
    Failure::Refused {
        status: 404,
        code: "NOT_FOUND".into(),
    }
}

/// The platform's refusals come before the app runs, with the node's codes (Rulings 32, 35):
/// the harness app is an org app, so every anonymous caller is `401 UNAUTHENTICATED`, a
/// `public` method included (the node's access gate refuses before the ABI is read); an
/// account the app's org does not hold (never in it, or removed) is `404 NOT_FOUND`. A guest
/// still reaches the app, whose own guard decides.
#[test]
fn the_platform_refuses_before_the_app_with_the_nodes_codes() {
    let mut t = TestApp::new(
        component(),
        Org::new().admins(["ada"]).members(["bob"]).guests(["gus"]),
        T0,
    );
    let args = json!({ "roomId": "r1", "start": "1", "title": "t" });
    assert_eq!(
        t.anonymous().call("book", args.clone()),
        Err(unauthenticated())
    );
    assert_eq!(
        t.anonymous().view("roomCount", json!({ "roomId": "r1" })),
        Err(unauthenticated()),
        "a public method of an org app is not open to anonymous callers"
    );
    assert_eq!(
        t.as_("stranger").call("book", args.clone()),
        Err(not_found())
    );
    assert_eq!(
        t.api_key("k1", "stranger").call("book", args.clone()),
        Err(not_found())
    );
    t.remove_member("bob");
    assert_eq!(
        t.as_("bob").view("roomCount", json!({ "roomId": "r1" })),
        Err(not_found())
    );
    // A system run is the platform's own; the ABI decides it.
    assert_eq!(app_code(t.system().call("bump", json!({}))), "Forbidden");
}

#[test]
fn scenario_expectations() {
    let run = |steps: Value| {
        let mut t = app();
        let path = tmp_file("scenario2.json");
        std::fs::write(&path, steps.to_string()).unwrap();
        run_scenario(&mut t, &path)
    };
    run(json!([
        { "as": "ada", "op": "call", "method": "adminRelease", "args": { "id": "x" },
          "expect": { "confirmRequired": true } },
        { "as": "ada", "confirmed": true, "op": "call", "method": "adminRelease",
          "args": { "id": "x" }, "expect": { "error": "NotFound", "fields": {} } },
    ]))
    .unwrap();
    let wrong = json!([{ "as": "ada", "confirmed": true, "op": "call", "method": "adminRelease",
        "args": { "id": "x" }, "expect": { "error": "NotFound", "fields": { "a": 1 } } }]);
    assert!(run(wrong).is_err());
    let refused = json!([{ "as": "@anonymous", "op": "call", "method": "book",
        "args": { "roomId": "r1", "start": "1", "title": "t" },
        "expect": { "refused": "UNAUTHENTICATED" } }]);
    run(refused).unwrap();
    let not_refused = json!([{ "as": "bob", "op": "view", "method": "roomCount",
        "args": { "roomId": "r1" }, "expect": { "refused": "NOT_FOUND" } }]);
    assert!(run(not_refused).is_err());
    // `@name` in args and expect is that account (in the harness, its name: the title is "bob").
    let marker = json!([
        { "as": "bob", "op": "call", "method": "book",
          "args": { "roomId": "r1", "start": "10", "title": "@bob" }, "save": "b" },
        { "as": "bob", "op": "view", "method": "booking", "args": { "id": "$b" },
          "expect": { "ok": { "id": "$b", "roomId": "r1", "start": "10", "title": "@bob",
                              "checkedIn": false } } },
    ]);
    run(marker).unwrap();
    let tick_as = json!([{ "as": "bob", "op": "tick", "method": "tickInfo" }]);
    assert!(format!("{:#}", run(tick_as).unwrap_err()).contains("always runs as the system"));
}
