//! Every node is post-quantum only
//! ([Post-quantum only](https://calimero-network.github.io/core/operate/compatibility/#100-rc41-post-quantum-only)):
//! it refuses, before anything is proposed, every classic shape a release
//! before 1.0.0-rc.41 took: an X25519 backup key, an Ed25519 recovery key or
//! recovery signature; and it writes recovery files in format 3 only. Its sealed
//! handshake is `crates/sealed/tests/roundtrip.rs`'s
//! `a_classic_handshake_is_refused_post_quantum_required`, its session tokens
//! `hybrid_signatures`, its releases `cluster::packages`.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

use std::time::Duration;

use calimero_client::{Client, Policy};
use calimero_identity::recovery::recovery_hybrid_public;
use calimero_node::recovery_disk as disk;
use calimero_node::system::{Authority, BackupHolder};
use calimero_node::Node;
use ed25519_dalek::Signer;
use serde_json::json;

use crate::harness;

use harness::{home_org, kv_wasm, operator_sign, signed_up, typed, wire, Cluster};

const REFUSED: &str = "POST_QUANTUM_REQUIRED";

/// An X25519 backup key's hex, as a release before 1.0.0-rc.41 took it.
fn x25519_key() -> String {
    "ab".repeat(32)
}

/// The Ed25519 recovery key of `seed` (base64url), as a release before 1.0.0-rc.41 took it.
fn ed25519_recovery_key(seed: &[u8; 32]) -> String {
    calimero_identity::b64url(
        &ed25519_dalek::SigningKey::from_bytes(seed)
            .verifying_key()
            .to_bytes(),
    )
}

/// The v1 (Ed25519, `calimero.org-recovery.v1`) recovery signature of `seed`.
fn v1_recovery_signature(seed: &[u8; 32], org: &str, account: &str, nonce: &str) -> String {
    let message = [
        b"calimero.org-recovery.v1\0".as_slice(),
        org.as_bytes(),
        b"\0",
        account.as_bytes(),
        b"\0",
        nonce.as_bytes(),
    ]
    .concat();
    let signature = ed25519_dalek::SigningKey::from_bytes(seed).sign(&message);
    calimero_identity::b64url(&signature.to_bytes())
}

async fn ops(url: &str) -> Client {
    let cl = Client::connect(
        url,
        Policy {
            allow_mock: true,
            ..Policy::default()
        },
    )
    .unwrap();
    cl.use_api_key("ops-secret").await;
    cl
}

/// The format of `node`'s newest recovery file of app `kv`, the operator's.
fn app_format(node: &Node, kv: &str) -> Option<u32> {
    let at = disk::holder_dir(
        node.config.recovery_dir.as_ref().unwrap(),
        &BackupHolder::Operator,
    );
    let newest = disk::files_of(&at, &format!("app-{kv}.")).unwrap().pop()?;
    Some(disk::read(&newest).unwrap().header.format)
}

/// [`app_format`] once `node` has written a file of `kv` (its passes run here).
async fn written(node: &Node, kv: &str) -> Option<u32> {
    for _ in 0..100 {
        let _pass = node.write_recovery().await.unwrap();
        if let Some(format) = app_format(node, kv) {
            return Some(format);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    None
}

/// X25519 backup keys (an organization's, an account's), Ed25519 recovery keys (at
/// creation and set) and an Ed25519 recovery signature are refused
/// `400 POST_QUANTUM_REQUIRED` before any passkey; their hybrid forms work.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn classic_keys_and_signatures_are_refused_post_quantum_required() {
    let c = Cluster::start(3).await;
    let (_, x_wing) = disk::new_keypair();

    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = home_org(&alice).await;
    let e = alice
        .orgs()
        .set_backup_key(&mine, &x25519_key(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let e = alice
        .auth()
        .account_set_backup_key(&x25519_key(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let set = alice
        .orgs()
        .set_backup_key(&mine, &x_wing.to_hex(), Some(&mut apk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(set["key"]["publicKey"], x_wing.to_hex());

    let seed = [7_u8; 32];
    let e = alice
        .orgs()
        .create("Acme", Some(&ed25519_recovery_key(&seed)), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let org = alice
        .orgs()
        .create("Acme", Some(&recovery_hybrid_public(&seed)), None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = alice
        .orgs()
        .recovery_set(&org, Some(Some(&ed25519_recovery_key(&[8; 32]))), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let e = bob
        .orgs()
        .recovery_start(
            &org,
            "n-1",
            &v1_recovery_signature(&seed, &org, &bob_id, "n-1"),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "a v1 signature: {e}");
    let started = bob.start_recovery(&org, &bob_id, &seed).await.unwrap();
    assert!(started["readyAt"].as_u64().is_some(), "{started}");
}

/// The operator upgrading apps: its X25519 backup key is refused, and no recovery
/// file is written until it sets an X-Wing one; then every file is format 3.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn recovery_files_are_format_3_and_an_x25519_operator_key_is_refused() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance.app_upgrades = Authority::Operator;
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let bundle = alice.packages().bundle_put(kv_wasm()).await.unwrap().hash;
    let kv = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let e = ops(&c.urls[1])
        .await
        .ops()
        .set_backup_key(&x25519_key(), Some(&operator_sign))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let node = c.nodes[1].as_ref().unwrap().node.clone();
    let pass = node.write_recovery().await.unwrap();
    assert_eq!(pass.written, 0, "{pass:?}");
    assert!(pass.without_key >= 1, "{pass:?}");
    assert_eq!(app_format(&node, &kv), None);

    let (_, x_wing) = disk::new_keypair();
    let _set = ops(&c.urls[1])
        .await
        .ops()
        .set_backup_key(&x_wing.to_hex(), Some(&operator_sign))
        .await
        .unwrap();
    assert_eq!(written(&node, &kv).await, Some(disk::FORMAT_HYBRID));
}
