//! The account screens: `GET /account` on the node's own origin, where a person signs in with
//! their account's passkey and sees and changes what is theirs. No session opens: the sign-in
//! answers the page a key of its own ([`ManageGrants`]), held in this node's memory for
//! [`MANAGE_TTL`]. Every change is approved with a passkey on this page, as on the consent page
//! ([`crate::consent_page::page_principal`]).
//!
//! `POST /account/manage/{step}`: `begin`/`finish` sign in; with `{ key, .. }`, `model`, `passkey/*`,
//! `recovery`, `joint/accept`, `joint/approve`, `export` and `signout`.
//!
//! Spec: [The account screens](https://calimero-network.github.io/core/protocol/consent-page/#the-account-screens)

use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, LazyLock, Mutex, MutexGuard, PoisonError};

use axum::response::Response;
use calimero_identity::{b64url, from_b64url, random};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::{change, confirm_of, Change};
use crate::api::{manages_each, Principal};
use crate::consent_page::{
    answered, guarded, inline_page, page_principal, page_script, serve_page,
};
use crate::error::ApiError;
use crate::node::Node;
use crate::types::{now_secs, AppRecord, OrgRole};

pub const MANAGE_TTL: u64 = 15 * 60; // how long a sign-in lasts
pub const MAX_MANAGE_GRANTS: usize = 1_000; // sign-ins one node holds at once
pub const MAX_MANAGE_GRANTS_PER_ACCOUNT: usize = 8; // past it, the account's own oldest gives way
pub const MAX_LISTED_APPS: usize = 500; // apps the screens list
const MANAGE_KEY_BYTES: usize = 32; // the key the sign-in answers the page
const MAX_MANAGE_KEY_CHARS: usize = 64; // past base64url of the key

const PAGE_HTML: &str = include_str!("manage.html");
const PAGE_CSS: &str = include_str!("manage.css");
const PAGE_JS: &str = include_str!("manage.js");

/// The screens, under the account page's header and style.
static PAGE: LazyLock<(String, String)> = LazyLock::new(|| {
    let header = super::PAGE_HTML
        .split_once("<header")
        .and_then(|(_, rest)| rest.split_once("</header>"))
        .map(|(inner, _)| format!("<header{inner}</header>"))
        .unwrap_or_default();
    let style = format!(
        "{}\n{}\n{PAGE_CSS}",
        crate::consent_page::PAGE_CSS,
        super::PAGE_CSS
    );
    inline_page(
        &PAGE_HTML.replace("<!--HEADER-->", &header),
        &style,
        &page_script(PAGE_JS),
    )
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
        if key.len() > MAX_MANAGE_KEY_CHARS {
            return Err(signed_out());
        }
        let raw = from_b64url(key).map_err(|_| signed_out())?;
        self.open(now)
            .get(&calimero_identity::sha256(&raw))
            .map(|g| (g.account.clone(), g.credential.clone(), g.expires_at))
            .ok_or_else(signed_out)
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
    serve_page(true, &PAGE)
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
    match step {
        "begin" => answered(crate::api::account_page_manage_begin(node).await),
        "finish" => answered(finish(node, body).await),
        _ => keyed(node, step, body).await,
    }
}

/// The sign-in: the account's passkey on this origin, then a key for the page.
async fn finish(node: &Node, body: &[u8]) -> Result<Value, ApiError> {
    let body = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let (account, credential) = crate::api::account_page_manage_finish(node, body).await?;
    let (key, expires_at) = node
        .account_grants
        .insert(account.clone(), credential, now_secs());
    Ok(json!({ "key": key, "accountId": account, "expiresAt": expires_at }))
}

fn text<'a>(rest: &'a Map<String, Value>, field: &str) -> Result<&'a str, ApiError> {
    rest.get(field)
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| ApiError::bad_request("BAD_REQUEST", &format!("name the {field}")))
}

/// A step of a signed-in page; an export answers its stream, the rest JSON.
async fn keyed(node: &Arc<Node>, step: &str, body: &[u8]) -> Response {
    let (key, rest, p, expires_at) = match signed_in(node, body) {
        Ok(v) => v,
        Err(e) => return answered(Err(e)),
    };
    if step == "export" {
        let exported = async {
            let app = text(&rest, "app")?.to_owned();
            crate::api::export_app_as(Arc::clone(node), p, &app, confirm_of(&rest)?).await
        };
        return exported.await.map_or_else(|e| answered(Err(e)), guarded);
    }
    answered(
        async {
            let account = p.account()?;
            match step {
                "model" => {
                    let mut model = model(node, &account, expires_at);
                    model["joint"] = joint(node, &account)?;
                    Ok(model)
                }
                "passkey/begin" => change(node, &p, Change::PasskeyBegin, rest).await,
                "passkey/finish" => change(node, &p, Change::PasskeyFinish, rest).await,
                "recovery" => change(node, &p, Change::Recovery, rest).await,
                "passkey/remove" => {
                    let cred = text(&rest, "credentialId")?.to_owned();
                    crate::api::remove_passkey(node, &p, cred, confirm_of(&rest)?).await
                }
                "joint/accept" => {
                    let id = text(&rest, "account")?.to_owned();
                    crate::api::accept_joint_as(node, &p, id, confirm_of(&rest)?).await
                }
                "joint/approve" => {
                    let which = (text(&rest, "account")?, text(&rest, "action")?);
                    let confirm = confirm_of(&rest)?;
                    crate::api::approve_joint_as(node, p.clone(), which, confirm).await
                }
                "signout" => {
                    node.account_grants.end(&key);
                    Ok(json!({}))
                }
                _ => Err(ApiError::not_found("no such step")),
            }
        }
        .await,
    )
}

