//! The consent page's `setBytesEgress` kind: what an app's frontend, refused
//! `POST /apps/{app}/egress/bytes` (a package-bound session), asks the owner or an admin to
//! approve for an instance of its package.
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
                format!("Anyone can read the views {name} marks as public, without signing in."),
                "People without access to the workspace can download its files, such as visitors of a public link."
                    .to_owned(),
                "The app's own code can read the contents of files, which it cannot while this is off."
                    .to_owned(),
                "You, or an admin of the organization, can turn it off again.".to_owned(),
            ],
            "Until you approve, people without access to the workspace get no public views or files, and the app's code cannot read file contents."
                .to_owned(),
            "Once you approve, they do, and the app's code can read file contents.".to_owned(),
        )
    } else {
        (
            format!("Stop public file links of {name}"),
            [
                format!("The public views of {name} stop answering, from the next request."),
                "Visitors of a public link and other people without access to the workspace can no longer download its files."
                    .to_owned(),
                "The app's own code can no longer read the contents of files, for anyone.".to_owned(),
                "The owner, members and callers an access grant admits keep streaming files."
                    .to_owned(),
            ],
            "Until you approve, people without access to the workspace still get public views and files, and the app's code can read file contents."
                .to_owned(),
            "Once you approve, they do not, and the app's code cannot read file contents.".to_owned(),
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
            org: app.org,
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
