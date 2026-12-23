//! Inbound routes: the HTTP routes a release lets the internet call, each handled by one of
//! its methods, and how the node checks a request's signature before the method runs
//! ([Inbound routes](https://calimero-network.github.io/core/protocol/inbound/)).
//!
//! A route is reached at `/{app}/{route}` on the package's backend host. The manifest names
//! what an installer sees: the route, its mode (`call` writes and is ordered on the leader,
//! `view` reads on any replica), the HTTP methods it takes, the request headers that reach
//! the app, and whether the node checks a signature (`verify`) or anyone may call it
//! (`verify: "none"`). [`BundleManifest::check_inbound`] refuses a declaration the node
//! would not serve, so a package that installs is one the node can run.

use std::collections::BTreeSet;
use std::fmt;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::BundleManifest;

/// The most routes one release declares.
pub const MAX_INBOUND_ROUTES: usize = 16;
/// The most request headers one route lets through to the app.
pub const MAX_INBOUND_HEADERS: usize = 32;
/// The most bytes of one request's body: the most a call's arguments take. A route may ask
/// for less (`maxBodyBytes`).
pub const MAX_INBOUND_BODY_BYTES: u64 = 512 * 1024;
/// The most requests a minute one instance's routes take on one node, all together; a route's
/// `rate` may ask for less, never more.
pub const INBOUND_RATE_PER_MINUTE: u32 = 600;
/// The most a timestamped signature may be off the node's clock, in seconds.
pub const MAX_INBOUND_TOLERANCE_SECS: u32 = 300;
/// The longest route name.
pub const MAX_ROUTE_NAME_BYTES: usize = 64;
/// The longest header name, handler or secret method name, prefix or template.
pub const MAX_INBOUND_FIELD_BYTES: usize = 256;
/// The HTTP methods a route may take.
pub const INBOUND_METHODS: [&str; 6] = ["GET", "HEAD", "POST", "PUT", "PATCH", "DELETE"];

/// One route a release declares.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct BundleInbound {
    /// The path segment after `/{app}/`: `a-z`, `0-9` and `-`, at most 64.
    pub route: String,
    /// The `#[app::inbound]` method (ABI name) that handles it.
    pub handler: String,
    /// `call` (a write, ordered on the leader) or `view` (a read on any replica).
    pub mode: InboundMode,
    /// The HTTP methods it takes, uppercase.
    pub methods: Vec<String>,
    /// The request headers that reach the app, lowercase; every other one is dropped.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub headers: Vec<String>,
    /// How the node checks a request before the handler runs, or `"none"`.
    pub verify: InboundVerify,
    /// A rate below the platform's: `"<n>/s"`, `"<n>/min"` or `"<n>/h"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rate: Option<String>,
    /// A body cap below [`MAX_INBOUND_BODY_BYTES`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_body_bytes: Option<u64>,
}

/// Whether a route writes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum InboundMode {
    /// A logged call, run on the app's leader.
    Call,
    /// A view, run on the replica that took the request; it writes nothing and calls out to
    /// nothing.
    View,
}

/// `verify`: a scheme the node checks, or `"none"`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InboundVerify {
    /// Anyone on the internet may call the route; the handler checks what it wants.
    None,
    /// The node checks the request with this scheme before the handler runs.
    Scheme(VerifyScheme),
}

impl InboundVerify {
    /// The scheme's name, `none` without one.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Scheme(s) => s.name(),
        }
    }

    /// The scheme, unless the route says `none`.
    #[must_use]
    pub const fn scheme(&self) -> Option<&VerifyScheme> {
        match self {
            Self::None => None,
            Self::Scheme(s) => Some(s),
        }
    }
}

impl Serialize for InboundVerify {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        match self {
            Self::None => s.serialize_str("none"),
            Self::Scheme(scheme) => scheme.serialize(s),
        }
    }
}

impl<'de> Deserialize<'de> for InboundVerify {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(d)?;
        match value {
            serde_json::Value::String(word) if word == "none" => Ok(Self::None),
            serde_json::Value::String(word) => Err(D::Error::custom(format!(
                "verify is \"none\" or an object naming a scheme, not {word:?}"
            ))),
            other => serde_json::from_value(other)
                .map(Self::Scheme)
                .map_err(D::Error::custom),
        }
    }
}

