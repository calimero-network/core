//! Inbound routes: an app's handler of a request from the internet on a route its release
//! declares ([Inbound routes](https://calimero-network.github.io/core/protocol/inbound/),
//! [Webhooks](https://calimero-network.github.io/core/build/guides/webhooks/)).
//!
//! A method marked `#[app::inbound]` takes one [`InboundRequest`] and answers an
//! [`InboundResponse`]; only the node's inbound layer runs it, as `Caller::Inbound`, after its
//! checks. A method marked `#[app::inbound_secret]` answers the secret (one value, or two
//! while a sender rotates) the node checks a route's signature with; nothing else reaches it.
//!
//! For senders the node does not check, a route says `verify = "none"` and the handler checks
//! for itself with [`verify_hmac`]. Senders retry, so the same event can arrive more than
//! once: [`first_delivery`] keeps the ids already applied.

use base64::engine::general_purpose::STANDARD;
use base64::Engine as _;
use serde::de::DeserializeOwned;
use serde::{Serialize, Serializer};
use serde_json::json;
use sha2::{Digest, Sha256, Sha512};

use crate::collections::UnorderedMap;
use crate::error::{AppError, Result};

/// The most bytes an answer's body may hold; the node refuses a larger one
/// (`MAX_INBOUND_RESPONSE_BYTES`).
pub const MAX_RESPONSE_BYTES: usize = 256 * 1024;

/// The response headers a handler may set; the node drops any other.
pub const RESPONSE_HEADERS: [&str; 5] = [
    "content-type",
    "location",
    "cache-control",
    "www-authenticate",
    "retry-after",
];

/// A request an inbound route took, as the node handed it on after its checks.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct InboundRequest {
    /// The route's name in the release's manifest.
    pub route: String,
    /// The HTTP method, uppercase.
    pub method: String,
    /// What follows `/{app}/{route}`: empty, or starting with `/`.
    pub path: String,
    /// The raw query, without `?`.
    pub query: String,
    /// The headers the route lists that the request carried, names lowercase.
    pub headers: Vec<(String, String)>,
    /// The raw body, exactly as sent.
    pub body: Vec<u8>,
    /// The scheme the node checked the signature with (`hmac`, `stripe`, `slack`,
    /// `ed25519`, `token`); none for a route that says `verify = "none"`. A scheme without a
    /// timestamp (`hmac` without one, `token`) does not stop a captured request from being
    /// sent again: dedupe on the event's id ([`first_delivery`]).
    pub verified: Option<String>,
}

impl InboundRequest {
    /// The request of this run; `NotInbound` in a run no inbound route started.
    ///
    /// # Errors
    ///
    /// `NotInbound` outside an inbound route's run.
    pub fn current() -> Result<Self> {
        crate::env::inbound().ok_or_else(|| AppError::new("NotInbound"))
    }

    /// The first value of header `name` (any case), if the route lists it and the request
    /// carried it.
    #[must_use]
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// The body as UTF-8 text.
    ///
    /// # Errors
    ///
    /// `BadBody` when it is not UTF-8.
    pub fn text(&self) -> Result<&str> {
        core::str::from_utf8(&self.body).map_err(|_| bad_body("the body is not UTF-8"))
    }

    /// The body as JSON.
    ///
    /// # Errors
    ///
    /// `BadBody` when it is not JSON of `T`'s shape.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|e| bad_body(&e.to_string()))
    }

    /// The body as `application/x-www-form-urlencoded` pairs, in order, decoded.
    ///
    /// # Errors
    ///
    /// `BadBody` when it is not UTF-8 or an escape is malformed.
    pub fn form(&self) -> Result<Vec<(String, String)>> {
        parse_pairs(self.text()?)
    }

    /// The query's pairs, in order, decoded.
    ///
    /// # Errors
    ///
    /// `BadBody` when an escape is malformed.
    pub fn query_pairs(&self) -> Result<Vec<(String, String)>> {
        parse_pairs(&self.query)
    }
}

fn bad_body(message: &str) -> AppError {
    AppError::with_fields("BadBody", json!({ "message": message }))
}

/// `a=1&b=x+y` as decoded pairs, `+` as a space.
fn parse_pairs(text: &str) -> Result<Vec<(String, String)>> {
    text.split('&')
        .filter(|p| !p.is_empty())
        .map(|pair| {
            let (k, v) = pair.split_once('=').unwrap_or((pair, ""));
            Ok((unescape(k)?, unescape(v)?))
        })
        .collect()
}

