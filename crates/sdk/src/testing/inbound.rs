//! Signed inbound requests for handler tests: the headers each scheme's sender writes, so a
//! test builds what Stripe, Slack or a generic HMAC sender would send
//! ([Webhooks](https://calimero-network.github.io/core/build/guides/webhooks/)).
//!
//! The node checks a route's signature before the handler runs; [`crate::testing::TestApp::inbound`]
//! runs the handler alone, so these are for routes whose handler checks for itself
//! (`verify = "none"`) and for tests that hand the handler what the node would.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;

use crate::inbound::{hmac, Hmac, InboundRequest};

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// `Stripe-Signature`'s value for `body` sent at `timestamp` (Unix seconds) under the
/// endpoint's signing secret: `t=<timestamp>,v1=<hex HMAC-SHA256 of "<timestamp>.<body>">`.
#[must_use]
pub fn stripe_signature(secret: &str, timestamp: u64, body: &[u8]) -> String {
    let mut signed = format!("{timestamp}.").into_bytes();
    signed.extend_from_slice(body);
    format!(
        "t={timestamp},v1={}",
        hex(&hmac(Hmac::Sha256, secret.as_bytes(), &signed))
    )
}

/// `X-Slack-Signature`'s value: `v0=<hex HMAC-SHA256 of "v0:<timestamp>:<body>">`; the
/// timestamp goes in `X-Slack-Request-Timestamp`.
#[must_use]
pub fn slack_signature(secret: &str, timestamp: u64, body: &[u8]) -> String {
    let mut signed = format!("v0:{timestamp}:").into_bytes();
    signed.extend_from_slice(body);
    format!(
        "v0={}",
        hex(&hmac(Hmac::Sha256, secret.as_bytes(), &signed))
    )
}

/// The hex HMAC-SHA256 of `body` under `secret`, as GitHub's `X-Hub-Signature-256` carries it
/// after `sha256=`.
#[must_use]
pub fn hmac_sha256_hex(secret: &[u8], body: &[u8]) -> String {
    hex(&hmac(Hmac::Sha256, secret, body))
}

/// The base64 HMAC-SHA256 of `body` under `secret`, as Shopify's `X-Shopify-Hmac-Sha256`
/// carries it.
#[must_use]
pub fn hmac_sha256_base64(secret: &[u8], body: &[u8]) -> String {
    STANDARD.encode(hmac(Hmac::Sha256, secret, body))
}

/// A `POST` on `route` with `body`, signed for Stripe under `secret` at `timestamp`, as the
/// node hands it on once it checked it (`verified` is `stripe`).
#[must_use]
pub fn stripe_request(route: &str, secret: &str, timestamp: u64, body: &[u8]) -> InboundRequest {
    InboundRequest {
        route: route.to_owned(),
        method: "POST".to_owned(),
        headers: vec![
            (
                "stripe-signature".to_owned(),
                stripe_signature(secret, timestamp, body),
            ),
            ("content-type".to_owned(), "application/json".to_owned()),
        ],
        body: body.to_vec(),
        verified: Some("stripe".to_owned()),
        ..InboundRequest::default()
    }
}
