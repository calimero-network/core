//! The node's hybrid `ed25519+ml-dsa-65` keys
//! ([design](https://github.com/calimero-network/core/blob/master/docs/design/post-quantum.md#hybrid-signature-ed25519ml-dsa-65)):
//! session tokens are `v3`, and a `v2` one is refused; receipt-key attestations
//! bind the hybrid receipt key (`receipt-key.v4`); receipts carry the hybrid
//! signature.

use calimero_client::attest::{verify_receipt_keys, AttestationDoc, Receipt};
use calimero_client::{Error, Policy, Request, Session};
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

/// Every node mints `v3` session tokens and takes another's; a `v2` token (the
/// form a release before 1.0.0-rc.41 minted) is refused `401` on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sessions_are_v3_and_a_v2_token_is_refused() {
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let session = alice.session().await.unwrap();
    assert!(
        session.session_token.starts_with("v3."),
        "{}",
        session.session_token
    );
    let v2 = Session {
        session_token: format!("v2.{}", &session.session_token["v3.".len()..]),
        ..session.clone()
    };
    for i in 0..3 {
        taken(&c, i, &session).await.unwrap();
        let e = taken(&c, i, &v2).await.unwrap_err();
        assert_eq!(status(&e), Some(401), "node {}: {e}", i + 1);
    }
}

/// `GET /attestation?purpose=receipts` names the node's hybrid receipt key and its
/// quote binds it (`receipt-key.v4`); the `hybrid=true` a client of an earlier
/// release adds changes nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_receipt_key_attestation_binds_the_hybrid_receipt_key() {
    let c = Cluster::start(1).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let nonce = [7u8; 32];
    let cluster = c.configs[0].cluster.clone();
    for query in ["", "&hybrid=true"] {
        let doc: AttestationDoc = reqwest::get(format!(
            "{}attestation?nonce={}&purpose=receipts{query}",
            c.urls[0],
            hex::encode(nonce),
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
        assert_eq!(&keys.hybrid, node.receipt_hybrid_public(), "{query:?}");
    }
}

/// A view's receipt carries the receipt key's hybrid signature, which verifies
/// under the replica's attested hybrid key, and over nothing else.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_receipt_carries_the_hybrid_signature() {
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
    assert_eq!(cluster.keys.len(), 3, "every replica names its hybrid key");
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
    let req = Request::new(Method::POST, format!("apps/{app}/views")).json(json!({
        "method": "get",
        "args": { "key": "k" },
        "consistency": "strong",
    }));
    let answer: Value = alice.transport().json(req).await.unwrap();
    let receipt: Receipt = serde_json::from_value(answer["receipt"].clone()).unwrap();
    let key = &cluster.keys[&receipt.node];
    assert!(receipt.verify(key, &answer["result"]), "{answer}");
    assert!(!receipt.verify(key, &json!("forged")));
    let mut ed25519_only = receipt.clone();
    ed25519_only.hybrid_signature = String::new();
    assert!(!ed25519_only.verify(key, &answer["result"]));
}
