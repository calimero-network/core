//! Visitors on `/events`: a visitor of a public link hears the events addressed to its key and
//! its own calls' `caller` events, never `all` or another visitor's, where the release declares
//! `visitors.events` and the logged cluster version brings `visitorEvents`; a revoked link ends
//! its stream.
//!
//! Spec: [Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)

use std::time::Duration;

use calimero_client::visitor::Visitor;
use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::cluster_version::Feature;
use futures_util::StreamExt;
use serde_json::{json, Value};

use super::presence::{activate, mpk};
use super::{as_visitor, s};
use crate::harness::{signed_up, typed, wire, Cluster};

/// A release that lets visitors hear its events.
const OPEN: &str = "com.test.visitor-events";
/// A release that does not (it lets them use presence only).
const QUIET: &str = "com.test.visitor-events-quiet";
/// A cluster version below `visitorEvents`.
const BEFORE: &str = "1.0.2";

/// An instance of `package`'s release made by `alice`, and a public link's token of it.
async fn instance_with_link(
    alice: &Client,
    pk: &mut SoftAuthenticator,
    package: &str,
) -> (String, String) {
    let visitors = if package == OPEN {
        json!({ "events": true })
    } else {
        json!({ "presence": true })
    };
    let _ = alice
        .packages()
        .upload(mpk(package, Some(visitors)), None)
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": package, "package": package, "version": "0.1.0" }),
        ))
        .await
        .unwrap()
        .app_id;
    let token = s(&alice
        .apps()
        .public_link_create(&app, None, None, Some(600), None, Some(pk))
        .await
        .map(wire)
        .unwrap()["token"]);
    (app, token)
}

/// Calls `method` (`tell` or `tellPublic`) of the kv fixture as `c`: `Told { text }` to `to`.
async fn tell(c: &Client, app: &str, method: &str, to: &str, text: &str) -> Result<Value, String> {
    c.apps()
        .call(
            app,
            method,
            Some(json!({ "to": to, "text": text })),
            None,
            None,
            None,
        )
        .await
        .map(wire)
        .map_err(|e| e.to_string())
}

/// The text of the next event of an event stream, within a few seconds.
async fn heard<S>(stream: &mut S) -> String
where
    S: futures_util::Stream<Item = (String, String, Value)> + Unpin,
{
    let (_, kind, data) = tokio::time::timeout(Duration::from_secs(10), stream.next())
        .await
        .expect("an event in time")
        .expect("the stream is open");
    assert_eq!(kind, "Told", "{data}");
    s(&data["text"])
}

/// A visitor hears an event addressed to its key and its own call's `caller` event, and no
/// `all` event, nor one addressed to another visitor; a member hears neither visitor's; a
/// visitor's call answer carries what its stream does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_visitor_hears_only_what_is_addressed_to_it() {
    let c = Cluster::start(3).await;
    activate(&c, Feature::VisitorEvents).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (app, token) = instance_with_link(&alice, &mut a, OPEN).await;
    let one = Visitor::new(&token, [1; 32]);
    let two = Visitor::new(&token, [2; 32]);
    let v1 = as_visitor(&c, 1, &one).await;
    let v2 = as_visitor(&c, 2, &two).await;
    let mut members = Box::pin(alice.events(&app, 0).await.unwrap());
    let mut heard1 = Box::pin(v1.events(&app, 0).await.unwrap());
    let mut heard2 = Box::pin(v2.events(&app, 0).await.unwrap());

    tell(&alice, &app, "tell", "all", "everyone").await.unwrap();
    let to_one = format!("visitors:{}", one.public_key());
    tell(&alice, &app, "tell", &to_one, "for one")
        .await
        .unwrap();
    let to_two = format!("visitors:{}", two.public_key());
    tell(&alice, &app, "tell", &to_two, "for two")
        .await
        .unwrap();
    assert_eq!(heard(&mut heard1).await, "for one", "never `all`");
    assert_eq!(heard(&mut heard2).await, "for two", "never another's");

    // The visitor's own `caller` event: it hears it, in its answer too; the other does not.
    let answer = tell(&v1, &app, "tellPublic", "caller", "mine")
        .await
        .unwrap();
    let texts: Vec<_> = answer["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|e| e["data"]["text"].clone())
        .collect();
    assert_eq!(texts, vec![json!("mine")], "{answer}");
    assert_eq!(heard(&mut heard1).await, "mine");
    // A visitor's `all` event reaches members, never a visitor.
    tell(&v1, &app, "tellPublic", "all", "from a visitor")
        .await
        .unwrap();
    tell(&alice, &app, "tell", &to_two, "last").await.unwrap();
    assert_eq!(heard(&mut heard2).await, "last");
    tell(&alice, &app, "tell", &to_one, "last").await.unwrap();
    assert_eq!(heard(&mut heard1).await, "last");

    // Members hear the `all` events only.
    assert_eq!(heard(&mut members).await, "everyone");
    assert_eq!(heard(&mut members).await, "from a visitor");
    tell(&alice, &app, "tell", "all", "end").await.unwrap();
    assert_eq!(heard(&mut members).await, "end");
}