/// A signature check the node makes. Each names the `#[app::inbound_secret]` method
/// (`secrets`, its ABI name) that hands it the secret or key: one value, or two while the
/// sender rotates.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scheme", rename_all = "camelCase", deny_unknown_fields)]
pub enum VerifyScheme {
    /// An HMAC over a template of the raw body and named headers.
    #[serde(rename_all = "camelCase")]
    Hmac {
        secrets: String,
        /// The header carrying the signature.
        header: String,
        algorithm: HmacAlgorithm,
        encoding: SignatureEncoding,
        /// A prefix before the signature in the header (`sha256=`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        prefix: Option<String>,
        /// How the secret method's value is the key: its bytes (`raw`) or base64 of them,
        /// after an optional `whsec_` (Standard Webhooks).
        #[serde(default)]
        key: KeyEncoding,
        /// What is signed: `{body}`, with `{timestamp}` and `{id}` from the headers below.
        #[serde(default = "body_template")]
        template: String,
        /// The header with the time the sender signed at, Unix seconds.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp_header: Option<String>,
        /// The header with the event's id, for `{id}`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id_header: Option<String>,
        /// How far the timestamp may be from the node's clock; 300 s when a timestamp
        /// header is named.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        tolerance_secs: Option<u32>,
    },
    /// Stripe: `Stripe-Signature: t=<s>,v1=<hex HMAC-SHA256 of "<t>.<body>">`, `t` within
    /// five minutes.
    Stripe { secrets: String },
    /// Slack: `X-Slack-Signature: v0=<hex HMAC-SHA256 of "v0:<ts>:<body>">` with
    /// `X-Slack-Request-Timestamp`, within five minutes.
    Slack { secrets: String },
    /// An Ed25519 signature (hex) in `header` over `{timestamp}{body}`, against the public
    /// key (hex) the secret method answers.
    #[serde(rename_all = "camelCase")]
    Ed25519 {
        secrets: String,
        header: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timestamp_header: Option<String>,
    },
    /// A shared token in a header, or in a query parameter where the sender requires it,
    /// compared in constant time.
    #[serde(rename_all = "camelCase")]
    Token {
        secrets: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        header: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
    },
}

fn body_template() -> String {
    "{body}".to_owned()
}

impl VerifyScheme {
    /// The scheme's name, as `verify.scheme` writes it.
    #[must_use]
    pub const fn name(&self) -> &'static str {
        match self {
            Self::Hmac { .. } => "hmac",
            Self::Stripe { .. } => "stripe",
            Self::Slack { .. } => "slack",
            Self::Ed25519 { .. } => "ed25519",
            Self::Token { .. } => "token",
        }
    }

    /// The `#[app::inbound_secret]` method it reads.
    #[must_use]
    pub fn secrets(&self) -> &str {
        match self {
            Self::Hmac { secrets, .. }
            | Self::Stripe { secrets }
            | Self::Slack { secrets }
            | Self::Ed25519 { secrets, .. }
            | Self::Token { secrets, .. } => secrets,
        }
    }

    /// Whether it rejects a request signed too long ago: a scheme without a timestamp lets a
    /// captured request be sent again, which the app's dedupe answers.
    #[must_use]
    pub const fn has_replay_window(&self) -> bool {
        match self {
            Self::Stripe { .. } | Self::Slack { .. } => true,
            Self::Hmac {
                timestamp_header, ..
            }
            | Self::Ed25519 {
                timestamp_header, ..
            } => timestamp_header.is_some(),
            Self::Token { .. } => false,
        }
    }
}

/// The MAC of an `hmac` route.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum HmacAlgorithm {
    Sha1,
    Sha256,
    Sha512,
}

/// How a signature is written in its header.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SignatureEncoding {
    Hex,
    Base64,
}

/// How a secret method's value becomes an HMAC key.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum KeyEncoding {
    /// Its UTF-8 bytes.
    #[default]
    Raw,
    /// Base64 of the key, after an optional `whsec_` prefix.
    Base64,
}

/// Why [`BundleManifest::check_inbound`] refuses a declaration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InboundError {
    /// The route it is about, empty for the list as a whole.
    pub route: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for InboundError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.route.is_empty() {
            write!(f, "inbound: {}", self.message)
        } else {
            write!(f, "inbound route {:?}: {}", self.route, self.message)
        }
    }
}

impl std::error::Error for InboundError {}

