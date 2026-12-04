//! The consent page's public link kinds, `createPublicLink` and `revokePublicLink`: what an
//! app's frontend, refused `/apps/{app}/public-links` (a package-bound session), asks the
//! person to approve for its own instance.
//!
//! Each is judged at request time with the route's own checks
//! ([`crate::api::may_create_public_link`], [`crate::api::may_revoke_public_link`]), so nobody
//! approves what the route would refuse; approving runs the route's function
//! ([`crate::api::create_public_link`], [`crate::api::revoke_public_link`]) as the person, which
//! judges again on fresh state and logs exactly the API's entry with the API's consent. No log
//! command or field is new; the link's token reaches the app that asked over the sealed
//! `/result`, never in the page's answer.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{plain_date, Acted};
use crate::api::{
    create_public_link, may_create_public_link, may_revoke_public_link, revoke_public_link,
    ConfirmBody, Principal, PublicLinkBody,
};
use crate::error::ApiError;
use crate::node::Node;
use crate::types::now_secs;

/// The longest app id or link key a public link request may name.
pub const MAX_LINK_SUBJECT_BYTES: usize = 128;
/// The longest label a public link request may carry, in bytes (the route counts characters).
const MAX_LINK_LABEL_BYTES: usize = 256;

/// `createPublicLink`: a public link of one instance, as `POST /apps/{app}/public-links`
/// takes it.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CreatePublicLinkSubject {
    app: String,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    expires_at: Option<u64>,
    #[serde(default)]
    rate_per_minute: Option<u32>,
}

/// `revokePublicLink`: one of an instance's public links, by its key.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RevokePublicLinkSubject {
    app: String,
    link: String,
}

/// What approving a public link request does.
#[derive(Clone, Debug)]
pub(super) enum LinkAction {
    Create {
        app: String,
        label: Option<String>,
        expires_at: Option<u64>,
        rate_per_minute: Option<u32>,
    },
    Revoke {
        app: String,
        link: String,
    },
}

fn bounded(what: &str, v: &str) -> Result<(), ApiError> {
    if v.is_empty() || v.len() > MAX_LINK_SUBJECT_BYTES {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("subject.{what} is 1 to {MAX_LINK_SUBJECT_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// The instance's name as the page shows it.
fn app_name(app: &crate::types::AppRecord) -> String {
    if app.name.is_empty() {
        app.app_id.clone()
    } else {
        app.name.clone()
    }
}

/// A `createPublicLink` request: the route's checks, then the sheet.
pub(super) async fn create_request(
    node: &Node,
    p: &Principal,
    account: &str,
    subject: CreatePublicLinkSubject,
) -> Result<(LinkAction, Value), ApiError> {
    bounded("app", &subject.app)?;
    if subject
        .label
        .as_ref()
        .is_some_and(|l| l.len() > MAX_LINK_LABEL_BYTES)
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "a label is one line of at most 64 characters",
        ));
    }
    let app_id = node.canonical_app_id(&subject.app);
    let app = may_create_public_link(node, account, &app_id).await?;
    p.within(node, &app)?;
    let name = app_name(&app);
    let rate = subject
        .rate_per_minute
        .unwrap_or(crate::system::DEFAULT_PUBLIC_LINK_RATE);
    let until = match subject.expires_at {
        Some(at) if at <= now_secs() => {
            return Err(ApiError::bad_request(
                "BAD_REQUEST",
                "expiresAt is in the past",
            ))
        }
        Some(at) => format!("until {}", plain_date(at)),
        None => "until it is revoked".to_owned(),
    };
    let points = vec![
        format!("Anyone who has the link can open what {name} makes public, without an account, {until}."),
        format!("Each visitor can make up to {rate} requests a minute through it."),
        "The app that sent you here receives the link, to share it.".to_owned(),
        "You, or whoever manages the app's access, can revoke it.".to_owned(),
    ];
    let model = json!({
        "kind": "createPublicLink",
        "scope": { "kind": "app", "app": app.app_id, "name": name, "org": app.org },
        "headline": format!("Make a public link of {name}"),
        "title": format!("Make a public link of {name}"),
        "points": points,
        "attention": [],
        "before": "Until you approve, no link exists and nobody without access can open anything.",
        "after": format!("Once you approve, anyone with the link can open what {name} makes public."),
        "notes": [],
        "publicLink": {
            "app": app.app_id,
            "label": subject.label,
            "expiresAt": subject.expires_at,
            "ratePerMinute": rate,
        },
    });
    Ok((
        LinkAction::Create {
            app: app.app_id,
            label: subject.label,
            expires_at: subject.expires_at,
            rate_per_minute: subject.rate_per_minute,
        },
        model,
    ))
}

/// A `revokePublicLink` request: the route's checks, then the sheet.
pub(super) async fn revoke_request(
    node: &Node,
    p: &Principal,
    account: &str,
    subject: RevokePublicLinkSubject,
) -> Result<(LinkAction, Value), ApiError> {
    bounded("app", &subject.app)?;
    bounded("link", &subject.link)?;
    let app_id = node.canonical_app_id(&subject.app);
    let app = may_revoke_public_link(node, account, &app_id, &subject.link).await?;
    p.within(node, &app)?;
    let name = app_name(&app);
    let model = json!({
        "kind": "revokePublicLink",
        "scope": { "kind": "app", "app": app.app_id, "name": name, "org": app.org },
        "headline": format!("Revoke a public link of {name}"),
        "title": format!("Revoke a public link of {name}"),
        "points": [
            "Nobody can open anything through this link any more, from the next request.",
            "Whatever was shared with it stops opening.",
        ],
        "attention": [],
        "before": "Until you approve, the link keeps working.",
        "after": "Once you approve, the link stops working for good.",
        "notes": [],
        "publicLink": { "app": app.app_id, "link": subject.link },
    });
    Ok((
        LinkAction::Revoke {
            app: app.app_id,
            link: subject.link,
        },
        model,
    ))
}

/// Run the route as the person.
pub(super) async fn act(
    node: &Node,
    p: &Principal,
    a: &LinkAction,
    confirm: Option<ConfirmBody>,
) -> Result<Acted, ApiError> {
    match a {
        LinkAction::Create {
            app,
            label,
            expires_at,
            rate_per_minute,
        } => {
            let made = create_public_link(
                node,
                p,
                app.clone(),
                PublicLinkBody {
                    label: label.clone(),
                    expires_at: *expires_at,
                    rate_per_minute: *rate_per_minute,
                    confirm,
                },
            )
            .await?;
            // The token goes to the app that asked, over the sealed `/result`, never in the
            // page's answer, which travels in the clear.
            Ok(Acted {
                shown: json!({ "app": app }),
                outcome: Some(json!({ "link": made.0.link, "token": made.0.token })),
            })
        }
        LinkAction::Revoke { app, link } => {
            let _done = revoke_public_link(node, p, app.clone(), link.clone(), confirm).await?;
            Ok(Acted {
                shown: json!({ "app": app }),
                outcome: Some(json!({ "app": app, "link": link })),
            })
        }
    }
}
