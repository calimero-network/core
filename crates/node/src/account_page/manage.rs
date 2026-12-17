//! The account screens: `GET /account` on the node's own origin, where a person signs in with
//! their account's passkey and sees and changes what is theirs. No session opens: the sign-in
//! answers the page a key of its own ([`ManageGrants`]), held in this node's memory for
//! [`MANAGE_TTL`]. Every change is approved with a passkey on this page, as on the consent page
//! ([`crate::consent_page::page_principal`]).
//!
//! `POST /account/manage/begin` and `/finish` sign in; then, each with `{ key, … }`:
//! `model` (the account, its passkeys, whether a recovery code is set, its organizations and
//! the apps it belongs to), `passkey/begin` and `passkey/finish` (add one), `passkey/remove`,
//! `recovery` (set or replace the recovery code), `export` (a whole export of an instance the
//! person owns or administers: the stream `POST /apps/{app}/export` answers) and `signout`.
//!
//! Spec: [The account screens](https://calimero-network.github.io/core/protocol/consent-page/#the-account-screens)

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use axum::body::Body;
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use calimero_identity::{b64url, from_b64url, random};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use crate::consent_page::{guarded, page_principal};
use crate::error::ApiError;
use crate::node::Node;
use crate::types::{now_secs, OrgRole};

/// How long the account screens' sign-in lasts.
pub const MANAGE_TTL: u64 = 15 * 60;
/// The most account screens one node holds signed in at once.
pub const MAX_MANAGE_GRANTS: usize = 1_000;
/// The most account screens one account holds signed in at once: past it, its own oldest
/// gives way, so one account signing in again and again never signs anyone else out.
pub const MAX_MANAGE_GRANTS_PER_ACCOUNT: usize = 8;
/// The most apps the screens list.
pub const MAX_LISTED_APPS: usize = 500;
/// The bytes of the key the sign-in answers the page.
const MANAGE_KEY_BYTES: usize = 32;
/// The longest key text a post carries: past base64url of [`MANAGE_KEY_BYTES`].
const MAX_MANAGE_KEY_CHARS: usize = 64;

const PAGE_HTML: &str = include_str!("manage.html");
const PAGE_JS: &str = include_str!("manage.js");

/// The screens, under the account page's header and style, and the policy that allows exactly
/// those and its script by hash and nothing else.
static PAGE: LazyLock<(String, String)> = LazyLock::new(|| {
    let hash = |s: &str| {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(calimero_identity::sha256(s.as_bytes()))
    };
    let style = format!("{}\n{}", crate::consent_page::PAGE_CSS, super::PAGE_CSS);
    let header = super::PAGE_HTML
        .split_once("<header")
        .and_then(|(_, rest)| rest.split_once("</header>"))
        .map(|(inner, _)| format!("<header{inner}</header>"))
        .unwrap_or_default();
    let html = PAGE_HTML
        .replace("<!--HEADER-->", &header)
        .replace("/*STYLE*/", &style)
        .replace("/*SCRIPT*/", PAGE_JS);
    let csp = format!(
        "default-src 'none'; script-src 'sha256-{}'; style-src 'sha256-{}'; connect-src 'self'; \
         img-src 'none'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        hash(PAGE_JS),
        hash(&style)
    );
    (html, csp)
});

/// An account signed in on the screens.
struct Grant {
    account: String,
    /// The passkey the screens signed in with: removed, the sign-in ends with it.
    credential: String,
    expires_at: u64,
}

/// The account screens signed in on this node, by the SHA-256 of their key.
#[derive(Default)]
pub struct ManageGrants {
    open: Mutex<HashMap<[u8; 32], Grant>>,
}

