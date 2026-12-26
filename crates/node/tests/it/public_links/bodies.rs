//! Byte bodies from visitors: a visitor of a public link sends a call's byte body only to a
//! method that takes visitors' bodies (`#[app::accepts_body(visitors, max = ..)]`), of a release
//! that declares `visitors.bodies`, through a link whose `maxBodyBytes` admits it, once the
//! logged cluster version brings `visitorBodies`; the app sees it from `files::body()` with the
//! visitor as its caller, and a link's budget of bodies no call kept holds whatever key a visitor
//! mints.
//!
//! Spec: [Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)

use std::time::Duration;

use calimero_client::visitor::Visitor;
use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::cluster_version::Feature;
use serde_json::{json, Value};

use super::presence::{activate, mpk};
use super::{as_visitor, s};
use crate::harness::{signed_up, typed, wire, Cluster};

/// A release that takes visitors' bodies.
const OPEN: &str = "com.test.visitor-bodies";
/// A release that does not (it lets visitors use presence only).
const QUIET: &str = "com.test.visitor-bodies-quiet";
/// A cluster version below `visitorBodies`.
const BEFORE: &str = "1.0.2";
/// The largest body the kv fixture's `putVisitorBody` takes from a visitor.
const METHOD_MAX: usize = 1 << 20;
/// The least a body counts toward the budgets of bodies no call kept: one segment.
const COUNTED: u64 = 16 << 20;

/// An instance of `package`'s release made by `alice`.
async fn instance(alice: &Client, package: &str) -> String {
    let visitors = if package == OPEN {
        json!({ "bodies": true })
    } else {
        json!({ "presence": true })
    };
    let _ = alice
        .packages()
        .upload(mpk(package, Some(visitors)), None)
        .await
        .unwrap();
    alice
        .apps()
        .create(typed(
            json!({ "name": package, "package": package, "version": "0.1.0" }),
        ))
        .await
        .unwrap()
        .app_id
}

/// A public link's token of `app` taking visitors' bodies of up to `max_body_bytes` (none for
/// the default).
async fn link(
    alice: &Client,
    pk: &mut SoftAuthenticator,
    app: &str,
    max_body_bytes: Option<u64>,
) -> Result<String, calimero_client::Error> {
    alice
        .apps()
        .public_link_create(app, None, None, Some(600), max_body_bytes, Some(pk))
        .await
        .map(|made| s(&wire(made)["token"]))
}

/// A public link's token of `app` taking visitors' bodies of up to 1 MiB, at `rate` calls a
/// minute per visitor.
async fn link_at(alice: &Client, pk: &mut SoftAuthenticator, app: &str, rate: u64) -> String {
    alice
        .apps()
        .public_link_create(app, None, None, Some(rate), Some(1 << 20), Some(pk))
        .await
        .map(|made| s(&wire(made)["token"]))
        .unwrap()
}

/// A call of `method` with `body` as `c`; `keep` false makes the kv fixture fail after reading it.
async fn send(
    c: &Client,
    app: &str,
    method: &str,
    keep: bool,
    body: Vec<u8>,
) -> Result<Value, calimero_client::Error> {
    c.call_with_body(app, method, &json!({ "keep": keep }), None, body)
        .await
        .map(|r| r.result)
}

fn code(e: &calimero_client::Error) -> &str {
    e.code().unwrap_or_default()
}

