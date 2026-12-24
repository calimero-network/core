//! The signature checks the node makes before an inbound route's handler runs, one per
//! `verify.scheme` ([Node-checked signatures](https://calimero-network.github.io/core/protocol/inbound/#node-checked-signatures)).
//!
//! Each takes the request's headers (lowercase names), its raw body and query, the secret
//! method's values (one, or two while the sender rotates) and the node's clock, and answers
//! which refusal it is, if any. Nothing here logs: a secret, a signature or a body never
//! leaves this module.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use calimero_bundle::inbound::{HmacAlgorithm, KeyEncoding, SignatureEncoding, VerifyScheme};
use ring::hmac;
use subtle::ConstantTimeEq;

/// The most signatures one header may list (`v1=..,v1=..`): a header naming many cannot
/// multiply the MAC work.
pub const MAX_INBOUND_SIGNATURES: usize = 4;
/// How far a timestamped signature may be from the node's clock unless the route asks
/// for less.
pub const INBOUND_SIGNATURE_TOLERANCE_SECS: u64 = 300;

/// Why a check refused a request: each answers a stable code
/// ([Debugging a route](https://calimero-network.github.io/core/protocol/inbound/#debugging-a-route)).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// `401 BAD_SIGNATURE`: missing, malformed, or matching none of the secrets.
    BadSignature,
    /// `401 STALE_TIMESTAMP`: signed outside the tolerance, or with no readable time.
    StaleTimestamp,
}

impl Refusal {
    /// The code the refusal answers.
    #[must_use]
    pub const fn code(self) -> &'static str {
        match self {
            Self::BadSignature => "BAD_SIGNATURE",
            Self::StaleTimestamp => "STALE_TIMESTAMP",
        }
    }
}

/// What a check reads of a request.
pub struct Signed<'a> {
    /// Its headers as received, names lowercase.
    pub headers: &'a [(String, String)],
    /// Its raw query, without `?`.
    pub query: &'a str,
    /// Its raw body.
    pub body: &'a [u8],
    /// The node's clock, Unix seconds.
    pub now_secs: u64,
}