/// Whether `name` is a route name: 1 to 64 of `a-z`, `0-9` and `-`, starting with a letter
/// or digit.
#[must_use]
pub fn is_route_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_ROUTE_NAME_BYTES
        && !name.starts_with('-')
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// Whether `name` is a header name a route may list: lowercase token characters.
#[must_use]
pub fn is_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_INBOUND_FIELD_BYTES
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"-_.".contains(&b))
}

fn is_method_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_INBOUND_FIELD_BYTES
        && !name.starts_with("__")
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// `"<n>/s"`, `"<n>/min"` or `"<n>/h"` as requests a minute (rounded up); `None` when it is
/// not one.
#[must_use]
pub fn rate_per_minute(rate: &str) -> Option<f64> {
    let (count, unit) = rate.split_once('/')?;
    if count.is_empty() || count.starts_with('0') || !count.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n: f64 = count.parse::<u32>().ok().map(f64::from)?;
    match unit {
        "s" => Some(n * 60.0),
        "min" => Some(n),
        "h" => Some(n / 60.0),
        _ => None,
    }
}

impl BundleInbound {
    fn check(&self) -> Result<(), String> {
        if !is_route_name(&self.route) {
            return Err("a route is 1 to 64 of a-z, 0-9 and -".into());
        }
        if !is_method_name(&self.handler) {
            return Err(format!("handler {:?} is not a method name", self.handler));
        }
        if self.methods.is_empty() {
            return Err("methods lists at least one HTTP method".into());
        }
        let mut methods = BTreeSet::new();
        for m in &self.methods {
            if !INBOUND_METHODS.contains(&m.as_str()) {
                return Err(format!(
                    "method {m:?} is not one of {}",
                    INBOUND_METHODS.join(", ")
                ));
            }
            if !methods.insert(m) {
                return Err(format!("method {m} is listed twice"));
            }
        }
        if self.headers.len() > MAX_INBOUND_HEADERS {
            return Err(format!("at most {MAX_INBOUND_HEADERS} headers"));
        }
        let mut headers = BTreeSet::new();
        for h in &self.headers {
            if !is_header_name(h) {
                return Err(format!("header {h:?} is not a lowercase header name"));
            }
            if !headers.insert(h.as_str()) {
                return Err(format!("header {h} is listed twice"));
            }
        }
        if let Some(rate) = &self.rate {
            let per_minute = rate_per_minute(rate)
                .ok_or_else(|| format!("rate {rate:?} is <n>/s, <n>/min or <n>/h, n > 0"))?;
            if per_minute > f64::from(INBOUND_RATE_PER_MINUTE) {
                return Err(format!(
                    "rate {rate} is above the platform's {INBOUND_RATE_PER_MINUTE} requests a minute per instance"
                ));
            }
        }
        if let Some(max) = self.max_body_bytes {
            if max == 0 || max > MAX_INBOUND_BODY_BYTES {
                return Err(format!(
                    "maxBodyBytes is 1 to {MAX_INBOUND_BODY_BYTES}, not {max}"
                ));
            }
        }
        match &self.verify {
            InboundVerify::None => Ok(()),
            InboundVerify::Scheme(s) => check_scheme(s, &headers),
        }
    }

    /// The most bytes of a request's body this route takes.
    #[must_use]
    pub fn body_cap(&self) -> u64 {
        self.max_body_bytes
            .unwrap_or(MAX_INBOUND_BODY_BYTES)
            .min(MAX_INBOUND_BODY_BYTES)
    }

    /// What the installer reads of it: who may call it.
    #[must_use]
    pub fn describe(&self) -> String {
        match &self.verify {
            InboundVerify::None => "Anyone on the internet; the app checks who".to_owned(),
            InboundVerify::Scheme(VerifyScheme::Stripe { .. }) => {
                "Signed by Stripe, checked by the node".to_owned()
            }
            InboundVerify::Scheme(VerifyScheme::Slack { .. }) => {
                "Signed by Slack, checked by the node".to_owned()
            }
            InboundVerify::Scheme(VerifyScheme::Token { .. }) => {
                "Holders of a shared token, checked by the node".to_owned()
            }
            InboundVerify::Scheme(s) => {
                format!("Signed ({}), checked by the node", s.name())
            }
        }
    }
}

