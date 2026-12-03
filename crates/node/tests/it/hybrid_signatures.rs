//! The node's hybrid `ed25519+ml-dsa-65` keys
//! ([design](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65)):
//! session tokens turn `v3` with the cluster version, a `v2` one is taken for
//! one session lifetime after; a token from a peer attested without a hybrid
//! key is refused once the cluster signs hybrid; `hybrid=true` attestations
//! bind the hybrid receipt key, and the entry node asks each replica for its
//! own through their sealed channel, where nobody on the path can drop
//! `hybrid=true`; receipts carry the hybrid signature only when asked.

use std::time::Duration;

use calimero_client::attest::{verify_receipt_keys, AttestationDoc, Receipt, SIGNATURES_HEADER};
use calimero_client::{Client, Error, Policy, Request, Session};
use calimero_node::system::cluster_version::Feature;
use calimero_node::testing::{
    advertise_cluster_version, attest_without_hybrid, strip_hybrid_in_the_clear,
};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::Method;
use serde_json::{json, Value};

use crate::common::{signed_up, typed, Cluster};

/// A session's token alone: with no refresh token, a refusal reaches the caller
/// instead of being refreshed away.
fn bare(session: &Session) -> Session {
    Session {
        refresh_token: String::new(),
        ..session.clone()
    }
}

/// Whether `session` is taken by node `i` (`GET /auth/me`).
async fn taken(c: &Cluster, i: usize, session: &Session) -> Result<(), Box<Error>> {
    let client = c.client(i);
    client.use_session(bare(session)).await;
    client.auth().me().await.map(|_| ()).map_err(Box::new)
}

fn status(e: &Error) -> Option<u16> {
    match e {
        Error::Api { status, .. } => Some(*status),
        _ => None,
    }
}

/// Waits until every running node's logged cluster version brings the feature.
async fn hybrid_on(c: &Cluster) {
    crate::harness::poll::until(
        Duration::from_secs(60),
        "the cluster brings hybridSignatures",
        || {
            c.nodes
                .iter()
                .flatten()
                .all(|r| r.node.sys(|s| s.cluster_brings(Feature::HybridSignatures)))
        },
    )
    .await;
}

/// A session token is `v2` below the cluster version that brings
/// `hybridSignatures` and `v3` from it, every node takes both, and a `v2`
/// token from a hybrid issuer is refused once a session lifetime has passed
/// since the node first saw the feature on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sessions_turn_v3_with_the_cluster_version_and_v2_ones_last_one_session() {
    let c = Cluster::start_with(3, |cfg| {
        if cfg.node_id == 3 {
            advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.40"));
        }
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let old = alice.session().await.unwrap();
    assert!(
        old.session_token.starts_with("v2."),
        "{}",
        old.session_token
    );

    advertise_cluster_version(&c.urls[2], None);
    hybrid_on(&c).await;
    let phone = c.client(1);
    let new = phone.sign_in(&mut pk).await.unwrap();
    assert!(
        new.session_token.starts_with("v3."),
        "{}",
        new.session_token
    );
    for i in 0..3 {
        taken(&c, i, &new).await.unwrap();
        // Issued before the feature, within its window: still taken.
        taken(&c, i, &old).await.unwrap();
    }

    // A session lifetime later on node 2: its v2 token is refused there, and
    // still taken where the window is open.
    c.nodes[1]
        .as_ref()
        .unwrap()
        .node
        .backdate_hybrid_tokens(15 * 60 + 1);
    let e = taken(&c, 1, &old).await.unwrap_err();
    assert_eq!(status(&e), Some(401), "{e}");
    taken(&c, 1, &new).await.unwrap();
    taken(&c, 2, &old).await.unwrap();
}

/// Once the cluster signs hybrid, a peer whose attestation names no hybrid
/// key (an attacker dropped `hybrid=true`, or it answers as an earlier
/// release would) vouches for nobody: the token it issued before the feature,
/// still in the window of a hybrid issuer's, is refused once that window has
/// closed, though its Ed25519 signature holds.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_peer_attested_without_a_hybrid_key_is_refused_once_the_cluster_signs_hybrid() {
    let c = Cluster::start_with(3, |cfg| {
        if cfg.node_id == 3 {
            advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.40"));
            attest_without_hybrid(&cfg.public_url, true);
        }
    })
    .await;
    let (alice, _pk) = signed_up(&c, 2, "alice").await;
    let issued = alice.session().await.unwrap();
    assert!(issued.session_token.starts_with("v2."));
    // Below the feature an Ed25519-only peer is a peer of an earlier release.
    taken(&c, 0, &issued).await.unwrap();

    advertise_cluster_version(&c.urls[2], None);
    hybrid_on(&c).await;
    c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .backdate_hybrid_tokens(15 * 60 + 1);
    let e = taken(&c, 0, &issued).await.unwrap_err();
    assert_eq!(status(&e), Some(401), "{e}");
    attest_without_hybrid(&c.urls[2], false);
}