fn unescape(text: &str) -> Result<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' => {
                let hex = bytes
                    .get(i + 1..i + 3)
                    .and_then(|h| core::str::from_utf8(h).ok())
                    .and_then(|h| u8::from_str_radix(h, 16).ok())
                    .ok_or_else(|| bad_body("a malformed % escape"))?;
                out.push(hex);
                i += 2;
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8(out).map_err(|_| bad_body("an escape is not UTF-8"))
}

/// What a handler answers: a status, a few headers ([`RESPONSE_HEADERS`]) and a body of at
/// most [`MAX_RESPONSE_BYTES`]. The node adds its own headers and never lets the app set a
/// cookie.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboundResponse {
    /// The HTTP status, 200 to 599.
    pub status: u16,
    /// Headers from [`RESPONSE_HEADERS`].
    pub headers: Vec<(String, String)>,
    /// The body.
    pub body: Vec<u8>,
}

impl InboundResponse {
    /// `status` with no body.
    #[must_use]
    pub const fn status(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    /// `200` with no body.
    #[must_use]
    pub const fn ok() -> Self {
        Self::status(200)
    }

    /// `202`: the event is stored and its work goes on in an action, so the sender's
    /// deadline is met.
    #[must_use]
    pub const fn accepted() -> Self {
        Self::status(202)
    }

    /// `303` to `url`.
    #[must_use]
    pub fn redirect(url: &str) -> Self {
        Self::status(303).with_header("location", url)
    }

    /// `200` with `value` as JSON.
    ///
    /// # Errors
    ///
    /// `Encode` when `value` does not serialize.
    pub fn json<T: Serialize + ?Sized>(value: &T) -> Result<Self> {
        let body = crate::__private::encode(value)?;
        Ok(Self::ok()
            .with_header("content-type", "application/json")
            .with_body(body))
    }

    /// `200` with `text` as `text/plain`.
    #[must_use]
    pub fn text(text: &str) -> Self {
        Self::ok()
            .with_header("content-type", "text/plain; charset=utf-8")
            .with_body(text.as_bytes().to_vec())
    }

    /// The same answer with header `name` set to `value`.
    #[must_use]
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        self.headers
            .push((name.to_ascii_lowercase(), value.to_owned()));
        self
    }

    /// The same answer with `body`.
    #[must_use]
    pub fn with_body(mut self, body: Vec<u8>) -> Self {
        self.body = body;
        self
    }
}

/// The JSON the node reads a handler's answer from: `{"status", "headers": [[name, value]],
/// "body": base64}`.
impl Serialize for InboundResponse {
    fn serialize<S: Serializer>(&self, s: S) -> core::result::Result<S::Ok, S::Error> {
        json!({
            "status": self.status,
            "headers": self.headers,
            "body": STANDARD.encode(&self.body),
        })
        .serialize(s)
    }
}

/// A MAC algorithm [`verify_hmac`] takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hmac {
    /// HMAC-SHA256.
    Sha256,
    /// HMAC-SHA512.
    Sha512,
}

/// HMAC of `message` under `key`.
#[must_use]
pub fn hmac(algorithm: Hmac, key: &[u8], message: &[u8]) -> Vec<u8> {
    match algorithm {
        Hmac::Sha256 => hmac_with::<Sha256>(key, message, 64),
        Hmac::Sha512 => hmac_with::<Sha512>(key, message, 128),
    }
}

fn hmac_with<D: Digest>(key: &[u8], message: &[u8], block: usize) -> Vec<u8> {
    let mut k = if key.len() > block {
        D::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    k.resize(block, 0);
    let pad = |byte: u8| k.iter().map(|b| b ^ byte).collect::<Vec<u8>>();
    let mut inner = D::new();
    inner.update(pad(0x36));
    inner.update(message);
    let mut outer = D::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

/// Whether `signature` (raw MAC bytes) is the HMAC of `message` under `key`, compared in
/// constant time. Decode a hex or base64 header first; a sender's own scheme names which.
#[must_use]
pub fn verify_hmac(algorithm: Hmac, key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    constant_time_eq(&hmac(algorithm, key, message), signature)
}

/// Whether `a` and `b` are equal, in time that depends only on their lengths.
#[must_use]
pub fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Records `id` (a sender's event id) in `seen` with the time it arrived, and answers whether
/// it is new: `false` for a repeat, which a handler answers `200` without applying again.
/// Every sender retries; a handler that applies an event checks this first. Prune old ids
/// from `seen` in a timer when the sender's retry window has passed.
///
/// # Errors
///
/// A storage error from `seen`.
pub fn first_delivery(seen: &mut UnorderedMap<String, u64>, id: &str) -> Result<bool> {
    let id = id.to_owned();
    if seen.contains(&id)? {
        return Ok(false);
    }
    let _old = seen.insert(&id, &crate::env::time_now())?;
    Ok(true)
}

#[cfg(test)]
mod tests;
