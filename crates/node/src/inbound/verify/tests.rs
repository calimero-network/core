//! Each scheme against vectors computed outside this code (Python's `hmac`, and the Standard
//! Webhooks example), with rotation, stale and future timestamps, and the signature limit.

use calimero_bundle::inbound::VerifyScheme;
use ed25519_dalek::Signer;
use serde_json::json;

use super::{check, Refusal, Signed, MAX_INBOUND_SIGNATURES};

const STRIPE_SECRET: &str = "whsec_test_secret";
const T: u64 = 1_700_000_000;
const BODY: &[u8] = br#"{"id":"evt_1","type":"checkout.session.completed"}"#;
/// HMAC-SHA256 of `"1700000000." ‖ BODY` under `STRIPE_SECRET`.
const STRIPE_V1: &str = "a13d4b1f9003bc2fb6c06224e878b6056185eaa50d40e1e7dc05517f8af41d7b";

fn scheme(v: serde_json::Value) -> VerifyScheme {
    serde_json::from_value(v).unwrap()
}

fn req<'a>(headers: &'a [(String, String)], body: &'a [u8], now: u64) -> Signed<'a> {
    Signed {
        headers,
        query: "",
        body,
        now_secs: now,
    }
}

fn h(pairs: &[(&str, &str)]) -> Vec<(String, String)> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
        .collect()
}

fn secrets(values: &[&str]) -> Vec<String> {
    values.iter().map(|v| (*v).to_owned()).collect()
}

#[test]
fn stripe_passes_its_vector_within_five_minutes_under_either_secret() {
    let stripe = scheme(json!({ "scheme": "stripe", "secrets": "s" }));
    let header = format!("t={T},v1={STRIPE_V1},v0=ignored");
    let hs = h(&[("stripe-signature", &header)]);
    let one = secrets(&[STRIPE_SECRET]);
    assert_eq!(check(&stripe, &req(&hs, BODY, T), &one), Ok(()));
    assert_eq!(check(&stripe, &req(&hs, BODY, T + 300), &one), Ok(()));
    assert_eq!(check(&stripe, &req(&hs, BODY, T - 300), &one), Ok(()));
    // Rotation: the old secret still passes beside the new one.
    let rotating = secrets(&["whsec_new", STRIPE_SECRET]);
    assert_eq!(check(&stripe, &req(&hs, BODY, T), &rotating), Ok(()));

    assert_eq!(
        check(&stripe, &req(&hs, BODY, T + 301), &one),
        Err(Refusal::StaleTimestamp)
    );
    assert_eq!(
        check(&stripe, &req(&hs, BODY, T - 301), &one),
        Err(Refusal::StaleTimestamp),
        "a time from the future is refused as well"
    );
    assert_eq!(
        check(&stripe, &req(&hs, b"{\"id\":\"evt_2\"}", T), &one),
        Err(Refusal::BadSignature),
        "another body"
    );
    assert_eq!(
        check(&stripe, &req(&hs, BODY, T), &secrets(&["whsec_other"])),
        Err(Refusal::BadSignature)
    );
    for bad in [
        "",
        "v1=abc",
        &format!("t={T}"),
        &format!("t=x,v1={STRIPE_V1}"),
    ] {
        let hs = h(&[("stripe-signature", bad)]);
        assert!(check(&stripe, &req(&hs, BODY, T), &one).is_err(), "{bad}");
    }
    assert_eq!(
        check(&stripe, &req(&[], BODY, T), &one),
        Err(Refusal::BadSignature)
    );
}

/// A header listing many signatures is tried for the first `MAX_INBOUND_SIGNATURES` only.
#[test]
fn a_header_of_many_signatures_is_cut_at_the_limit() {
    let stripe = scheme(json!({ "scheme": "stripe", "secrets": "s" }));
    let wrong = format!("v1={}", "00".repeat(32));
    let mut parts = vec![format!("t={T}")];
    parts.extend(std::iter::repeat_n(wrong, MAX_INBOUND_SIGNATURES));
    parts.push(format!("v1={STRIPE_V1}"));
    let hs = h(&[("stripe-signature", &parts.join(","))]);
    assert_eq!(
        check(&stripe, &req(&hs, BODY, T), &secrets(&[STRIPE_SECRET])),
        Err(Refusal::BadSignature)
    );
}

#[test]
fn slack_passes_its_vector_and_refuses_a_stale_timestamp() {
    let slack = scheme(json!({ "scheme": "slack", "secrets": "s" }));
    let body = b"token=xyzz0WbapA4vBCDEFasx0q6G&team_id=T1DC2JH3J";
    let secret = secrets(&["8f742231b10e8888abcd99yyyzzz85a5"]);
    let hs = h(&[
        ("x-slack-request-timestamp", "1531420618"),
        (
            "x-slack-signature",
            "v0=bca5eef5dd737ed259b428b18cd24f679baa18c3fc5f1cb2a6ac9f03e717969a",
        ),
    ]);
    assert_eq!(
        check(&slack, &req(&hs, body, 1_531_420_618), &secret),
        Ok(())
    );
    assert_eq!(
        check(&slack, &req(&hs, body, 1_531_420_618 + 3_600), &secret),
        Err(Refusal::StaleTimestamp)
    );
}

