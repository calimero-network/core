use serde_json::{json, Value};

use crate::test_support::manifest;
use crate::{BundleManifest, InboundVerify, VerifyScheme};

fn stripe() -> Value {
    json!({
        "route": "stripe", "handler": "handleStripe", "mode": "call", "methods": ["POST"],
        "headers": ["stripe-signature", "content-type"],
        "verify": { "scheme": "stripe", "secrets": "webhookSecret" },
    })
}

fn with(route: Value, change: Value) -> Value {
    crate::test_support::merged(route, change)
}

fn routes(routes: Vec<Value>) -> BundleManifest {
    manifest("com.acme.pay", json!({ "inbound": routes }))
}

fn refused(route: Value) -> String {
    match serde_json::from_value::<BundleManifest>(crate::test_support::manifest_json(
        "com.acme.pay",
        json!({ "inbound": [route] }),
    )) {
        Err(e) => e.to_string(),
        Ok(m) => m
            .check_inbound()
            .expect_err("the route is refused")
            .to_string(),
    }
}

#[test]
fn a_stripe_route_parses_checks_and_signs_unchanged() {
    let m = routes(vec![stripe()]);
    m.check_inbound().unwrap();
    let r = m.inbound_route("stripe").unwrap();
    assert!(matches!(
        &r.verify,
        InboundVerify::Scheme(VerifyScheme::Stripe { secrets }) if secrets == "webhookSecret"
    ));
    assert_eq!(r.body_cap(), crate::MAX_INBOUND_BODY_BYTES);
    assert_eq!(r.describe(), "Signed by Stripe, checked by the node");
    // What a producer wrote is what the signature covers.
    assert_eq!(serde_json::to_value(&m).unwrap()["inbound"][0], stripe());
}

#[test]
fn a_manifest_without_routes_signs_as_before() {
    let m = manifest("com.acme.pay", json!({}));
    assert!(serde_json::to_value(&m).unwrap().get("inbound").is_none());
    m.check_inbound().unwrap();
}

#[test]
fn verify_none_and_every_scheme_parse() {
    let none = with(stripe(), json!({ "verify": "none" }));
    let m = routes(vec![none]);
    m.check_inbound().unwrap();
    assert_eq!(m.inbound[0].verify, InboundVerify::None);
    assert_eq!(
        serde_json::to_value(&m.inbound[0]).unwrap()["verify"],
        json!("none")
    );
    let github = with(
        stripe(),
        json!({ "route": "github", "headers": ["x-github-delivery"], "verify": {
            "scheme": "hmac", "secrets": "s", "header": "x-hub-signature-256",
            "algorithm": "sha256", "encoding": "hex", "prefix": "sha256=" } }),
    );
    let svix = with(
        stripe(),
        json!({ "route": "svix", "headers": ["svix-id", "svix-timestamp"], "verify": {
            "scheme": "hmac", "secrets": "s", "header": "svix-signature", "algorithm": "sha256",
            "encoding": "base64", "prefix": "v1,", "key": "base64",
            "template": "{id}.{timestamp}.{body}", "idHeader": "svix-id",
            "timestampHeader": "svix-timestamp", "toleranceSecs": 300 } }),
    );
    let discord = with(
        stripe(),
        json!({ "route": "discord", "headers": ["x-signature-timestamp"], "verify": {
            "scheme": "ed25519", "secrets": "s", "header": "x-signature-ed25519",
            "timestampHeader": "x-signature-timestamp" } }),
    );
    let telegram = with(
        stripe(),
        json!({ "route": "telegram", "verify": {
            "scheme": "token", "secrets": "s", "header": "x-telegram-bot-api-secret-token" } }),
    );
    let slack = with(
        stripe(),
        json!({ "route": "slack", "verify": { "scheme": "slack", "secrets": "s" } }),
    );
    let m = routes(vec![github, svix, discord, telegram, slack]);
    m.check_inbound().unwrap();
    let svix = m.inbound_route("svix").unwrap().verify.scheme().unwrap();
    assert!(svix.has_replay_window());
    let github = m.inbound_route("github").unwrap().verify.scheme().unwrap();
    assert!(!github.has_replay_window());
}