impl ManageGrants {
    fn open(&self, now: u64) -> MutexGuard<'_, HashMap<[u8; 32], Grant>> {
        let mut open = self.open.lock().unwrap_or_else(PoisonError::into_inner);
        open.retain(|_, g| g.expires_at > now);
        open
    }

    /// A new key for `account`, signed in with passkey `credential`, within
    /// [`MAX_MANAGE_GRANTS_PER_ACCOUNT`] (the account's own oldest makes room) and
    /// [`MAX_MANAGE_GRANTS`] (the one closest to lapsing makes room).
    fn insert(&self, account: String, credential: String, now: u64) -> (String, u64) {
        let key = random::<MANAGE_KEY_BYTES>();
        let expires_at = now + MANAGE_TTL;
        let mut open = self.open(now);
        let oldest = |open: &HashMap<[u8; 32], Grant>, own: bool| {
            open.iter()
                .filter(|(_, g)| !own || g.account == account)
                .min_by_key(|(_, g)| g.expires_at)
                .map(|(k, _)| *k)
        };
        let own = open.values().filter(|g| g.account == account).count();
        let displaced = if own >= MAX_MANAGE_GRANTS_PER_ACCOUNT {
            oldest(&open, true)
        } else if open.len() >= MAX_MANAGE_GRANTS {
            oldest(&open, false)
        } else {
            None
        };
        if let Some(k) = displaced {
            let _displaced = open.remove(&k);
        }
        let _prev = open.insert(
            calimero_identity::sha256(&key),
            Grant {
                account,
                credential,
                expires_at,
            },
        );
        (b64url(&key), expires_at)
    }

    /// The account `key` signed in, the passkey it signed in with and when it lapses, unless
    /// it lapsed or signed out.
    fn account(&self, key: &str, now: u64) -> Result<(String, String, u64), ApiError> {
        let gone = || ApiError::unauthenticated("signed out of the account screens; sign in again");
        if key.len() > MAX_MANAGE_KEY_CHARS {
            return Err(gone());
        }
        let raw = from_b64url(key).map_err(|_| gone())?;
        self.open(now)
            .get(&calimero_identity::sha256(&raw))
            .map(|g| (g.account.clone(), g.credential.clone(), g.expires_at))
            .ok_or_else(gone)
    }

    fn end(&self, key: &str) {
        if let Ok(raw) = from_b64url(key) {
            let _gone = self
                .open(now_secs())
                .remove(&calimero_identity::sha256(&raw));
        }
    }
}

/// `GET /account`: the screens, static, the same bytes for everyone.
pub(super) fn page() -> Response {
    let (html, csp) = &*PAGE;
    let mut resp = Response::new(Body::from(html.clone()));
    *resp.status_mut() = StatusCode::OK;
    let h = resp.headers_mut();
    let _prev = h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    if let Ok(v) = HeaderValue::from_str(csp) {
        let _prev = h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    guarded(resp)
}

/// What a post after the sign-in carries: the page's key, and the step's own fields.
#[derive(Deserialize)]
struct Keyed {
    key: String,
    #[serde(flatten)]
    rest: Map<String, Value>,
}

/// `POST /account/manage/{step}` from the page itself.
pub(super) async fn post(node: &Arc<Node>, step: &str, body: &[u8]) -> Response {
    let answer = match step {
        "begin" => crate::api::account_page_manage_begin(node).await,
        "finish" => finish(node, body).await,
        _ => return keyed(node, step, body).await,
    };
    guarded(match answer {
        Ok(v) => Json(v).into_response(),
        Err(e) => e.into_response(),
    })
}

fn json_body(body: &[u8]) -> Result<Value, ApiError> {
    serde_json::from_slice(body).map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))
}

/// The sign-in: the account's passkey on this origin, then a key for the page.
async fn finish(node: &Node, body: &[u8]) -> Result<Value, ApiError> {
    let (account, credential) =
        crate::api::account_page_manage_finish(node, json_body(body)?).await?;
    let (key, expires_at) = node
        .account_grants
        .insert(account.clone(), credential, now_secs());
    Ok(json!({ "key": key, "accountId": account, "expiresAt": expires_at }))
}

/// A step's `confirm` (a passkey's answer to the node's `412`), when it carries one.
fn confirm_of<T: serde::de::DeserializeOwned>(
    rest: &Map<String, Value>,
) -> Result<Option<T>, ApiError> {
    match rest.get("confirm") {
        None | Some(Value::Null) => Ok(None),
        Some(c) => serde_json::from_value(c.clone())
            .map(Some)
            .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string())),
    }
}

fn text<'a>(rest: &'a Map<String, Value>, field: &str) -> Result<&'a str, ApiError> {
    rest.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("BAD_REQUEST", &format!("name the {field}")))
}

