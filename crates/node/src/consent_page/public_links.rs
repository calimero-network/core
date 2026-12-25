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
    create_public_link, may_create_public_link, may_revoke_public_link, public_link_body_terms,
    public_link_terms, revoke_public_link, ConfirmBody, Principal, PublicLinkBody,
};
use crate::error::ApiError;
use crate::node::Node;
use crate::types::now_secs;

/// The longest app id or link key a public link request may name.
pub const MAX_LINK_SUBJECT_BYTES: usize = 128;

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
    /// The largest byte body one visitor's call may send through the link (absent or 0: none).
    #[serde(default)]
    max_body_bytes: Option<u64>,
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
        max_body_bytes: Option<u64>,
    },
    Revoke {
        app: String,
        link: String,
    },
}

pub(super) fn bounded(what: &str, v: &str) -> Result<(), ApiError> {
    if v.is_empty() || v.len() > MAX_LINK_SUBJECT_BYTES {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            &format!("subject.{what} is 1 to {MAX_LINK_SUBJECT_BYTES} bytes"),
        ));
    }
    Ok(())
}

/// `bytes` as the page says it: whole MiB or KiB where it is one, else bytes.
fn plain_bytes(bytes: u64) -> String {
    match bytes {
        b if b % (1 << 20) == 0 => format!("{} MiB", b >> 20),
        b if b % (1 << 10) == 0 => format!("{} KiB", b >> 10),
        1 => "1 byte".to_owned(),
        b => format!("{b} bytes"),
    }
}

/// The instance's name as the page shows it.
pub(super) fn app_name(app: &crate::types::AppRecord) -> String {
    if app.name.is_empty() {
        app.app_id.clone()
    } else {
        app.name.clone()
    }
}

/// The instance `app_id`, if the asking session may name it at all ([`Principal::within`]):
/// judged before the route's own checks, so a frontend learns nothing past `404` of another
/// package's instance, as an upgrade request.
async fn own_instance(
    node: &Node,
    p: &Principal,
    app_id: &str,
) -> Result<crate::types::AppRecord, ApiError> {
    let app = node.app(app_id).await?;
    p.within(node, &app)?;
    Ok(app)
}

/// A `createPublicLink` request: the route's checks, then the sheet.
pub(super) async fn create_request(
    node: &Node,
    p: &Principal,
    account: &str,
    subject: CreatePublicLinkSubject,
) -> Result<(LinkAction, Value), ApiError> {
    bounded("app", &subject.app)?;
    let app_id = node.canonical_app_id(&subject.app);
    let app = own_instance(node, p, &app_id).await?;
    let app = may_create_public_link(node, account, &app.app_id).await?;
    let name = app_name(&app);
    let rate = public_link_terms(
        subject.label.as_deref(),
        subject.expires_at,
        subject.rate_per_minute,
        now_secs(),
    )?;
    let max_body_bytes = public_link_body_terms(node, subject.max_body_bytes)?;
    let until = subject.expires_at.map_or_else(
        || "until it is revoked".to_owned(),
        |at| format!("until {}", plain_date(at)),
    );
    // The page's main view shows the first two points: who can open it, and that the app
    // gets the link under the label the passkey signs.
    let receives = subject.label.as_ref().map_or_else(
        || "The app that sent you here receives the link, to share it.".to_owned(),
        |label| {
            format!(
                "The app that sent you here receives the link, listed as \u{201c}{label}\u{201d}, to share it."
            )
        },
    );
    let mut points = vec![
        format!("Anyone who has the link can open what {name} makes public, without an account, {until}."),
        receives,
        format!("Each visitor can make up to {rate} requests a minute through it."),
    ];
    if max_body_bytes > 0 {
        points.push(format!(
            "Visitors may send files up to {} through this link; what {name} keeps counts against its organization's storage.",
            plain_bytes(max_body_bytes)
        ));
    }
    points.push("You, or whoever manages the app's access, can revoke it.".to_owned());
    let mut shown = json!({
        "app": app.app_id,
        "label": subject.label,
        "expiresAt": subject.expires_at,
        "ratePerMinute": rate,
    });
    // Named only when the link takes bodies, as the consent's arguments name it.
    if max_body_bytes > 0 {
        shown["maxBodyBytes"] = max_body_bytes.into();
    }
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
        "publicLink": shown,
    });
    Ok((
        LinkAction::Create {
            app: app.app_id,
            label: subject.label,
            expires_at: subject.expires_at,
            rate_per_minute: subject.rate_per_minute,
            max_body_bytes: subject.max_body_bytes,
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
    let app = own_instance(node, p, &app_id).await?;
    let app = may_revoke_public_link(node, account, &app.app_id, &subject.link).await?;
    let name = app_name(&app);
    // Which link it is, as its managers' list names it: the passkey signs only its key.
    let label = app.access.link(&subject.link).and_then(|l| l.label.clone());
    let which = label.as_ref().map_or_else(
        || "This link has no label; its key is under the details.".to_owned(),
        |l| format!("The link listed as \u{201c}{l}\u{201d}."),
    );
    let model = json!({
        "kind": "revokePublicLink",
        "scope": { "kind": "app", "app": app.app_id, "name": name, "org": app.org },
        "headline": format!("Revoke a public link of {name}"),
        "title": format!("Revoke a public link of {name}"),
        "points": [
            which,
            "Nobody can open anything through this link any more, from the next request.",
            "Whatever was shared with it stops opening.",
        ],
        "attention": [],
        "before": "Until you approve, the link keeps working.",
        "after": "Once you approve, the link stops working for good.",
        "notes": [],
        "publicLink": { "app": app.app_id, "link": subject.link, "label": label },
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
            max_body_bytes,
        } => {
            let made = create_public_link(
                node,
                p,
                app.clone(),
                PublicLinkBody {
                    label: label.clone(),
                    expires_at: *expires_at,
                    rate_per_minute: *rate_per_minute,
                    max_body_bytes: *max_body_bytes,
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