#[test]
fn malformed_routes_are_refused_naming_why() {
    for (change, why) in [
        (json!({ "route": "Stripe" }), "a-z, 0-9"),
        (json!({ "route": "" }), "a-z, 0-9"),
        (json!({ "handler": "__secret" }), "not a method name"),
        (json!({ "methods": [] }), "at least one"),
        (json!({ "methods": ["CONNECT"] }), "not one of"),
        (json!({ "methods": ["POST", "POST"] }), "twice"),
        (json!({ "headers": ["Stripe-Signature"] }), "lowercase"),
        (json!({ "headers": ["a", "a"] }), "twice"),
        (json!({ "rate": "100/s" }), "above the platform's 600"),
        (json!({ "rate": "0/s" }), "<n>/s"),
        (json!({ "maxBodyBytes": 600_000 }), "maxBodyBytes"),
        (json!({ "maxBodyBytes": 0 }), "maxBodyBytes"),
        (json!({ "verify": "off" }), "verify is \"none\""),
        (json!({ "verify": { "scheme": "stripe" } }), "secrets"),
        (
            json!({ "verify": { "scheme": "rsa", "secrets": "s" } }),
            "rsa",
        ),
        (
            json!({ "verify": { "scheme": "stripe", "secrets": "s", "extra": 1 } }),
            "extra",
        ),
        (
            json!({ "verify": { "scheme": "token", "secrets": "s" } }),
            "one of them",
        ),
        (
            json!({ "verify": { "scheme": "token", "secrets": "s", "header": "a", "query": "b" } }),
            "one of them",
        ),
        (json!({ "mode": "write" }), "write"),
        (json!({ "unknown": true }), "unknown"),
    ] {
        let msg = refused(with(stripe(), change.clone()));
        assert!(msg.contains(why), "{change}: {msg}");
    }
}

/// A template signs the whole body, and its other parts come from headers the app sees.
#[test]
fn an_hmac_template_covers_the_body_and_names_listed_headers() {
    let hmac = |verify: Value, headers: Value| {
        with(
            stripe(),
            json!({ "headers": headers, "verify": crate::test_support::merged(
                json!({ "scheme": "hmac", "secrets": "s", "header": "x-sig",
                        "algorithm": "sha256", "encoding": "hex" }),
                verify,
            ) }),
        )
    };
    for (verify, headers, why) in [
        (
            json!({ "template": "{timestamp}" }),
            json!(["x-ts"]),
            "{body} once",
        ),
        (
            json!({ "template": "{body}{body}" }),
            json!([]),
            "{body} once",
        ),
        (
            json!({ "template": "{timestamp}.{body}" }),
            json!([]),
            "needs a timestampHeader",
        ),
        (
            json!({ "template": "{id}.{body}" }),
            json!([]),
            "needs an idHeader",
        ),
        (
            json!({ "template": "{nonce}{body}" }),
            json!([]),
            "only {body}",
        ),
        (
            json!({ "timestampHeader": "x-ts" }),
            json!([]),
            "not in the route's headers",
        ),
        (
            json!({ "toleranceSecs": 60 }),
            json!([]),
            "needs a timestampHeader",
        ),
        (
            json!({ "timestampHeader": "x-ts", "toleranceSecs": 3600 }),
            json!(["x-ts"]),
            "1 to 300",
        ),
    ] {
        let msg = refused(hmac(verify.clone(), headers));
        assert!(msg.contains(why), "{verify}: {msg}");
    }
    let ok = hmac(
        json!({ "template": "{timestamp}.{body}", "timestampHeader": "x-ts" }),
        json!(["x-ts"]),
    );
    routes(vec![ok]).check_inbound().unwrap();
}

#[test]
fn routes_are_bounded_and_named_once() {
    let many: Vec<Value> = (0..=crate::MAX_INBOUND_ROUTES)
        .map(|i| with(stripe(), json!({ "route": format!("r{i}") })))
        .collect();
    let err = routes(many).check_inbound().unwrap_err();
    assert!(err.to_string().contains("at most 16"), "{err}");
    let err = routes(vec![stripe(), stripe()])
        .check_inbound()
        .unwrap_err();
    assert!(err.to_string().contains("declared twice"), "{err}");
}