/// A signed-in page's key and fields, and the principal it acts as. The passkey it signed
/// in with, removed (here, on another node or by recovery), ends the sign-in.
fn signed_in(
    node: &Node,
    body: &[u8],
) -> Result<(String, Map<String, Value>, Principal, u64), ApiError> {
    let Keyed { key, rest } = serde_json::from_slice(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let (account, credential, expires_at) = node.account_grants.account(&key, now_secs())?;
    let held = node.sys(|s| {
        s.accounts
            .records
            .get(&account)
            .is_some_and(|a| a.passkeys.iter().any(|c| c.id == credential))
    });
    if !held {
        node.account_grants.end(&key);
        return Err(signed_out());
    }
    Ok((key, rest, page_principal(node, &account, None), expires_at))
}

fn signed_out() -> ApiError {
    ApiError::unauthenticated("signed out of the account screens; sign in again")
}

/// The person's joint accounts as the API lists them, each action with its app's name and, where
/// it hands something to an account, that account's: people choose names, so the page shows the
/// ids beside them.
fn joint(node: &Node, account: &str) -> Result<Value, ApiError> {
    let mut listed = crate::api::joint_accounts_of(node, account)?;
    let actions = listed
        .as_array_mut()
        .into_iter()
        .flatten()
        .filter_map(|item| item["actions"].as_array_mut())
        .flatten();
    node.sys(|s| {
        for action in actions {
            let named = |id: &Value| id.as_str().map(str::to_owned);
            let app = named(&action["subject"]);
            let app = app.and_then(|id| s.apps.records.get(&id).map(|a| a.name.clone()));
            let to = named(&action["args"]["to"]);
            let to = to.and_then(|id| s.accounts.records.get(&id).map(|a| a.name));
            action["appName"] = json!(app);
            action["toName"] = json!(to);
        }
    });
    Ok(listed)
}

/// What the screens show: the account, its passkeys, whether a recovery code is set, its
/// organizations, and the apps it owns or belongs to through one (at most
/// [`MAX_LISTED_APPS`]), each saying whether the person manages it (and so may export it).
fn model(node: &Node, account: &str, expires_at: u64) -> Value {
    let ((apps, names), mut shown) = node.sys(|s| {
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
        let apps: (Vec<AppRecord>, Vec<Option<String>>) = s
            .apps
            .records
            .values()
            .filter(|a| a.owner == account || member_of.contains(&a.org))
            .take(MAX_LISTED_APPS)
            .map(|a| {
                let org = s.orgs.records.get(&a.org);
                (a.clone(), org.map(|o| o.name.clone()))
            })
            .unzip();
        let shown = json!({
            "account": { "id": account, "name": acc.as_ref().map(|a| a.name.clone()) },
            "passkeys": passkeys,
            "recoveryCode": s.recovery.codes.values().any(|a| a == account),
            "orgs": orgs,
            "expiresAt": expires_at,
        });
        (apps, shown)
    });
    let manages = manages_each(node, &apps, account);
    let listed = apps.iter().zip(names).zip(manages);
    let listed = listed.map(|((a, org_name), manages)| {
        json!({
            "appId": a.app_id,
            "name": a.name,
            "org": a.org,
            "orgName": org_name,
            "manages": manages,
        })
    });
    shown["apps"] = listed.collect();
    shown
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

    /// A node holding the most sign-ins still takes one from a new account: the one closest to
    /// lapsing makes room.
    #[test]
    fn a_full_node_takes_a_new_sign_in_and_drops_the_oldest() {
        let grants = ManageGrants::default();
        let (first, _) = grants.insert("first".into(), "c".into(), 0);
        for i in 1..MAX_MANAGE_GRANTS {
            let _k = grants.insert(format!("acct{i}"), "c".into(), 1);
        }
        assert_eq!(grants.open(1).len(), MAX_MANAGE_GRANTS);
        let (new, _) = grants.insert("new".into(), "c".into(), 1);
        assert_eq!(grants.open(1).len(), MAX_MANAGE_GRANTS);
        assert!(grants.account(&first, 1).is_err(), "the oldest gave way");
        assert!(grants.account(&new, 1).is_ok());
    }

    #[test]
    fn a_sign_in_lapses_after_its_lifetime() {
        let grants = ManageGrants::default();
        let (key, expires_at) = grants.insert("alice".into(), "c".into(), 100);
        assert_eq!(expires_at, 100 + MANAGE_TTL);
        assert!(grants.account(&key, 100 + MANAGE_TTL - 1).is_ok());
        assert!(grants.account(&key, 100 + MANAGE_TTL).is_err());
    }

    #[test]
    fn a_key_past_its_length_is_signed_out() {
        let grants = ManageGrants::default();
        let (key, _) = grants.insert("alice".into(), "c".into(), 1);
        assert!(key.len() <= MAX_MANAGE_KEY_CHARS);
        assert!(grants.account(&key, 2).is_ok());
        let long = format!("{key}{}", "A".repeat(MAX_MANAGE_KEY_CHARS));
        assert!(grants.account(&long, 2).is_err());
    }
}
