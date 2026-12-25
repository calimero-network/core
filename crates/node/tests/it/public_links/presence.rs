//! Visitors on the presence routes: a visitor of a public link publishes an entry its
//! instance's members see and no visitor does, and hears the members' entries addressed to it
//! (`to`), where the release declares `visitors.presence` and the logged cluster version brings
//! `visitorPresence`; visitor authors hold a share of an app's authors.
//!
//! Spec: [Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors)

use std::time::Duration;

use calimero_client::visitor::Visitor;
use calimero_client::{Client, Credential, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::presence::{Viewer, MAX_VISITOR_AUTHORS_PER_APP, PRESENCE_TTL_MS};
use calimero_node::system::cluster_version::{check, Feature};
use futures_util::StreamExt;
use reqwest::header::HeaderValue;
use reqwest::Method;
use serde_json::{json, Value};

use super::{as_visitor, calimero_identity_now, s};
use crate::harness::{self, kv_wasm, signed_up, typed, wire, Cluster};

/// A release that lets visitors use presence.
const OPEN: &str = "com.test.visitor-presence";
/// A release that does not.
const QUIET: &str = "com.test.visitor-quiet";
/// A cluster version below `visitorPresence`.
const BEFORE: &str = "1.0.2";

/// A signed `.mpk` of the kv fixture as `package@0.1.0`, declaring `visitors` when given.
pub(super) fn mpk(package: &str, visitors: Option<Value>) -> Vec<u8> {
    use sha2::Digest;
    let wasm = kv_wasm();
    let key = ed25519_dalek::SigningKey::from_bytes(&crate::common::PUBLISHER);
    let mut manifest = json!({
        "version": "1.0",
        "package": package,
        "appVersion": "0.1.0",
        "minRuntimeVersion": "0.1.0",
        "wasm": {
            "path": "app.wasm",
            "hash": hex::encode(sha2::Sha256::digest(&wasm)),
            "size": wasm.len(),
        },
    });
    if let Some(visitors) = visitors {
        manifest["visitors"] = visitors;
    }
    calimero_bundle::sign_manifest_json(&mut manifest, &key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// Has the cluster version that brings `feature` logged on every node, as the system leader's
/// background pass does within seconds, so a test does not race it.
pub(crate) async fn activate(c: &Cluster, feature: Feature) {
    let logged = |i: usize| {
        let v = c.nodes[i]
            .as_ref()
            .unwrap()
            .node
            .sys(|s| s.cluster_version.clone());
        check(v.as_deref(), &[feature]).is_ok()
    };
    for _ in 0..200 {
        for n in c.nodes.iter().flatten() {
            let _pass = n.node.raise_cluster_version_once().await;
        }
        if (0..c.nodes.len()).all(logged) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("the cluster version was not logged");
}

/// An instance of `package`'s release made by `alice`, and a public link's token of it.
async fn instance_with_link(
    alice: &Client,
    pk: &mut SoftAuthenticator,
    package: &str,
) -> (String, String) {
    let _ = alice
        .packages()
        .upload(
            mpk(
                package,
                (package == OPEN).then(|| json!({ "presence": true })),
            ),
            None,
        )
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

/// Publishes `state` in `app`'s presence as `c`'s caller, addressed to the visitors `to`.
async fn publish_to(
    c: &Client,
    app: &str,
    seq: u64,
    state: &str,
    to: &[String],
) -> calimero_client::Result<serde_json::Map<String, Value>> {
    c.apps()
        .presence_publish(app, seq, Some(Some(state)), Some(to.to_vec()))
        .await
}

async fn present(c: &Client, app: &str) -> Value {
    c.apps().presence_get(app).await.map(wire).unwrap()["present"].clone()
}

/// Waits until node `i` holds an entry of `account` in `app`'s presence.
async fn held(c: &Cluster, i: usize, app: &str, account: &str) {
    let node = &c.nodes[i].as_ref().unwrap().node;
    harness::poll::until(
        harness::poll::EVENTUALLY,
        &format!("node {i} holds {account}'s presence"),
        || {
            node.presence
                .snapshot(app, Viewer::Member)
                .iter()
                .any(|d| d.account == account)
        },
    )
    .await;
}

/// The next event of a presence stream, within a few seconds.
async fn next<S>(stream: &mut S) -> (String, Value)
where
    S: futures_util::Stream<Item = (String, String, Value)> + Unpin,
{
    let (_, kind, data) = tokio::time::timeout(Duration::from_secs(5), stream.next())
        .await
        .expect("an event in time")
        .expect("the stream is open");
    (kind, data)
}

/// A visitor publishes and only members see it; a member's entry addressed to one visitor
/// reaches that visitor's snapshot and stream, and never another visitor's, which hears it
/// once it is addressed to it instead (the first then sees it leave); a release that does not
/// declare `visitors.presence` refuses visitors `403 VISITOR_ONLY` on every presence route.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_visitor_is_seen_by_members_and_hears_only_what_is_addressed_to_it() {
    let c = Cluster::start(3).await;
    activate(&c, Feature::VisitorPresence).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let alice_id = s(&alice.auth().me().await.map(wire).unwrap()["accountId"]);
    let (app, token) = instance_with_link(&alice, &mut a, OPEN).await;
    let one = Visitor::new(&token, [1; 32]);
    let two = Visitor::new(&token, [2; 32]);
    let v1 = as_visitor(&c, 1, &one).await;
    let v2 = as_visitor(&c, 2, &two).await;
    let one_name = format!("visitor:{}", one.public_key());

    let mut members = Box::pin(alice.presence_stream(&app).await.unwrap());
    assert_eq!(next(&mut members).await, ("snapshot".to_owned(), json!([])));
    let mut heard1 = Box::pin(v1.presence_stream(&app).await.unwrap());
    assert_eq!(next(&mut heard1).await, ("snapshot".to_owned(), json!([])));
    let mut heard2 = Box::pin(v2.presence_stream(&app).await.unwrap());
    assert_eq!(next(&mut heard2).await, ("snapshot".to_owned(), json!([])));

    // The visitor publishes: members see it, under its key and link.
    let _ = v1
        .apps()
        .presence_publish(&app, 1, Some(Some("0101")), None)
        .await
        .unwrap();
    let (kind, d) = next(&mut members).await;
    assert_eq!(kind, "presence");
    assert_eq!(d["account"], json!(one_name), "{d}");
    assert_eq!(d["device"], json!(format!("link:{}", one.link())), "{d}");
    assert_eq!(d["state"], json!("0101"), "{d}");
    // Another visitor never does, though its node holds the entry.
    held(&c, 2, &app, &one_name).await;
    assert_eq!(present(&v2, &app).await, json!([]));
    assert_eq!(
        present(&v1, &app).await,
        json!([]),
        "nor the visitor itself"
    );
    // A visitor addresses no one.
    let e = publish_to(&v1, &app, 2, "0101", &[two.public_key()])
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_REQUEST"), "{e}");

    // A member addresses visitor one: it hears it, and so do members; visitor two does not.
    let _ = publish_to(&alice, &app, 1, "aa", &[one.public_key()])
        .await
        .unwrap();
    let (_, d) = next(&mut heard1).await;
    assert_eq!(
        (d["account"].clone(), d["state"].clone()),
        (json!(alice_id), json!("aa")),
        "{d}"
    );
    let (_, d) = next(&mut members).await;
    assert_eq!(d["account"], json!(alice_id), "{d}");
    held(&c, 2, &app, &alice_id).await;
    let seen = present(&v1, &app).await;
    assert_eq!(seen.as_array().unwrap().len(), 1, "{seen}");
    assert_eq!(seen[0]["account"], json!(alice_id), "{seen}");
    assert_eq!(present(&v2, &app).await, json!([]));
    assert_eq!(
        present(&alice, &app).await.as_array().unwrap().len(),
        2,
        "members see both"
    );

    // Addressed to visitor two instead: two's first event is this one, and one sees alice leave.
    let _ = publish_to(&alice, &app, 2, "bb", &[two.public_key()])
        .await
        .unwrap();
    let (_, d) = next(&mut heard2).await;
    assert_eq!(
        (d["account"].clone(), d["state"].clone()),
        (json!(alice_id), json!("bb")),
        "visitor two never heard what was addressed to one: {d}"
    );
    let (_, d) = next(&mut heard1).await;
    assert_eq!(
        (d["account"].clone(), d["state"].clone()),
        (json!(alice_id), Value::Null),
        "{d}"
    );

    // A release without `visitors.presence`: every presence route refuses its visitors.
    let (quiet, quiet_token) = instance_with_link(&alice, &mut a, QUIET).await;
    let v3 = as_visitor(&c, 0, &Visitor::new(&quiet_token, [3; 32])).await;
    let refusals = [
        v3.apps()
            .presence_publish(&quiet, 1, Some(Some("01")), None)
            .await
            .map(drop)
            .unwrap_err(),
        v3.apps().presence_get(&quiet).await.map(drop).unwrap_err(),
        v3.presence_stream(&quiet).await.map(drop).unwrap_err(),
    ];
    for e in refusals {
        assert_eq!(e.code(), Some("VISITOR_ONLY"), "{e}");
    }
    // Its members' presence works as before.
    let _ = alice
        .apps()
        .presence_publish(&quiet, 1, Some(Some("01")), None)
        .await
        .unwrap();
}

/// Below the cluster version that brings `visitorPresence`, a visitor of a release that
/// declares `visitors.presence` is refused `409 FEATURE_NOT_ACTIVE` on every presence route, and
/// so is a member's `to`; a member's presence without it works as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn visitors_wait_for_every_node_to_bring_visitor_presence() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (app, token) = instance_with_link(&alice, &mut a, OPEN).await;
    let visitor = Visitor::new(&token, [1; 32]);
    let v = as_visitor(&c, 1, &visitor).await;
    let refusals = [
        v.apps()
            .presence_publish(&app, 1, Some(Some("01")), None)
            .await
            .map(drop)
            .unwrap_err(),
        v.apps().presence_get(&app).await.map(drop).unwrap_err(),
        v.presence_stream(&app).await.map(drop).unwrap_err(),
        publish_to(&alice, &app, 1, "01", &[visitor.public_key()])
            .await
            .map(drop)
            .unwrap_err(),
    ];
    for e in refusals {
        assert_eq!(e.code(), Some("FEATURE_NOT_ACTIVE"), "{e}");
    }
    let _ = alice
        .apps()
        .presence_publish(&app, 1, Some(Some("01")), None)
        .await
        .unwrap();
    assert_eq!(present(&alice, &app).await.as_array().unwrap().len(), 1);
}

/// Visitor authors hold at most `MAX_VISITOR_AUTHORS_PER_APP` of an app's authors: one more
/// evicts the stalest visitor, never a member, even the stalest author of all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn visitors_past_their_share_evict_the_stalest_visitor_not_a_member() {
    let c = Cluster::start(3).await;
    activate(&c, Feature::VisitorPresence).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let alice_id = s(&alice.auth().me().await.map(wire).unwrap()["accountId"]);
    let (app, token) = instance_with_link(&alice, &mut a, OPEN).await;
    let started = std::time::Instant::now();
    // The member is the stalest author.
    let _ = alice
        .apps()
        .presence_publish(&app, 1, Some(Some("01")), None)
        .await
        .unwrap();
    let publish = |seed: u32| {
        let (cl, token, app) = (&alice, token.clone(), app.clone());
        async move {
            let mut s = [0u8; 32];
            s[..4].copy_from_slice(&seed.to_be_bytes());
            s[31] = 1;
            let visitor = Visitor::new(&token, s);
            let bearer = format!("Bearer {}", visitor.bearer(calimero_identity_now()));
            let req = Request::new(Method::POST, format!("apps/{app}/presence"))
                .json(json!({ "seq": 1, "state": "02" }))
                .credential(Credential::Authorization(
                    HeaderValue::from_str(&bearer).unwrap(),
                ));
            cl.transport().json(req).await.unwrap();
            format!("visitor:{}", visitor.public_key())
        }
    };
    let stalest = publish(0).await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let _rest: Vec<String> = futures_util::future::join_all(
        (1..u32::try_from(MAX_VISITOR_AUTHORS_PER_APP).unwrap()).map(publish),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(50)).await;
    let late = publish(u32::MAX).await;
    assert!(
        started.elapsed() < Duration::from_millis(PRESENCE_TTL_MS),
        "no entry expired meanwhile"
    );

    let now = present(&alice, &app).await;
    let accounts: Vec<&str> = now
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["account"].as_str().unwrap())
        .collect();
    assert_eq!(
        accounts.len(),
        1 + MAX_VISITOR_AUTHORS_PER_APP,
        "{accounts:?}"
    );
    assert!(accounts.contains(&alice_id.as_str()), "the member stays");
    assert!(
        !accounts.contains(&stalest.as_str()),
        "the stalest visitor went"
    );
    assert!(accounts.contains(&late.as_str()), "the new visitor came in");
}