impl Signed<'_> {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.trim())
    }

    fn query(&self, name: &str) -> Option<String> {
        self.query.split('&').find_map(|pair| {
            let (k, v) = pair.split_once('=')?;
            (k == name).then(|| percent_decode(v))
        })
    }

    /// The timestamp in `header`, within `tolerance` seconds of the node's clock.
    fn fresh(&self, header: &str, tolerance: u64) -> Result<&str, Refusal> {
        let raw = self.header(header).ok_or(Refusal::StaleTimestamp)?;
        let at: u64 = raw.parse().map_err(|_| Refusal::StaleTimestamp)?;
        if self.now_secs.abs_diff(at) > tolerance {
            return Err(Refusal::StaleTimestamp);
        }
        Ok(raw)
    }
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'%' => {
                match bytes
                    .get(i + 1..i + 3)
                    .and_then(|h| std::str::from_utf8(h).ok())
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                {
                    Some(b) => {
                        out.push(b);
                        i += 3;
                        continue;
                    }
                    None => out.push(b'%'),
                }
            }
            b'+' => out.push(b' '),
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Whether the request passes `scheme` under any of `secrets`.
///
/// # Errors
///
/// The refusal: [`Refusal::StaleTimestamp`] before any MAC is computed, else
/// [`Refusal::BadSignature`].
pub fn check(scheme: &VerifyScheme, req: &Signed<'_>, secrets: &[String]) -> Result<(), Refusal> {
    match scheme {
        VerifyScheme::Stripe { .. } => stripe(req, secrets),
        VerifyScheme::Slack { .. } => slack(req, secrets),
        VerifyScheme::Hmac {
            header,
            algorithm,
            encoding,
            prefix,
            key,
            template,
            timestamp_header,
            id_header,
            tolerance_secs,
            ..
        } => {
            let timestamp = match timestamp_header {
                Some(h) => Some(req.fresh(
                    h,
                    tolerance_secs.map_or(INBOUND_SIGNATURE_TOLERANCE_SECS, u64::from),
                )?),
                None => None,
            };
            let id = match id_header {
                Some(h) => Some(req.header(h).ok_or(Refusal::BadSignature)?),
                None => None,
            };
            let signed = fill(template, req.body, timestamp, id);
            let raw = req.header(header).ok_or(Refusal::BadSignature)?;
            let raw = match prefix {
                Some(p) => raw.strip_prefix(p.as_str()).unwrap_or(raw),
                None => raw,
            };
            // A header may list several (Standard Webhooks: `v1,<sig> v1,<sig>`), each with
            // the prefix; at most `MAX_INBOUND_SIGNATURES` are tried.
            let candidates: Vec<Vec<u8>> = raw
                .split(' ')
                .filter(|s| !s.is_empty())
                .take(MAX_INBOUND_SIGNATURES)
                .filter_map(|s| {
                    let s = prefix
                        .as_deref()
                        .and_then(|p| s.strip_prefix(p))
                        .unwrap_or(s);
                    decode(*encoding, s)
                })
                .collect();
            let alg = match algorithm {
                HmacAlgorithm::Sha1 => hmac::HMAC_SHA1_FOR_LEGACY_USE_ONLY,
                HmacAlgorithm::Sha256 => hmac::HMAC_SHA256,
                HmacAlgorithm::Sha512 => hmac::HMAC_SHA512,
            };
            any_mac(alg, secrets, *key, &signed, &candidates)
        }
        VerifyScheme::Ed25519 {
            header,
            timestamp_header,
            ..
        } => {
            let timestamp = match timestamp_header {
                Some(h) => req.fresh(h, INBOUND_SIGNATURE_TOLERANCE_SECS)?,
                None => "",
            };
            let sig = req
                .header(header)
                .and_then(|s| hex::decode(s).ok())
                .and_then(|s| <[u8; 64]>::try_from(s).ok())
                .ok_or(Refusal::BadSignature)?;
            let sig = ed25519_dalek::Signature::from_bytes(&sig);
            let mut signed = timestamp.as_bytes().to_vec();
            signed.extend_from_slice(req.body);
            let passes = secrets.iter().any(|key| {
                hex::decode(key.trim())
                    .ok()
                    .and_then(|k| <[u8; 32]>::try_from(k).ok())
                    .and_then(|k| ed25519_dalek::VerifyingKey::from_bytes(&k).ok())
                    .is_some_and(|k| k.verify_strict(&signed, &sig).is_ok())
            });
            passes.then_some(()).ok_or(Refusal::BadSignature)
        }
        VerifyScheme::Token { header, query, .. } => {
            let got = match (header, query) {
                (Some(h), _) => req.header(h).map(str::to_owned),
                (None, Some(q)) => req.query(q),
                (None, None) => None,
            }
            .ok_or(Refusal::BadSignature)?;
            let passes = secrets.iter().fold(false, |hit, s| {
                hit | bool::from(s.as_bytes().ct_eq(got.as_bytes()))
            });
            passes.then_some(()).ok_or(Refusal::BadSignature)
        }
    }
}

/// `{body}`, `{timestamp}` and `{id}` of a template filled in; install made sure `{body}`
/// is there once and the others have their headers.
fn fill(template: &str, body: &[u8], timestamp: Option<&str>, id: Option<&str>) -> Vec<u8> {
    let mut out = Vec::with_capacity(template.len() + body.len());
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.extend_from_slice(rest[..open].as_bytes());
        let after = &rest[open..];
        let Some(close) = after.find('}') else {
            out.extend_from_slice(after.as_bytes());
            return out;
        };
        match &after[..=close] {
            "{body}" => out.extend_from_slice(body),
            "{timestamp}" => out.extend_from_slice(timestamp.unwrap_or_default().as_bytes()),
            "{id}" => out.extend_from_slice(id.unwrap_or_default().as_bytes()),
            other => out.extend_from_slice(other.as_bytes()),
        }
        rest = &after[close + 1..];
    }
    out.extend_from_slice(rest.as_bytes());
    out
}

