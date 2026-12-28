//! The harness's byte-interface additions on the files fixture: a call body, a stream answer,
//! the anonymous caller of a public view, and the bytes egress switch.

#![cfg(not(target_arch = "wasm32"))]
#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::path::Path;
use std::sync::OnceLock;

use calimero_app_build::build_in_repo_cache;
use calimero_sdk::files::StreamPart;
use calimero_sdk::testing::{Failure, Org, TestApp};
use calimero_sdk::BlobRef;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const T0: u64 = 1_700_000_000_000;
const BODY_MAX: usize = 16 * 1024 * 1024; // the node's part size, a request body's cap
const PUBLIC_VALUE_MAX: usize = 64 * 1024; // the node's cap on a public view's JSON value
const ARGS_HEADER_MAX: usize = 8 * 1024; // the node's cap on the args header of a body call

fn component() -> &'static [u8] {
    static BUILT: OnceLock<Vec<u8>> = OnceLock::new();
    BUILT.get_or_init(|| {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../apps/fixture-files");
        build_in_repo_cache(&dir)
            .unwrap_or_else(|e| panic!("build fixture-files: {e}"))
            .app
            .component
    })
}

fn app() -> TestApp {
    TestApp::new(
        component(),
        Org::new().admins(["ada"]).members(["bob"]).guests(["eve"]),
        T0,
    )
}

fn refused(status: u16, code: &str) -> Failure {
    Failure::Refused {
        status,
        code: code.to_owned(),
    }
}

fn id_of(r: Result<Value, Failure>) -> BlobRef {
    BlobRef::parse(r.unwrap().as_str().unwrap()).unwrap()
}