/// A step of a signed-in page.
async fn keyed(node: &Arc<Node>, step: &str, body: &[u8]) -> Response {
    let answer = async {
        let Keyed { key, rest } = serde_json::from_slice(body)
            .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
        let (account, credential, expires_at) = node.account_grants.account(&key, now_secs())?;
        // The passkey it signed in with, removed (here, on another node or by recovery), or
        // the account gone, ends the sign-in.
        let held = node.sys(|s| {
            s.accounts
                .records
                .get(&account)
                .is_some_and(|a| a.passkeys.iter().any(|c| c.id == credential))
        });
        if !held {
            node.account_grants.end(&key);
            return Err(ApiError::unauthenticated(
                "signed out of the account screens; sign in again",
            ));
        }
        let p = page_principal(node, &account, None);
        match step {
            "model" => Ok(model(node, &account, expires_at)),
            "passkey/begin" => crate::api::account_page_add_passkey_begin(node, &p).await,
            "passkey/finish" => {
                crate::api::account_page_add_passkey_finish(node, &p, Value::Object(rest)).await
            }
            "passkey/remove" => {
                let cred = text(&rest, "credentialId")?.to_owned();
                crate::api::remove_passkey(node, &p, cred, confirm_of(&rest)?).await
            }
            "recovery" => crate::api::set_recovery_code(node, &p, confirm_of(&rest)?).await,
            "export" => {
                let app = text(&rest, "app")?.to_owned();
                return crate::api::export_app_as(Arc::clone(node), p, &app, confirm_of(&rest)?)
                    .await
                    .map(Err);
            }
            "signout" => {
                node.account_grants.end(&key);
                Ok(json!({}))
            }
            _ => Err(ApiError::not_found("no such step")),
        }
        .map(Ok)
    }
    .await;
    guarded(match answer {
        Ok(Ok(v)) => Json(v).into_response(),
        // An export's stream, as `POST /apps/{app}/export` answers it.
        Ok(Err(stream)) => stream,
        Err(e) => e.into_response(),
    })
}

/// What the screens show: the account, its passkeys, whether a recovery code is set, its
/// organizations, and the apps it owns or belongs to through one (at most
/// [`MAX_LISTED_APPS`]), each saying whether the person manages it (and so may export it).
fn model(node: &Node, account: &str, expires_at: u64) -> Value {
    node.sys(|s| {
        let acc = s.accounts.records.get(account);
        let passkeys: Vec<Value> = acc
            .as_ref()
            .map(|a| {
                a.passkeys
                    .iter()
                    .map(|c| {
                        let times = a.passkey_times.get(&c.id);
                        json!({
                            "id": c.id,
                            "label": a.passkey_labels.get(&c.id),
                            "addedAt": times.and_then(|t| t.added_at),
                            "lastSignInAt": times.and_then(|t| t.last_sign_in_at),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let mut member_of = BTreeSet::new();
        let orgs: Vec<Value> = s
            .orgs
            .records
            .values()
            .filter_map(|o| {
                let role = o.role(account)?;
                if role >= OrgRole::Member {
                    let _new = member_of.insert(o.org_id.clone());
                }
                Some(json!({
                    "orgId": o.org_id,
                    "name": o.name,
                    "role": role,
                    "personal": o.personal,
                }))
            })
            .collect();
        let apps: Vec<Value> = s
            .apps
            .records
            .values()
            .filter(|a| a.owner == account || member_of.contains(&a.org))
            .take(MAX_LISTED_APPS)
            .map(|a| {
                let org = s.orgs.records.get(&a.org);
                json!({
                    "appId": a.app_id,
                    "name": a.name,
                    "org": a.org,
                    "orgName": org.map(|o| o.name.clone()),
                    "manages": s.manages_app(a, account, org),
                })
            })
            .collect();
        json!({
            "account": { "id": account, "name": acc.as_ref().map(|a| a.name.clone()) },
            "passkeys": passkeys,
            "recoveryCode": s.recovery.codes.values().any(|a| a == account),
            "orgs": orgs,
            "apps": apps,
            "expiresAt": expires_at,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One account signing in again and again displaces only its own sign-ins, never another
    /// account's, however full the pool.
    #[test]
    fn one_account_signing_in_again_and_again_signs_no_one_else_out() {
        let grants = ManageGrants::default();
        let (alice, _) = grants.insert("alice".into(), "a".into(), 1);
        for _ in 0..MAX_MANAGE_GRANTS + 10 {
            let _k = grants.insert("mallory".into(), "m".into(), 2);
        }
        assert!(grants.account(&alice, 3).is_ok(), "alice stays signed in");
        let mallory = grants
            .open(3)
            .values()
            .filter(|g| g.account == "mallory")
            .count();
        assert_eq!(mallory, MAX_MANAGE_GRANTS_PER_ACCOUNT);
    }
}