/// A link revoked while its visitor listens ends the stream with the next batch, before the
/// event addressed to the visitor goes out.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_revoked_link_ends_its_visitors_event_stream() {
    let c = Cluster::start(3).await;
    activate(&c, Feature::VisitorEvents).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (app, token) = instance_with_link(&alice, &mut a, OPEN).await;
    let one = Visitor::new(&token, [1; 32]);
    let v1 = as_visitor(&c, 1, &one).await;
    let mut heard1 = Box::pin(v1.events(&app, 0).await.unwrap());
    let to_one = format!("visitors:{}", one.public_key());
    tell(&alice, &app, "tell", &to_one, "before").await.unwrap();
    assert_eq!(heard(&mut heard1).await, "before");

    let _ok = alice
        .apps()
        .public_link_revoke(&app, &one.link(), Some(&mut a))
        .await
        .unwrap();
    tell(&alice, &app, "tell", &to_one, "after").await.unwrap();
    let next = tokio::time::timeout(Duration::from_secs(10), heard1.next())
        .await
        .expect("the stream ends in time");
    assert!(next.is_none(), "the revoked link's visitor heard {next:?}");
    let e = v1.events(&app, 0).await.map(drop).unwrap_err();
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");
}

/// A release that does not declare `visitors.events` refuses its visitors `403 VISITOR_ONLY` on
/// `/events`; below the cluster version that brings `visitorEvents`, one that does refuses them
/// `409 FEATURE_NOT_ACTIVE`, and an event addressed to visitors is refused to the app, so no such
/// entry is logged; members' events work as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn visitors_hear_events_only_where_the_release_and_the_cluster_let_them() {
    let c = Cluster::start(3).await;
    activate(&c, Feature::VisitorEvents).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (quiet, token) = instance_with_link(&alice, &mut a, QUIET).await;
    let v = as_visitor(&c, 1, &Visitor::new(&token, [3; 32])).await;
    let e = v.events(&quiet, 0).await.map(drop).unwrap_err();
    assert_eq!(e.code(), Some("VISITOR_ONLY"), "{e}");

    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (app, token) = instance_with_link(&alice, &mut a, OPEN).await;
    let visitor = Visitor::new(&token, [1; 32]);
    let v = as_visitor(&c, 1, &visitor).await;
    let e = v.events(&app, 0).await.map(drop).unwrap_err();
    assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    let to = format!("visitors:{}", visitor.public_key());
    let e = tell(&alice, &app, "tell", &to, "too soon")
        .await
        .unwrap_err();
    assert!(e.contains("visitorEvents"), "{e}");
    let mut members = Box::pin(alice.events(&app, 0).await.unwrap());
    tell(&alice, &app, "tell", "all", "as before")
        .await
        .unwrap();
    assert_eq!(heard(&mut members).await, "as before");
}