fn sha_hex(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn parts(parts: &[(&BlobRef, Option<(u64, u64)>)]) -> Value {
    let parts: Vec<Value> = parts
        .iter()
        .map(|(id, range)| match range {
            Some((s, e)) => {
                json!({ "id": id.to_string(), "start": s.to_string(), "end": e.to_string() })
            }
            None => json!({ "id": id.to_string() }),
        })
        .collect();
    json!({ "parts": parts })
}

fn two_files(t: &TestApp) -> (BlobRef, Vec<u8>, BlobRef, Vec<u8>) {
    let a: Vec<u8> = (0..100u8).collect();
    let b: Vec<u8> = (100..150u8).collect();
    (t.add_file(&a), a, t.add_file(&b), b)
}

#[test]
fn a_call_body_reaches_the_method_and_is_held_when_kept() {
    let mut t = app();
    t.set_bytes_egress(true);
    let body = b"the body of one call";
    let id = id_of(t.as_("ada").call_with_body("putBody", json!({}), body));
    assert_eq!(id.to_string(), sha_hex(body));
    assert_eq!(t.file(&id).as_deref(), Some(&body[..]));
    let info = t
        .as_("ada")
        .view("readFile", json!({ "id": id.to_string() }));
    assert_eq!(
        info,
        Ok(json!({ "size": body.len().to_string(), "sha256": sha_hex(body) }))
    );
}

#[test]
fn a_call_without_a_body_sees_none_even_after_one_with() {
    let mut t = app();
    let _kept = id_of(t.as_("ada").call_with_body("putBody", json!({}), b"x"));
    assert_eq!(t.as_("ada").call("putBody", json!({})), Ok(Value::Null));
}

#[test]
fn a_body_is_attributed_to_its_caller() {
    let mut t = app();
    let same = b"one body, two senders";
    let first = t.as_("ada").call_with_body("bodyOwner", json!({}), same);
    assert_eq!(first, Ok(json!({ "caller": "ada" })));
    let second = t.as_("bob").call_with_body("bodyOwner", json!({}), same);
    assert_eq!(second, Ok(json!({ "caller": "bob" })));
}

#[test]
fn a_method_that_takes_no_body_refuses_one_and_stores_nothing() {
    let mut t = app();
    let body = b"nobody asked";
    let gone = BlobRef::parse(&sha_hex(body)).unwrap();
    for method in ["putFile", "noSuchMethod"] {
        let r = t
            .as_("ada")
            .call_with_body(method, json!({ "len": "1", "seed": "1" }), body);
        assert_eq!(r, Err(refused(400, "NO_BODY_EXPECTED")), "{method}");
    }
    assert_eq!(t.file(&gone), None);
}

#[test]
fn a_view_cannot_take_a_body() {
    let mut t = app();
    let id = t.add_file(b"abc");
    let r = t
        .as_("ada")
        .call_with_body("readFile", json!({ "id": id.to_string() }), b"body");
    assert_eq!(r, Err(refused(400, "NO_BODY_EXPECTED")));
}

#[test]
fn a_body_over_sixteen_mib_is_refused_and_sixteen_mib_is_not() {
    let mut t = app();
    let big = vec![7u8; BODY_MAX];
    assert!(t
        .as_("ada")
        .call_with_body("dropBody", json!({}), &big)
        .is_ok());
    let over = vec![7u8; BODY_MAX + 1];
    let r = t.as_("ada").call_with_body("dropBody", json!({}), &over);
    assert_eq!(r, Err(refused(413, "TOO_LARGE")));
}

#[test]
fn an_oversize_body_is_refused_before_the_caller_is_judged() {
    let mut t = app();
    let over = vec![0u8; BODY_MAX + 1];
    let r = t.anonymous().call_with_body("putBody", json!({}), &over);
    assert_eq!(r, Err(refused(413, "TOO_LARGE")));
}

#[test]
fn only_a_person_or_an_api_key_sends_a_body() {
    let mut t = app();
    let r = t
        .visitor("link", "k")
        .call_with_body("publicBody", json!({}), b"b");
    assert_eq!(r, Err(refused(403, "FORBIDDEN")));
    let r = t.anonymous().call_with_body("putBody", json!({}), b"b");
    assert_eq!(r, Err(refused(401, "UNAUTHENTICATED")));
    let r = t.anonymous().call_with_body("putFile", json!({}), b"b");
    assert_eq!(
        r,
        Err(refused(401, "UNAUTHENTICATED")),
        "judged before the body"
    );
    t.api_key("key1", "ada")
        .call_with_body("putBody", json!({}), b"b")
        .unwrap();
}

/// A visitor's body reaches a public method that takes visitors' bodies, within the largest it
/// names, and the app sees the visitor; over it is `413`, and a method that names none `403`.
#[test]
fn a_visitor_sends_a_body_only_to_a_method_that_takes_visitors_bodies() {
    let mut t = app();
    let body = [3u8; 1024];
    let answer = t
        .visitor("link", "k")
        .call_with_body("visitorBody", json!({}), &body)
        .unwrap();
    let id = sha_hex(&body);
    assert_eq!(answer, json!(format!("{id} k")));
    assert!(t.file(&BlobRef::parse(&id).unwrap()).is_some(), "kept");
    let r = t
        .visitor("link", "k")
        .call_with_body("visitorBody", json!({}), &[3u8; 1025]);
    assert_eq!(r, Err(refused(413, "TOO_LARGE")));
    let r = t
        .visitor("link", "k")
        .call_with_body("putBody", json!({}), b"b");
    assert_eq!(r, Err(refused(403, "FORBIDDEN")), "not public");
    // A member's body to it is an account's, as to any body method.
    t.as_("ada")
        .call_with_body("visitorBody", json!({}), &[4u8; 2048])
        .unwrap();
}

#[test]
fn a_body_nothing_kept_is_not_held_and_a_held_file_is_never_dropped() {
    let mut t = app();
    let body = b"read and forgotten";
    let id = id_of(t.as_("ada").call_with_body("dropBody", json!({}), body));
    assert_eq!(t.file(&id), None);

    let failing = b"read, then the call fails";
    let gone = BlobRef::parse(&sha_hex(failing)).unwrap();
    let r = t.as_("ada").call_with_body("failBody", json!({}), failing);
    assert!(matches!(r, Err(Failure::App { .. })), "{r:?}");
    assert_eq!(t.file(&gone), None);

    let held = t.add_file(b"already here");
    let again = id_of(
        t.as_("ada")
            .call_with_body("dropBody", json!({}), b"already here"),
    );
    assert_eq!(again, held);
    assert!(t.file(&held).is_some());
}

#[test]
fn a_streaming_view_shows_its_parts_and_the_bytes_the_node_would_send() {
    let mut t = app();
    let (a, a_bytes, b, b_bytes) = two_files(&t);

    let r = t.as_("ada").view("streamParts", parts(&[(&a, None)]));
    assert_eq!(r, Ok(Value::Null));
    assert_eq!(
        t.last_stream(),
        [StreamPart {
            file: a,
            range: None
        }]
    );
    assert_eq!(t.last_stream_bytes(), Some(a_bytes.clone()));

    let _ = t
        .as_("ada")
        .view("streamParts", parts(&[(&a, Some((10, 20)))]));
    assert_eq!(
        t.last_stream(),
        [StreamPart {
            file: a,
            range: Some(10..20)
        }]
    );
    assert_eq!(t.last_stream_bytes(), Some(a_bytes[10..20].to_vec()));

    let across = parts(&[
        (&a, Some((90, 100))),
        (&b, Some((0, 5))),
        (&a, Some((0, 3))),
    ]);
    let _ = t.as_("bob").view("streamParts", across);
    let want = [&a_bytes[90..], &b_bytes[..5], &a_bytes[..3]].concat();
    assert_eq!(t.last_stream().len(), 3);
    assert_eq!(t.last_stream_bytes(), Some(want));
}

#[test]
fn a_view_that_does_not_stream_leaves_no_stream_and_still_answers() {
    let mut t = app();
    let (a, ..) = two_files(&t);
    let _ = t.as_("ada").view("streamParts", parts(&[(&a, None)]));
    assert!(!t.last_stream().is_empty());
    assert_eq!(t.as_("ada").view("linkOnly", json!({})), Ok(json!("link")));
    assert!(t.last_stream().is_empty());
    assert_eq!(t.last_stream_bytes(), None);
}

#[test]
fn a_stream_the_node_would_refuse_is_refused_and_shows_nothing() {
    let mut t = app();
    let (a, ..) = two_files(&t);
    let ghost = BlobRef::from_sha256([9; 32]);
    let bad = [
        ("unknown ref", parts(&[(&ghost, None)])),
        ("inverted", parts(&[(&a, Some((5, 2)))])),
        ("empty range", parts(&[(&a, Some((3, 3)))])),
        ("past the file", parts(&[(&a, Some((0, 101)))])),
        ("no parts", parts(&[])),
        ("too many parts", parts(&vec![(&a, None); 1_025])),
    ];
    for (what, args) in bad {
        let r = t.as_("ada").view("streamParts", args);
        assert!(
            matches!(&r, Err(Failure::App { code, .. }) if code == "Files"),
            "{what}: {r:?}"
        );
        assert!(t.last_stream().is_empty(), "{what}");
    }
    let at_the_cap = parts(&vec![(&a, Some((0, 1))); 1_024]);
    assert!(t.as_("ada").view("streamParts", at_the_cap).is_ok());
    assert_eq!(t.last_stream_bytes().map(|b| b.len()), Some(1_024));
}

#[test]
fn the_anonymous_caller_runs_a_public_view_and_nothing_else() {
    let mut t = app();
    t.set_bytes_egress(true);
    let (a, a_bytes, ..) = two_files(&t);
    assert_eq!(
        t.anonymous().view("publicEcho", json!({ "text": "hi" })),
        Ok(json!("hi"))
    );
    let streamed = t
        .anonymous()
        .view("publicParts", parts(&[(&a, Some((1, 4)))]));
    assert_eq!(streamed, Ok(Value::Null));
    assert_eq!(t.last_stream_bytes(), Some(a_bytes[1..4].to_vec()));

    let unauth = Err(refused(401, "UNAUTHENTICATED"));
    let ordinary = t
        .anonymous()
        .view("readFile", json!({ "id": a.to_string() }));
    assert_eq!(ordinary, unauth);
    assert_eq!(t.anonymous().view("linkOnly", json!({})), unauth);
    let call = t
        .anonymous()
        .call("putFile", json!({ "len": "1", "seed": "1" }));
    assert_eq!(call, unauth);
    // A public view is served as a view only: a call of it keeps answering 401.
    let as_call = t.anonymous().call("publicEcho", json!({ "text": "hi" }));
    assert_eq!(as_call, unauth);
}

#[test]
fn with_egress_off_reads_are_refused_and_public_views_are_not_served() {
    let mut t = app();
    t.set_bytes_egress(true);
    let (a, ..) = two_files(&t);
    let read = |t: &mut TestApp| {
        t.as_("ada")
            .view("readFile", json!({ "id": a.to_string() }))
    };
    assert!(read(&mut t).is_ok());

    t.set_bytes_egress(false);
    let r = read(&mut t);
    assert!(
        matches!(&r, Err(Failure::App { code, fields }) if code == "Files" && fields["message"] == "EGRESS_OFF"),
        "{r:?}"
    );
    let public = t.anonymous().view("publicEcho", json!({ "text": "hi" }));
    assert_eq!(public, Err(refused(404, "NOT_FOUND")));
    let streamed = t.as_("ada").view("streamParts", parts(&[(&a, None)]));
    assert_eq!(
        streamed,
        Ok(Value::Null),
        "a member's stream needs no egress"
    );

    t.set_bytes_egress(true);
    assert!(read(&mut t).is_ok());
    assert_eq!(
        t.anonymous().view("publicEcho", json!({ "text": "hi" })),
        Ok(json!("hi"))
    );
}

/// The one `streamParts`-shaped view each caller kind reaches, as `(who, caller's view)`.
fn stream_as(t: &mut TestApp, who: &str, args: Value) -> Result<Value, Failure> {
    match who {
        "owner" | "ada" | "bob" | "eve" => t.as_(who).view("streamParts", args),
        "eve's key" => t.api_key("k", "eve").view("streamParts", args),
        "bob's key" => t.api_key("k", "bob").view("streamParts", args),
        "public" => t.anonymous().view("publicParts", args),
        "visitor" => t.visitor("l", "k").view("linkParts", args),
        other => panic!("no caller {other}"),
    }
}

#[test]
fn a_stream_to_a_non_member_needs_egress_and_a_members_does_not() {
    let mut t = app();
    let (a, a_bytes, ..) = two_files(&t);
    let args = parts(&[(&a, None)]);
    let outsiders = ["eve", "eve's key", "public", "visitor"];
    let members = ["owner", "ada", "bob", "bob's key"];
    t.set_bytes_egress(false);
    for who in outsiders {
        let r = stream_as(&mut t, who, args.clone());
        assert_eq!(r, Err(refused(404, "NOT_FOUND")), "{who}, egress off");
        assert_eq!(t.last_stream_bytes(), None, "{who}, egress off");
        assert!(t.last_stream().is_empty(), "{who}, egress off");
    }
    for who in members {
        let r = stream_as(&mut t, who, args.clone());
        assert_eq!(r, Ok(Value::Null), "{who}, egress off");
        assert_eq!(t.last_stream_bytes(), Some(a_bytes.clone()), "{who}");
    }
    t.set_bytes_egress(true);
    for who in outsiders.into_iter().chain(members) {
        let r = stream_as(&mut t, who, args.clone());
        assert_eq!(r, Ok(Value::Null), "{who}, egress on");
        assert_eq!(t.last_stream_bytes(), Some(a_bytes.clone()), "{who}");
    }
}

#[test]
fn a_guest_reads_a_non_stream_view_with_egress_off() {
    let mut t = app();
    t.set_bytes_egress(false);
    assert_eq!(t.as_("eve").view("linkOnly", json!({})), Ok(json!("link")));
}

#[test]
fn a_public_value_at_64_kib_is_served_and_one_byte_over_is_refused() {
    let mut t = app();
    t.set_bytes_egress(true);
    let text = |n: usize| json!({ "text": "a".repeat(n - 2) });
    let at = t.anonymous().view("publicEcho", text(PUBLIC_VALUE_MAX));
    assert_eq!(at.map(|v| v.to_string().len()), Ok(PUBLIC_VALUE_MAX));
    let over = t.anonymous().view("publicEcho", text(PUBLIC_VALUE_MAX + 1));
    assert_eq!(over, Err(refused(413, "TOO_LARGE")));
    let member = t.as_("bob").view("publicEcho", text(PUBLIC_VALUE_MAX + 1));
    assert!(member.is_ok(), "the cap is the public route's");
}

#[test]
fn a_public_views_app_error_is_the_apps_error_as_the_node_keeps_a_422() {
    let mut t = app();
    t.set_bytes_egress(true);
    let ghost = BlobRef::from_sha256([9; 32]);
    let r = t
        .anonymous()
        .view("publicRead", json!({ "id": ghost.to_string() }));
    assert!(
        matches!(&r, Err(Failure::App { code, .. }) if code == "Files"),
        "{r:?}"
    );
}

#[test]
fn a_refused_or_failed_call_leaves_no_stream_of_an_earlier_one() {
    let mut t = app();
    t.set_bytes_egress(true);
    let (a, ..) = two_files(&t);
    let args = parts(&[(&a, None)]);
    let streams = |t: &mut TestApp| {
        t.as_("ada").view("streamParts", args.clone()).unwrap();
        assert!(t.last_stream_bytes().is_some());
    };
    streams(&mut t);
    let r = t.as_("nobody").view("streamParts", args.clone());
    assert_eq!(r, Err(refused(404, "NOT_FOUND")));
    assert_eq!(t.last_stream_bytes(), None, "a refused view");
    streams(&mut t);
    assert!(t.as_("ada").call("noSuchMethod", json!({})).is_err());
    assert_eq!(t.last_stream_bytes(), None, "a refused call");
    streams(&mut t);
    let r = t.as_("ada").call_with_body("putFile", json!({}), b"b");
    assert_eq!(r, Err(refused(400, "NO_BODY_EXPECTED")));
    assert_eq!(t.last_stream_bytes(), None, "a refused call with a body");
    streams(&mut t);
    assert!(t.as_("ada").action("noSuchMethod", json!({})).is_err());
    assert_eq!(t.last_stream_bytes(), None, "a refused action");
    streams(&mut t);
    assert!(t.deliver("other", "noSuchMethod", json!({})).is_err());
    assert_eq!(t.last_stream_bytes(), None, "a refused delivery");
}

#[test]
fn egress_is_off_until_a_test_turns_it_on_as_on_a_node() {
    let mut t = app();
    assert_eq!(
        t.anonymous().view("publicEcho", json!({ "text": "hi" })),
        Err(refused(404, "NOT_FOUND"))
    );
    let (a, ..) = two_files(&t);
    let r = t
        .as_("ada")
        .view("readFile", json!({ "id": a.to_string() }));
    assert!(
        matches!(&r, Err(Failure::App { code, .. }) if code == "Files"),
        "{r:?}"
    );
}

/// A body call whose args JSON is `n` bytes: `{"pad":"aaa"}`.
fn args_of(n: usize) -> Value {
    json!({ "pad": "a".repeat(n - r#"{"pad":""}"#.len()) })
}

#[test]
fn the_args_of_a_body_call_are_capped_as_the_nodes_header_is() {
    let mut t = app();
    let cap = ARGS_HEADER_MAX / 4 * 3; // base64url: 4 header bytes carry 3 of JSON
    let at = t.as_("ada").call_with_body("putBody", args_of(cap), b"b");
    assert!(!matches!(at, Err(Failure::Refused { .. })), "{at:?}");
    let over = t
        .as_("ada")
        .call_with_body("putBody", args_of(cap + 1), b"b");
    assert_eq!(over, Err(refused(400, "BAD_ARGS_HEADER")));
    let first = t
        .anonymous()
        .call_with_body("putBody", args_of(cap + 1), b"b");
    assert_eq!(
        first,
        Err(refused(400, "BAD_ARGS_HEADER")),
        "before the caller"
    );
    let big = args_of(cap + 1);
    assert!(
        !matches!(
            t.as_("ada").call("putBody", big),
            Err(Failure::Refused { .. })
        ),
        "a body-less call keeps the node's 512 KiB"
    );
}

#[test]
fn a_method_needing_consent_takes_no_body_before_consent_is_asked() {
    let mut t = app();
    for confirmed in [false, true] {
        let mut ada = t.as_("ada");
        if confirmed {
            ada = ada.confirmed();
        }
        let r = ada.call_with_body("confirmedNoop", json!({}), b"b");
        assert_eq!(
            r,
            Err(refused(400, "NO_BODY_EXPECTED")),
            "confirmed: {confirmed}"
        );
    }
    let r = t
        .as_("nobody")
        .call_with_body("confirmedNoop", json!({}), b"b");
    assert_eq!(r, Err(refused(404, "NOT_FOUND")), "the caller first");
}

fn join(t: &mut TestApp, parts: &[&BlobRef]) -> Result<Value, Failure> {
    let ids: Vec<String> = parts.iter().map(|p| p.to_string()).collect();
    t.as_("ada").call("joinFiles", json!({ "ids": ids }))
}

#[test]
fn a_join_makes_one_file_of_the_parts_in_order_and_consumes_them() {
    let mut t = app();
    t.set_bytes_egress(true);
    let (a, abytes, b, bbytes) = two_files(&t);
    let joined = id_of(join(&mut t, &[&b, &a]));
    let want = [bbytes.as_slice(), abytes.as_slice()].concat();
    assert_eq!(t.file(&joined), Some(want.clone()));
    assert_eq!((t.file(&a), t.file(&b)), (None, None), "consumed");
    let info = t
        .as_("ada")
        .view("readFile", json!({ "id": joined.to_string() }));
    assert_eq!(
        info,
        Ok(json!({ "size": want.len().to_string(), "sha256": sha_hex(&want) }))
    );
}

#[test]
fn a_join_of_a_foreign_file_a_repeat_or_nothing_is_refused_and_leaves_the_parts() {
    let mut t = app();
    let (a, _, b, _) = two_files(&t);
    let ghost = BlobRef::from_sha256([9; 32]);
    for parts in [vec![&a, &ghost], vec![&a, &b, &a], vec![]] {
        assert!(join(&mut t, &parts).is_err());
    }
    assert!(t.file(&a).is_some() && t.file(&b).is_some());
}