/// A visitor's body reaches `files::body()` of a method that takes visitors' bodies, the app
/// seeing the visitor; a body larger than the link or the method allows is `413`, a body to any
/// other method or through a link that takes none `403 FORBIDDEN`, until the owner sets the
/// link's `maxBodyBytes`; a release that does not declare `visitors.bodies` refuses them all
/// `403 VISITOR_ONLY`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_visitors_body_reaches_the_app_only_where_the_method_link_and_release_take_it() {
    let c = Cluster::start(3).await;
    activate(&c, Feature::VisitorBodies).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let app = instance(&alice, OPEN).await;
    let token = link(&alice, &mut a, &app, Some(512 << 10)).await.unwrap();
    let visitor = Visitor::new(&token, [1; 32]);
    let v = as_visitor(&c, 1, &visitor).await;

    let body = vec![7u8; 1000];
    let answer = send(&v, &app, "putVisitorBody", true, body).await.unwrap();
    let (id, who) = s(&answer)
        .split_once(' ')
        .map(|(id, who)| (id.to_owned(), who.to_owned()))
        .unwrap();
    assert_eq!(
        who,
        format!("visitor:{}:{}", visitor.link(), visitor.public_key())
    );
    let file = alice
        .apps()
        .call(&app, "file", Some(json!({ "name": id })), None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(file["result"]["size"], json!("1000"), "{file}");

    let over_link = send(&v, &app, "putVisitorBody", true, vec![1; (512 << 10) + 1]).await;
    assert_eq!(code(&over_link.unwrap_err()), "TOO_LARGE");
    let other = send(&v, &app, "putBody", true, vec![1; 10]).await;
    assert_eq!(code(&other.unwrap_err()), "FORBIDDEN");

    // A link that takes no bodies, until its owner says how large.
    let closed = link(&alice, &mut a, &app, None).await.unwrap();
    let w = as_visitor(&c, 2, &Visitor::new(&closed, [2; 32])).await;
    let refused = send(&w, &app, "putVisitorBody", true, vec![2; 10]).await;
    assert_eq!(code(&refused.unwrap_err()), "FORBIDDEN");
    let closed_key = Visitor::new(&closed, [2; 32]).link();
    let _ok = alice
        .apps()
        .public_link_bodies(&app, &closed_key, 2 << 20, Some(&mut a))
        .await
        .unwrap();
    let listed = wire(
        alice
            .apps()
            .public_link_list(&app, None, None)
            .await
            .unwrap(),
    );
    let terms = listed["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["link"] == json!(closed_key))
        .cloned()
        .unwrap();
    assert_eq!(terms["maxBodyBytes"], json!(2 << 20), "{terms}");
    let over_method = send(&w, &app, "putVisitorBody", true, vec![3; METHOD_MAX + 1]).await;
    assert_eq!(code(&over_method.unwrap_err()), "TOO_LARGE");
    send(&w, &app, "putVisitorBody", true, vec![3; METHOD_MAX])
        .await
        .unwrap();

    // A release that does not take visitors' bodies.
    let quiet = instance(&alice, QUIET).await;
    let token = link(&alice, &mut a, &quiet, Some(1 << 20)).await.unwrap();
    let q = as_visitor(&c, 1, &Visitor::new(&token, [4; 32])).await;
    let refused = send(&q, &quiet, "putVisitorBody", true, vec![4; 10]).await;
    assert_eq!(code(&refused.unwrap_err()), "VISITOR_ONLY");
}

/// Visitors' bodies no call kept count against their link, not their key: once the link's budget
/// is spent, a visitor with a key never seen before is refused `429 TOO_MANY_UNUSED_BODIES`
/// before any byte is stored, while a member's body goes on under the member's own budget.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_links_budget_of_unused_bodies_holds_across_fresh_visitor_keys() {
    let c = Cluster::start(3).await;
    activate(&c, Feature::VisitorBodies).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let app = instance(&alice, OPEN).await;
    let token = link(&alice, &mut a, &app, Some(1 << 20)).await.unwrap();
    for n in c.nodes.iter().flatten() {
        // One body no call kept spends a link's (or an account's) budget.
        n.node.set_unused_body_cap(COUNTED);
    }
    let first = Visitor::new(&token, [1; 32]);
    let uploader = calimero_node::component::link_uploader(&first.link());
    let v = as_visitor(&c, 1, &first).await;
    let failed = send(&v, &app, "putVisitorBody", false, vec![5; 100]).await;
    assert_eq!(code(&failed.unwrap_err()), "APP_ERROR");
    let leader = c.app_leader(&app).unwrap();
    let node = &c.nodes[leader].as_ref().unwrap().node;
    for _ in 0..200 {
        if node.unused_body_bytes(&app, &uploader) == COUNTED {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(node.unused_body_bytes(&app, &uploader), COUNTED);

    for seed in 2..5u8 {
        let fresh = as_visitor(&c, 2, &Visitor::new(&token, [seed; 32])).await;
        let refused = send(&fresh, &app, "putVisitorBody", true, vec![seed; 100]).await;
        assert_eq!(code(&refused.unwrap_err()), "TOO_MANY_UNUSED_BODIES");
    }
    send(&alice, &app, "putVisitorBody", true, vec![6; 100])
        .await
        .unwrap();
}

/// Below the cluster version that brings `visitorBodies` no link takes bodies (`409
/// FEATURE_NOT_ACTIVE` for one made so or set later), a visitor's body is refused the same
/// before any byte is stored, and a member's body works as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn visitors_bodies_wait_for_their_cluster_version() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let app = instance(&alice, OPEN).await;
    let e = link(&alice, &mut a, &app, Some(1 << 20)).await.unwrap_err();
    assert_eq!(code(&e), "FEATURE_NOT_ACTIVE", "{e}");
    let token = link(&alice, &mut a, &app, None).await.unwrap();
    let visitor = Visitor::new(&token, [1; 32]);
    let e = alice
        .apps()
        .public_link_bodies(&app, &visitor.link(), 1 << 20, Some(&mut a))
        .await
        .unwrap_err();
    assert_eq!(code(&e), "FEATURE_NOT_ACTIVE", "{e}");
    let v = as_visitor(&c, 1, &visitor).await;
    let e = send(&v, &app, "putVisitorBody", true, vec![1; 10])
        .await
        .unwrap_err();
    assert_eq!(code(&e), "FEATURE_NOT_ACTIVE", "{e}");
    send(&alice, &app, "putVisitorBody", true, vec![1; 10])
        .await
        .unwrap();
}

/// A visitor's call takes one token of its bucket of the link, and its body one more per started
/// MiB: on a link of four a minute a small body and a whole MiB spend the bucket of one key, while
/// another key's bucket is its own and pays for calls without a body, but not for a body beside
/// the call its last token pays for (`429 TOO_MANY_VISITS`). A body never costs more than a full
/// bucket holds beside its call's token, so on a link of one a minute a visitor still sends one.
/// Dense: the buckets are each node's, so every request is answered where it is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_visitors_body_spends_its_bucket_by_the_started_mib() {
    let c = Cluster::start_dense(3).await;
    activate(&c, Feature::VisitorBodies).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let app = instance(&alice, OPEN).await;
    let four = link_at(&alice, &mut a, &app, 4).await;

    let v = as_visitor(&c, 1, &Visitor::new(&four, [1; 32])).await;
    send(&v, &app, "putVisitorBody", true, vec![1; 1000])
        .await
        .unwrap();
    send(&v, &app, "putVisitorBody", true, vec![2; METHOD_MAX])
        .await
        .unwrap();
    let spent = send(&v, &app, "putVisitorBody", true, vec![3; 10]).await;
    assert_eq!(code(&spent.unwrap_err()), "TOO_MANY_VISITS");

    let w = as_visitor(&c, 1, &Visitor::new(&four, [2; 32])).await;
    for _ in 0..3 {
        let plain = w
            .apps()
            .call(
                &app,
                "putVisitorBody",
                Some(json!({ "keep": true })),
                None,
                None,
                None,
            )
            .await
            .map(wire)
            .unwrap();
        assert_eq!(plain["result"], Value::Null, "{plain}");
    }
    let e = send(&w, &app, "putVisitorBody", true, vec![4; 10])
        .await
        .unwrap_err();
    assert_eq!(code(&e), "TOO_MANY_VISITS");
    assert!(e.to_string().contains("too many bytes"), "{e}");

    let one = link_at(&alice, &mut a, &app, 1).await;
    let z = as_visitor(&c, 1, &Visitor::new(&one, [3; 32])).await;
    send(&z, &app, "putVisitorBody", true, vec![5; METHOD_MAX])
        .await
        .unwrap();
    let again = send(&z, &app, "putVisitorBody", true, vec![6; 10]).await;
    assert_eq!(code(&again.unwrap_err()), "TOO_MANY_VISITS");
}