#[test]
fn hmac_reads_prefix_encoding_template_and_key_as_declared() {
    let github = scheme(json!({
        "scheme": "hmac", "secrets": "s", "header": "x-hub-signature-256",
        "algorithm": "sha256", "encoding": "hex", "prefix": "sha256=",
    }));
    let sig = "sha256=c934622b4a0b0a0e1d0cff0c5e554fba08f07873dc289c873e766df8920deaeb";
    let hs = h(&[("x-hub-signature-256", sig)]);
    assert_eq!(
        check(&github, &req(&hs, BODY, 0), &secrets(&["gh"])),
        Ok(())
    );
    assert_eq!(
        check(&github, &req(&hs, BODY, 0), &secrets(&["other"])),
        Err(Refusal::BadSignature)
    );

    // The Standard Webhooks example: `{id}.{timestamp}.{body}`, a base64 key after `whsec_`,
    // a base64 signature after `v1,`, one of several listed.
    let svix = scheme(json!({
        "scheme": "hmac", "secrets": "s", "header": "webhook-signature",
        "algorithm": "sha256", "encoding": "base64", "prefix": "v1,", "key": "base64",
        "template": "{id}.{timestamp}.{body}", "idHeader": "webhook-id",
        "timestampHeader": "webhook-timestamp",
    }));
    let body = br#"{"test": 2432232314}"#;
    let hs = h(&[
        ("webhook-id", "msg_p5jXN8AQM9LWM0D4loKWxJek"),
        ("webhook-timestamp", "1614265330"),
        (
            "webhook-signature",
            "v1,bm9wZQ== v1,g0hM9SsE+OTPJTGt/tmIKtSyZlE3uFJELVlNIOLJ1OE=",
        ),
    ]);
    let key = secrets(&["whsec_MfKQ9r8GKYqrTwjUPD8ILPZIo2LaLaSw"]);
    assert_eq!(check(&svix, &req(&hs, body, 1_614_265_330), &key), Ok(()));
    assert_eq!(
        check(&svix, &req(&hs, body, 1_614_265_330 + 301), &key),
        Err(Refusal::StaleTimestamp)
    );
}

#[test]
fn ed25519_checks_timestamp_and_body_against_the_public_key() {
    let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let public = hex::encode(key.verifying_key().to_bytes());
    let discord = scheme(json!({
        "scheme": "ed25519", "secrets": "s", "header": "x-signature-ed25519",
        "timestampHeader": "x-signature-timestamp",
    }));
    let ts = T.to_string();
    let mut signed = ts.as_bytes().to_vec();
    signed.extend_from_slice(BODY);
    let sig = hex::encode(key.sign(&signed).to_bytes());
    let hs = h(&[
        ("x-signature-ed25519", &sig),
        ("x-signature-timestamp", &ts),
    ]);
    assert_eq!(
        check(&discord, &req(&hs, BODY, T), &secrets(&[&public])),
        Ok(())
    );
    assert_eq!(
        check(&discord, &req(&hs, b"{}", T), &secrets(&[&public])),
        Err(Refusal::BadSignature)
    );
    let other = hex::encode(
        ed25519_dalek::SigningKey::from_bytes(&[8; 32])
            .verifying_key()
            .to_bytes(),
    );
    assert_eq!(
        check(&discord, &req(&hs, BODY, T), &secrets(&[&other])),
        Err(Refusal::BadSignature)
    );
}

#[test]
fn a_token_matches_its_header_or_query_exactly() {
    let header = scheme(json!({
        "scheme": "token", "secrets": "s", "header": "x-telegram-bot-api-secret-token",
    }));
    let hs = h(&[("x-telegram-bot-api-secret-token", "tok-1")]);
    assert_eq!(
        check(&header, &req(&hs, BODY, 0), &secrets(&["tok-1"])),
        Ok(())
    );
    for wrong in ["tok-", "tok-12", "TOK-1"] {
        assert_eq!(
            check(&header, &req(&hs, BODY, 0), &secrets(&[wrong])),
            Err(Refusal::BadSignature),
            "{wrong}"
        );
    }
    let query = scheme(json!({ "scheme": "token", "secrets": "s", "query": "clientState" }));
    let r = Signed {
        headers: &[],
        query: "a=1&clientState=s%2Fecret",
        body: BODY,
        now_secs: 0,
    };
    assert_eq!(check(&query, &r, &secrets(&["s/ecret"])), Ok(()));
}