fn check_scheme(scheme: &VerifyScheme, listed: &BTreeSet<&str>) -> Result<(), String> {
    if !is_method_name(scheme.secrets()) {
        return Err(format!(
            "verify.secrets {:?} is not a method name",
            scheme.secrets()
        ));
    }
    let header = |h: &str| -> Result<(), String> {
        if is_header_name(h) {
            Ok(())
        } else {
            Err(format!("header {h:?} is not a lowercase header name"))
        }
    };
    let named = |h: &Option<String>, what: &str| -> Result<(), String> {
        match h {
            Some(h) if !listed.contains(h.as_str()) => Err(format!(
                "verify.{what} {h} is not in the route's headers, so the app could not see what was signed"
            )),
            Some(h) => header(h),
            None => Ok(()),
        }
    };
    match scheme {
        VerifyScheme::Hmac {
            header: sig,
            prefix,
            template,
            timestamp_header,
            id_header,
            tolerance_secs,
            ..
        } => {
            header(sig)?;
            named(timestamp_header, "timestampHeader")?;
            named(id_header, "idHeader")?;
            if prefix
                .as_ref()
                .is_some_and(|p| p.len() > MAX_INBOUND_FIELD_BYTES)
            {
                return Err("verify.prefix is too long".into());
            }
            check_template(template, timestamp_header.is_some(), id_header.is_some())?;
            match (tolerance_secs, timestamp_header) {
                (Some(_), None) => Err("verify.toleranceSecs needs a timestampHeader".to_owned()),
                (Some(t), Some(_)) if *t == 0 || *t > MAX_INBOUND_TOLERANCE_SECS => Err(format!(
                    "verify.toleranceSecs is 1 to {MAX_INBOUND_TOLERANCE_SECS}"
                )),
                _ => Ok(()),
            }
        }
        VerifyScheme::Stripe { .. } | VerifyScheme::Slack { .. } => Ok(()),
        VerifyScheme::Ed25519 {
            header: sig,
            timestamp_header,
            ..
        } => {
            header(sig)?;
            named(timestamp_header, "timestampHeader")
        }
        VerifyScheme::Token {
            header: h, query, ..
        } => match (h, query) {
            (Some(h), None) => header(h),
            (None, Some(q)) if is_header_name(q) => Ok(()),
            (None, Some(q)) => Err(format!("verify.query {q:?} is not a parameter name")),
            _ => Err("verify takes a header or a query parameter, one of them".into()),
        },
    }
}

/// A template signs the whole body: a template without `{body}` would let anyone change it.
fn check_template(template: &str, timestamp: bool, id: bool) -> Result<(), String> {
    if template.len() > MAX_INBOUND_FIELD_BYTES {
        return Err("verify.template is too long".into());
    }
    if template.matches("{body}").count() != 1 {
        return Err(
            "verify.template holds {body} once: the signature covers the whole body".into(),
        );
    }
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        let after = &rest[open..];
        let close = after.find('}').ok_or("verify.template has an unclosed {")?;
        match &after[..=close] {
            "{body}" => {}
            "{timestamp}" if timestamp => {}
            "{id}" if id => {}
            "{timestamp}" => {
                return Err("verify.template's {timestamp} needs a timestampHeader".into())
            }
            "{id}" => return Err("verify.template's {id} needs an idHeader".into()),
            other => {
                return Err(format!(
                    "verify.template names {other}: only {{body}}, {{timestamp}} and {{id}}"
                ))
            }
        }
        rest = &after[close + 1..];
    }
    Ok(())
}

impl BundleManifest {
    /// The rules a node holds a release's `inbound` routes to at install: at most
    /// [`MAX_INBOUND_ROUTES`], each well formed ([`BundleInbound`]), no route named twice.
    /// Whether each handler and secret method is marked so in the ABI is the node's check.
    ///
    /// # Errors
    ///
    /// The first route that breaks a rule.
    pub fn check_inbound(&self) -> Result<(), InboundError> {
        let whole = |message: String| InboundError {
            route: String::new(),
            message,
        };
        if self.inbound.len() > MAX_INBOUND_ROUTES {
            return Err(whole(format!("at most {MAX_INBOUND_ROUTES} routes")));
        }
        let mut seen = BTreeSet::new();
        for r in &self.inbound {
            r.check().map_err(|message| InboundError {
                route: r.route.clone(),
                message,
            })?;
            if !seen.insert(r.route.as_str()) {
                return Err(InboundError {
                    route: r.route.clone(),
                    message: "declared twice".into(),
                });
            }
        }
        Ok(())
    }

    /// The route named `route`.
    #[must_use]
    pub fn inbound_route(&self, route: &str) -> Option<&BundleInbound> {
        self.inbound.iter().find(|r| r.route == route)
    }
}

#[cfg(test)]
mod tests;