/// A link revoked after the call's gate admitted its visitor, while the node prepares the
/// component, admits no body: the body's own check refuses it `401` before any byte is stored,
/// so nothing counts against the link's bodies no call kept; the visitor's next call is refused
/// at its credential, the link gone. Dense: which node has prepared the component is the point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_link_revoked_before_its_visitors_body_is_stored_stores_nothing() {
    let c = Cluster::start_dense(3).await;
    activate(&c, Feature::VisitorBodies).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let app = instance(&alice, OPEN).await;
    let token = link(&alice, &mut a, &app, Some(1 << 20)).await.unwrap();
    let visitor = Visitor::new(&token, [1; 32]);
    let uploader = calimero_node::component::link_uploader(&visitor.link());
    let leader =
        crate::harness::poll::found(crate::harness::poll::EVENTUALLY, "the app's leader", || {
            c.app_leader(&app)
        })
        .await;
    // Node 0 compiled the release as it was uploaded and the leader ran its init: the other
    // node has never prepared it, so its first call waits there between the gate and the body.
    let x = (1..3).find(|i| *i != leader).unwrap();
    let url = c.nodes[x].as_ref().unwrap().node.config.public_url.clone();
    calimero_node::testing::slow_prepares(&url, Duration::from_secs(5));
    let v = as_visitor(&c, x, &visitor).await;
    let sending = {
        let app = app.clone();
        tokio::spawn(async move { send(&v, &app, "putVisitorBody", true, vec![1; 1000]).await })
    };
    tokio::time::sleep(Duration::from_secs(1)).await;
    let _ok = alice
        .apps()
        .public_link_revoke(&app, &visitor.link(), Some(&mut a))
        .await
        .unwrap();
    let e = sending.await.unwrap().unwrap_err();
    calimero_node::testing::slow_prepares(&url, Duration::ZERO);
    assert_eq!(code(&e), "UNAUTHENTICATED", "{e}");
    assert!(e.to_string().contains("no longer admits visitors"), "{e}");
    let node = &c.nodes[leader].as_ref().unwrap().node;
    tokio::time::sleep(Duration::from_millis(500)).await;
    assert_eq!(node.unused_body_bytes(&app, &uploader), 0);

    let v = as_visitor(&c, x, &visitor).await;
    let e = send(&v, &app, "putVisitorBody", true, vec![2; 10])
        .await
        .unwrap_err();
    assert_eq!(code(&e), "UNAUTHENTICATED", "{e}");
    assert!(e.to_string().contains("revoked or never existed"), "{e}");
}