/// `GET /attestation?purpose=receipts&hybrid=true` names the node's hybrid
/// receipt key and its quote binds it (`receipt-key.v4`); without
/// `hybrid=true` the document and the quote are the Ed25519 form.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_attestation_asked_hybrid_binds_the_hybrid_receipt_key() {
    let c = Cluster::start(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let nonce = [7u8; 32];
    let cluster = c.configs[0].cluster.clone();
    for hybrid in [true, false] {
        let doc: AttestationDoc = reqwest::get(format!(
            "{}attestation?nonce={}&purpose=receipts{}",
            c.urls[0],
            hex::encode(nonce),
            if hybrid { "&hybrid=true" } else { "" }
        ))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
        let keys = verify_receipt_keys(&doc, &nonce, &cluster, 1, &policy)
            .await
            .unwrap();
        assert_eq!(keys.ed25519, node.receipt_public());
        assert_eq!(
            keys.hybrid.as_ref(),
            hybrid.then(|| node.receipt_hybrid_public()),
            "hybrid={hybrid}"
        );
    }
}

/// A view's receipt carries the receipt key's hybrid signature when the
/// request asks with `x-calimero-signatures`, and only then (a reader before it
/// refuses the field); the signature verifies under the replica's attested
/// hybrid key.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_receipt_carries_the_hybrid_signature_only_when_asked() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(crate::harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let cluster = alice.verify_app_cluster(&app).await.unwrap();
    assert_eq!(
        cluster.hybrid.len(),
        3,
        "every replica names its hybrid key"
    );
    let _set = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
        )
        .await
        .unwrap();
    let view = |asked: bool| {
        let alice: &Client = &alice;
        let app = app.clone();
        async move {
            let mut req = Request::new(Method::POST, format!("apps/{app}/views")).json(json!({
                "method": "get",
                "args": { "key": "k" },
                "consistency": "strong",
            }));
            if asked {
                req = req.header(
                    HeaderName::from_static(SIGNATURES_HEADER),
                    HeaderValue::from_static(calimero_identity::hybrid::SCHEME),
                );
            }
            alice.transport().json(req).await.unwrap()
        }
    };
    let plain: Value = view(false).await;
    assert!(plain["receipt"].get("hybridSignature").is_none(), "{plain}");
    let asked: Value = view(true).await;
    let receipt: Receipt = serde_json::from_value(asked["receipt"].clone()).unwrap();
    let key = &cluster.hybrid[&receipt.node];
    assert!(receipt.verify(&cluster.keys[&receipt.node], &asked["result"]));
    assert!(receipt.verify_hybrid(key, &asked["result"]), "{asked}");
    assert!(!receipt.verify_hybrid(key, &json!("forged")));
}

/// The entry node asks every replica for its receipt-key attestation, `hybrid=true`
/// included, through its sealed channel to that replica: an attacker on the path, who can
/// drop `hybrid=true` from a request in the clear, reaches nothing, and every replica's
/// hybrid key reaches the client, which then requires hybrid receipts from it
/// ([Downgrade protection](https://calimero-network.github.io/core/protocol/networking/#downgrade-protection)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replica_attestation_keeps_hybrid_true_against_the_path() {
    let c = Cluster::start_with(3, |cfg| strip_hybrid_in_the_clear(&cfg.public_url, true)).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let bundle = alice
        .packages()
        .bundle_put(crate::harness::kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let cluster = alice.verify_app_cluster(&app).await.unwrap();
    for url in &c.urls {
        strip_hybrid_in_the_clear(url, false);
    }
    assert_eq!(
        (cluster.keys.len(), cluster.hybrid.len()),
        (3, 3),
        "every replica's hybrid key arrives, though hybrid=true is dropped in the clear"
    );
}

/// A post-quantum-only node mints `v3` tokens from its start, below the
/// cluster version that brings `hybridSignatures`, which every node takes; it
/// takes no `v2` token, with no window, while a node without the flag mints
/// and takes `v2` there as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_post_quantum_only_node_mints_and_takes_v3_tokens_only() {
    let c = Cluster::start_with(3, |cfg| {
        if cfg.node_id == 3 {
            advertise_cluster_version(&cfg.public_url, Some("1.0.0-rc.40"));
        } else {
            cfg.post_quantum_only = true;
        }
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let strict = alice.session().await.unwrap();
    assert!(
        strict.session_token.starts_with("v3."),
        "{}",
        strict.session_token
    );
    for i in 0..3 {
        taken(&c, i, &strict).await.unwrap();
    }

    let (bob, _bpk) = signed_up(&c, 2, "bob").await;
    let classic = bob.session().await.unwrap();
    assert!(
        classic.session_token.starts_with("v2."),
        "{}",
        classic.session_token
    );
    taken(&c, 2, &classic).await.unwrap();
    for i in 0..2 {
        let e = taken(&c, i, &classic).await.unwrap_err();
        assert_eq!(status(&e), Some(401), "node {}: {e}", i + 1);
    }
    advertise_cluster_version(&c.urls[2], None);
}
