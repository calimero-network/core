//! The consent page's `setBytesEgress` kind: what an app's frontend, refused
//! `POST /apps/{app}/egress/bytes` (a package-bound session), asks the owner or an admin to
//! approve for its own instance.
//!
//! It is judged at request time with the route's own rule
//! ([`crate::api::may_set_bytes_egress`]), so nobody approves what the route would refuse;
//! approving runs the route's function ([`crate::api::set_bytes_egress`]) as the person, which
//! judges again on fresh state and logs exactly the API's entry with the API's consent.

use serde::Deserialize;
use serde_json::{json, Value};

use super::public_links::{app_name, bounded};
use super::{Acted, Action};
use crate::api::{may_set_bytes_egress, set_bytes_egress, ConfirmBody, Principal};
use crate::error::ApiError;
use crate::node::Node;

/// `setBytesEgress`: one instance's public file links, on or off, as `POST
/// /apps/{app}/egress/bytes` takes it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SetBytesEgressSubject {
    app: String,
    on: bool,
}

/// A `setBytesEgress` request: the route's checks, then the sheet.
pub(super) async fn request(
    node: &Node,
    p: &Principal,
    subject: SetBytesEgressSubject,
) -> Result<(Action, Value), ApiError> {
    bounded("app", &subject.app)?;
    let app =
        may_set_bytes_egress(node, p, &node.canonical_app_id(&subject.app), subject.on).await?;
    let name = app_name(&app);
    let on = subject.on;
    let (headline, points, before, after) = if on {
        (
            format!("Allow public file links of {name}"),
            [
                format!("Anyone with a share link from {name} can view what was shared, without signing in."),
                "You, or an admin of the organization, can turn it off again.".to_owned(),
            ],
            "Until you approve, share links of this workspace do not open.".to_owned(),
            "Once you approve, anyone with a share link can view what was shared.".to_owned(),
        )
    } else {
        (
            format!("Stop public file links of {name}"),
            [
                "Every share link from this workspace stops working, from the next request."
                    .to_owned(),
                "People inside the workspace keep their own access.".to_owned(),
            ],
            "Until you approve, share links of this workspace keep opening.".to_owned(),
            "Once you approve, no share link of this workspace opens.".to_owned(),
        )
    };
    let model = json!({
        "kind": "setBytesEgress",
        "scope": { "kind": "app", "app": app.app_id, "name": name, "org": app.org },
        "headline": headline,
        "title": headline,
        "points": points,
        "attention": [],
        "before": before,
        "after": after,
        "notes": [],
    });
    Ok((
        Action::BytesEgress {
            app: app.app_id,
            on,
        },
        model,
    ))
}

/// Run the route as the person.
pub(super) async fn act(
    node: &Node,
    p: &Principal,
    app: &str,
    on: bool,
    confirm: Option<ConfirmBody>,
) -> Result<Acted, ApiError> {
    let _done = set_bytes_egress(node, p, app, on, confirm).await?;
    Ok(Acted {
        shown: json!({ "app": app }),
        outcome: Some(json!({ "app": app, "on": on })),
    })
}