fn decode(encoding: SignatureEncoding, text: &str) -> Option<Vec<u8>> {
    match encoding {
        SignatureEncoding::Hex => hex::decode(text).ok(),
        SignatureEncoding::Base64 => STANDARD.decode(text).ok(),
    }
}

fn key_bytes(encoding: KeyEncoding, secret: &str) -> Option<Vec<u8>> {
    match encoding {
        KeyEncoding::Raw => Some(secret.as_bytes().to_vec()),
        KeyEncoding::Base64 => STANDARD
            .decode(secret.strip_prefix("whsec_").unwrap_or(secret))
            .ok(),
    }
}

/// Whether one of `candidates` is the MAC of `signed` under one of `secrets`, each compared
/// in constant time (`ring::hmac::verify`).
fn any_mac(
    alg: hmac::Algorithm,
    secrets: &[String],
    key: KeyEncoding,
    signed: &[u8],
    candidates: &[Vec<u8>],
) -> Result<(), Refusal> {
    let mut passes = false;
    for secret in secrets {
        let Some(k) = key_bytes(key, secret) else {
            continue;
        };
        let k = hmac::Key::new(alg, &k);
        for sig in candidates {
            passes |= hmac::verify(&k, signed, sig).is_ok();
        }
    }
    passes.then_some(()).ok_or(Refusal::BadSignature)
}

/// Stripe: `Stripe-Signature: t=<t>,v1=<hex>[,v1=<hex>]..`, HMAC-SHA256 of `"<t>.<body>"`.
fn stripe(req: &Signed<'_>, secrets: &[String]) -> Result<(), Refusal> {
    let header = req
        .header("stripe-signature")
        .ok_or(Refusal::BadSignature)?;
    let mut t = None;
    let mut v1 = Vec::new();
    for part in header.split(',') {
        match part.trim().split_once('=') {
            Some(("t", v)) if t.is_none() => t = Some(v),
            Some(("v1", v)) if v1.len() < MAX_INBOUND_SIGNATURES => {
                if let Ok(sig) = hex::decode(v) {
                    v1.push(sig);
                }
            }
            _ => {}
        }
    }
    let t = t.ok_or(Refusal::BadSignature)?;
    let at: u64 = t.parse().map_err(|_| Refusal::StaleTimestamp)?;
    if req.now_secs.abs_diff(at) > INBOUND_SIGNATURE_TOLERANCE_SECS {
        return Err(Refusal::StaleTimestamp);
    }
    let mut signed = format!("{t}.").into_bytes();
    signed.extend_from_slice(req.body);
    any_mac(hmac::HMAC_SHA256, secrets, KeyEncoding::Raw, &signed, &v1)
}

/// Slack: `X-Slack-Signature: v0=<hex>` of `"v0:<ts>:<body>"`, `X-Slack-Request-Timestamp`
/// within five minutes.
fn slack(req: &Signed<'_>, secrets: &[String]) -> Result<(), Refusal> {
    let ts = req.fresh(
        "x-slack-request-timestamp",
        INBOUND_SIGNATURE_TOLERANCE_SECS,
    )?;
    let sig = req
        .header("x-slack-signature")
        .and_then(|s| s.strip_prefix("v0="))
        .and_then(|s| hex::decode(s).ok())
        .ok_or(Refusal::BadSignature)?;
    let mut signed = format!("v0:{ts}:").into_bytes();
    signed.extend_from_slice(req.body);
    any_mac(
        hmac::HMAC_SHA256,
        secrets,
        KeyEncoding::Raw,
        &signed,
        &[sig],
    )
}

#[cfg(test)]
mod tests;
