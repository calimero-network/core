//! The holders a relay named, as core's Rust client keeps them: a request
//! about an organization or app goes to the node that holds it, not through
//! a node that relays it
//! ([Clients are sent to a holder](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-a-holder)).
//!
//! `SealedClient.request` asks [`subject`] what a request is about, sends it
//! to the holder [`Holders::get`] knows for that, and learns the holder the
//! answer names ([`named`]). A holder that cannot be reached or answers
//! `421` is forgotten, and the request goes to the node in use when
//! [`safe_to_resend`] says sending it twice is safe.

use std::collections::HashMap;
use std::sync::Mutex;

use serde_json::Value;

use super::sealed::{RawRequest, RawResponse};

/// The header a relayed answer names the nodes holding what it was about in
/// (comma-separated base URLs), core's `calimero_client::HOLDERS_HEADER`.
pub(crate) const HOLDERS_HEADER: &str = "x-calimero-holders";

/// Most organizations and apps whose holder is kept; past it, they are all
/// forgotten (core's `MAX_HOLDER_HINTS`).
pub(crate) const MAX_HOLDER_HINTS: usize = 1024;

/// What `req` is about, as its holder is kept: `org:{org}` for a route under
/// `orgs/{org}` or a `POST apps` whose body names `org`, `app:{app}` for one
/// under `apps/{app}`. `None` for any other.
pub(crate) fn subject(req: &RawRequest) -> Option<String> {
    let path = req.path.trim_start_matches('/');
    let path = path.split('?').next().unwrap_or_default();
    let mut parts = path.split('/');
    match (parts.next()?, parts.next()) {
        ("orgs", Some(org)) if !org.is_empty() => Some(format!("org:{org}")),
        ("apps", Some(app)) if !app.is_empty() => Some(format!("app:{app}")),
        ("apps", None) if req.method.eq_ignore_ascii_case("POST") => {
            match serde_json::from_slice::<Value>(&req.body).ok()? {
                Value::Object(b) => b
                    .get("org")
                    .and_then(Value::as_str)
                    .filter(|o| !o.is_empty())
                    .map(|o| format!("org:{o}")),
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether `req` may be sent to another node after one failed to answer it:
/// a read, or a call that carries its idempotency key and no passkey's
/// approval (`confirm`, whose challenge is single-use).
pub(crate) fn safe_to_resend(req: &RawRequest) -> bool {
    if req.method.eq_ignore_ascii_case("GET") || req.method.eq_ignore_ascii_case("HEAD") {
        return true;
    }
    matches!(
        serde_json::from_slice::<Value>(&req.body),
        Ok(Value::Object(b))
            if b.get("idempotencyKey").is_some_and(Value::is_string) && !b.contains_key("confirm")
    )
}

/// Whether `req`, which a holder failed to answer with `e`, goes to the node
/// in use: when sending it twice is safe, when nothing reached the holder
/// or it ran nothing (out of reach, `421 WRONG_NODE`), or when it refused
/// the credential (`401`: nothing ran) and the request carries no passkey's
/// approval, which the node in use's refresh can then answer.
pub(crate) fn resend_after(req: &RawRequest, e: &calimero_client::Error) -> bool {
    safe_to_resend(req)
        || super::recover::unreachable(e)
        || super::recover::wrong_node(e)
        || super::recover::unauthenticated(e)
            && !matches!(
                serde_json::from_slice::<Value>(&req.body),
                Ok(Value::Object(b)) if b.contains_key("confirm")
            )
}

/// The first holder `resp` names, without a trailing `/`; `None` when it
/// names none.
pub(crate) fn named(resp: &RawResponse) -> Option<String> {
    let (_, value) = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(HOLDERS_HEADER))?;
    value
        .split(',')
        .map(|u| u.trim().trim_end_matches('/'))
        .find(|u| u.starts_with("https://") || u.starts_with("http://"))
        .map(str::to_owned)
}

/// The holder known for each subject.
#[derive(Default)]
pub(crate) struct Holders(Mutex<HashMap<String, String>>);

impl Holders {
    fn map(&self) -> std::sync::MutexGuard<'_, HashMap<String, String>> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The holder known for `subject`.
    pub(crate) fn get(&self, subject: &str) -> Option<String> {
        self.map().get(subject).cloned()
    }

    /// Learn the holder `resp` names for `subject`; one that is `in_use`
    /// (the node the client is connected to) forgets it, and an answer that
    /// names none leaves what is known.
    pub(crate) fn learn(&self, subject: &str, resp: &RawResponse, in_use: &str) {
        let Some(url) = named(resp) else {
            return;
        };
        if url == in_use.trim_end_matches('/') {
            self.forget(subject);
            return;
        }
        let mut map = self.map();
        if map.len() >= MAX_HOLDER_HINTS && !map.contains_key(subject) {
            map.clear();
        }
        let _prev = map.insert(subject.to_owned(), url);
    }

    /// Send requests about `subject` to the node in use again, until a relay
    /// names its holders anew.
    pub(crate) fn forget(&self, subject: &str) {
        let _gone = self.map().remove(subject);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn req(method: &str, path: &str, body: &str) -> RawRequest {
        RawRequest {
            method: method.into(),
            path: path.into(),
            headers: vec![],
            body: body.as_bytes().to_vec(),
        }
    }

    fn answer(holders: Option<&str>) -> RawResponse {
        RawResponse {
            status: 200,
            headers: holders
                .map(|h| vec![("X-Calimero-Holders".to_owned(), h.to_owned())])
                .unwrap_or_default(),
            body: vec![],
        }
    }

    #[test]
    fn a_request_is_about_the_organization_or_app_its_route_or_body_names() {
        assert_eq!(
            subject(&req("GET", "/orgs/o1/members", "")),
            Some("org:o1".into())
        );
        assert_eq!(
            subject(&req("GET", "orgs/o1?x=1", "")),
            Some("org:o1".into())
        );
        assert_eq!(
            subject(&req("POST", "/apps/a1/intents", "{}")),
            Some("app:a1".into())
        );
        assert_eq!(
            subject(&req("POST", "/apps", r#"{"org":"o2"}"#)),
            Some("org:o2".into())
        );
        assert_eq!(subject(&req("POST", "/apps", r#"{"org":""}"#)), None);
        assert_eq!(subject(&req("GET", "/apps", "")), None);
        assert_eq!(subject(&req("GET", "/orgs", "")), None);
        assert_eq!(subject(&req("GET", "/auth/me", "")), None);
    }

    #[test]
    fn only_a_read_or_a_keyed_call_without_approval_is_sent_twice() {
        assert!(safe_to_resend(&req("GET", "/orgs/o1", "")));
        assert!(safe_to_resend(&req(
            "POST",
            "/apps/a/intents",
            r#"{"idempotencyKey":"k"}"#
        )));
        assert!(!safe_to_resend(&req("POST", "/apps/a/intents", "{}")));
        assert!(!safe_to_resend(&req(
            "POST",
            "/apps/a/intents",
            r#"{"idempotencyKey":"k","confirm":{}}"#
        )));
    }

    #[test]
    fn the_first_holder_named_is_kept_and_the_node_in_use_forgets_it() {
        let h = Holders::default();
        h.learn("org:o", &answer(None), "https://a");
        assert_eq!(h.get("org:o"), None);
        h.learn(
            "org:o",
            &answer(Some(" https://b/ , https://c")),
            "https://a",
        );
        assert_eq!(h.get("org:o"), Some("https://b".into()));
        // An answer naming none leaves what is known.
        h.learn("org:o", &answer(None), "https://a");
        assert_eq!(h.get("org:o"), Some("https://b".into()));
        // The node in use holds it now.
        h.learn("org:o", &answer(Some("https://a/")), "https://a/");
        assert_eq!(h.get("org:o"), None);
    }

    #[test]
    fn past_the_cap_every_holder_is_forgotten() {
        let h = Holders::default();
        for i in 0..MAX_HOLDER_HINTS {
            h.learn(&format!("org:{i}"), &answer(Some("https://b")), "https://a");
        }
        assert_eq!(h.get("org:0"), Some("https://b".into()));
        h.learn("org:new", &answer(Some("https://b")), "https://a");
        assert_eq!(h.get("org:0"), None);
        assert_eq!(h.get("org:new"), Some("https://b".into()));
    }
}