/// A link revoked after the gate stored its visitor's body, before the leader judges the body
/// again, admits it no more: the leader refuses it `401 UNAUTHENTICATED` as the gate would,
/// never `413` as though the link took no bytes. Dense: the visitor reaches the leader, which
/// holds the body between the two checks.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_link_revoked_after_its_visitors_body_is_stored_is_refused_by_the_leader_as_unauthenticated(
) {
    let c = Cluster::start_dense(3).await;
    activate(&c, Feature::VisitorBodies).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let app = instance(&alice, OPEN).await;
    let token = link(&alice, &mut a, &app, Some(1 << 20)).await.unwrap();
    let visitor = Visitor::new(&token, [1; 32]);
    let leader =
        crate::harness::poll::found(crate::harness::poll::EVENTUALLY, "the app's leader", || {
            c.app_leader(&app)
        })
        .await;
    let node = c.nodes[leader].as_ref().unwrap().node.clone();
    let dir = node.config.data_dir.clone();
    calimero_node::testing::hold_visitor_bodies(&dir, true);
    let v = as_visitor(&c, leader, &visitor).await;
    let sending = {
        let app = app.clone();
        tokio::spawn(async move { send(&v, &app, "putVisitorBody", true, vec![1; 1000]).await })
    };
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the leader holds the stored body",
        || calimero_node::testing::parked_visitor_bodies(&dir) == 1,
    )
    .await;
    let _ok = alice
        .apps()
        .public_link_revoke(&app, &visitor.link(), Some(&mut a))
        .await
        .unwrap();
    let link_key = visitor.link();
    crate::harness::poll::until(
        crate::harness::poll::EVENTUALLY,
        "the leader applied the revocation",
        || {
            node.sys(|s| {
                s.public_link_admits(&link_key, calimero_node::types::now_secs())
                    .is_none()
            })
        },
    )
    .await;
    calimero_node::testing::hold_visitor_bodies(&dir, false);
    let e = sending.await.unwrap().unwrap_err();
    assert_eq!(code(&e), "UNAUTHENTICATED", "{e}");
    assert!(e.to_string().contains("no longer admits visitors"), "{e}");
}
