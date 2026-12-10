//! Tests of how a byte-body call's headers are read.

use super::*;
use axum::http::{header, HeaderValue};

fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
    let mut h = HeaderMap::new();
    for (name, value) in pairs {
        h.insert(*name, HeaderValue::from_str(value).unwrap());
    }
    h
}

fn code_of(e: ApiError) -> String {
    assert_eq!(e.status, 400);
    e.code
}

#[test]
fn only_a_body_that_is_not_json_is_a_byte_body() {
    for (named, byte_body) in [
        (None, false),
        (Some("application/json"), false),
        (Some("Application/JSON; charset=utf-8"), false),
        (Some("application/vnd.api+json"), false),
        (Some("application/octet-stream"), true),
        (Some("image/png"), true),
    ] {
        let h = named.map_or_else(HeaderMap::new, |n| {
            headers(&[(header::CONTENT_TYPE.as_str(), n)])
        });
        assert_eq!(is_byte_body(&h), byte_body, "{named:?}");
    }
}

#[test]
fn a_body_keeps_its_type_unless_it_is_generic_or_unusable() {
    let typed = |n: &str| body_content_type(&headers(&[("content-type", n)]));
    assert_eq!(typed("image/png").as_deref(), Some("image/png"));
    assert_eq!(typed("Application/Octet-Stream"), None);
    assert_eq!(typed("image/\tpng"), None);
    assert_eq!(body_content_type(&HeaderMap::new()), None);
}

#[test]
fn the_args_and_key_are_read_from_their_headers() {
    let args = calimero_identity::b64url(br#"{"n":1}"#);
    let call = body_call(&headers(&[(ARGS_HEADER, &args), (KEY_HEADER, "k1")])).unwrap();
    assert_eq!(call.args.parse().unwrap(), serde_json::json!({ "n": 1 }));
    assert_eq!(call.idempotency_key.as_deref(), Some("k1"));
    let bare = body_call(&HeaderMap::new()).unwrap();
    assert_eq!(
        (bare.args.parse().unwrap(), bare.idempotency_key),
        (Value::Null, None)
    );
}

#[test]
fn a_bad_args_header_or_key_is_refused_with_its_code() {
    let big = "a".repeat(MAX_ARGS_HEADER_BYTES + 1);
    let not_json = calimero_identity::b64url(b"{");
    for bad in [
        headers(&[(ARGS_HEADER, &big)]),
        headers(&[(ARGS_HEADER, "***")]),
        headers(&[(ARGS_HEADER, &not_json)]),
    ] {
        assert_eq!(code_of(body_call(&bad).err().unwrap()), "BAD_ARGS_HEADER");
    }
    let mut opaque = HeaderMap::new();
    let _none = opaque.insert(KEY_HEADER, HeaderValue::from_bytes(&[0xff]).unwrap());
    assert_eq!(
        code_of(body_call(&opaque).err().unwrap()),
        "BAD_ARGS_HEADER"
    );
    let mut opaque = HeaderMap::new();
    let _none = opaque.insert(ARGS_HEADER, HeaderValue::from_bytes(&[0xff]).unwrap());
    assert_eq!(
        code_of(body_call(&opaque).err().unwrap()),
        "BAD_ARGS_HEADER"
    );
}

#[test]
fn the_harnesss_args_header_cap_is_this_routes() {
    assert_eq!(
        calimero_app_host::MAX_ARGS_HEADER_BYTES,
        MAX_ARGS_HEADER_BYTES
    );
}

#[test]
fn a_byte_body_call_states_no_budget() {
    let h = headers(&[(KEY_HEADER, "k")]);
    assert!(body_call(&h).unwrap().max_usage.is_none());
}
