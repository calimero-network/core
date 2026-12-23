use axum::http::header;
use serde_json::json;

use super::*;

#[test]
fn a_path_names_the_app_the_route_and_what_follows() {
    assert_eq!(split_path("/a1/stripe"), Some(("a1", "stripe", "")));
    assert_eq!(split_path("/a1/hooks/x/y"), Some(("a1", "hooks", "/x/y")));
    for bad in ["/", "/a1", "/a1/", "//r", "/a%31/r", "/a1/r%2F"] {
        assert_eq!(split_path(bad), None, "{bad}");
    }
}

#[test]
fn a_handlers_answer_keeps_its_status_allowed_headers_and_body() {
    let r = response_of(&json!({
        "status": 202,
        "headers": [["Content-Type", "text/plain"], ["set-cookie", "a=b"], ["x-other", "1"]],
        "body": "b2s=",
    }));
    assert_eq!(r.status(), 202);
    assert_eq!(r.headers()[header::CONTENT_TYPE], "text/plain");
    assert!(!r.headers().contains_key(header::SET_COOKIE));
    assert!(!r.headers().contains_key("x-other"));
    for bad in [
        json!({ "status": 99 }),
        json!({ "status": 600 }),
        json!({ "status": 200, "body": "not base64!" }),
        json!({ "status": 200, "body": STANDARD.encode(vec![0u8; MAX_INBOUND_RESPONSE_BYTES + 1]) }),
        json!("ok"),
    ] {
        assert_eq!(response_of(&bad).status(), 502, "{bad}");
    }
}

#[test]
fn every_answer_is_sandboxed_and_sets_no_cookie() {
    let mut r = Response::new(Body::empty());
    let _ = r
        .headers_mut()
        .insert(header::SET_COOKIE, HeaderValue::from_static("s=1"));
    mark(&mut r);
    assert_eq!(
        r.headers()[header::CONTENT_SECURITY_POLICY],
        "sandbox; default-src 'none'"
    );
    assert_eq!(r.headers()[header::X_CONTENT_TYPE_OPTIONS], "nosniff");
    assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
    assert!(!r.headers().contains_key(header::SET_COOKIE));
}

#[test]
fn routes_name_marked_methods_of_their_mode() {
    let abi = calimero_app_host::Abi::from_json(&json!({
        "abiVersion": 1, "world": "calimero:app@1.1.1",
        "methods": {
            "stripe": { "kind": "call", "inbound": true },
            "status": { "kind": "view", "inbound": true },
            "secret": { "kind": "view", "inboundSecret": true },
            "plain": { "kind": "call" },
        },
    }))
    .unwrap();
    let route = |handler: &str, mode: &str, secrets: &str| -> BundleInbound {
        serde_json::from_value(json!({
            "route": "r", "handler": handler, "mode": mode, "methods": ["POST"],
            "verify": { "scheme": "stripe", "secrets": secrets },
        }))
        .unwrap()
    };
    check_marked(&[route("stripe", "call", "secret")], &abi).unwrap();
    for (r, why) in [
        (route("plain", "call", "secret"), "not an `#[app::inbound]`"),
        (route("status", "call", "secret"), "not a call method"),
        (route("stripe", "view", "secret"), "not a view method"),
        (
            route("stripe", "call", "plain"),
            "not an `#[app::inbound_secret]`",
        ),
    ] {
        let e = check_marked(&[r], &abi).unwrap_err();
        assert!(e.contains(why), "{e}");
    }
}

#[test]
fn a_call_travels_to_peers_with_its_body_intact() {
    let call = InboundCall {
        route: "stripe".into(),
        method: "POST".into(),
        body: vec![0, 159, 255],
        headers: vec![("stripe-signature".into(), "t=1".into())],
        ..InboundCall::default()
    };
    let wire = serde_json::to_value(&call).unwrap();
    assert_eq!(wire["body"], "AJ//");
    assert_eq!(serde_json::from_value::<InboundCall>(wire).unwrap(), call);
}
