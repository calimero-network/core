//! A node started `--post-quantum-only`
//! ([Post-quantum only](https://calimero-network.github.io/core/operate/deployment/#post-quantum-only))
//! refuses, before anything is proposed, every classic shape the post-quantum
//! migration still takes: an X25519 backup key, an Ed25519 recovery key or
//! recovery signature, and an import of a holder sealed to X25519; it writes
//! no format-1 recovery file; and `GET /health` says so. A node without the
//! flag in the same cluster keeps taking them. Its sealed handshake is
//! `crates/sealed/tests/roundtrip.rs`'s `a_post_quantum_only_node_opens_hybrid_sessions_only`,
//! its session tokens `hybrid_signatures`, its releases `cluster`.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

use std::time::Duration;

use calimero_client::{Client, Policy};
use calimero_identity::recovery::{recovery_hybrid_public, recovery_public, sign_recovery};
use calimero_node::recovery_disk::{self as disk, KeyKind};
use calimero_node::system::{Authority, BackupHolder};
use calimero_node::Node;
use serde_json::{json, Value};

use crate::harness;

use harness::{home_org, kv_wasm, operator_sign, signed_up, typed, wire, Cluster};

const REFUSED: &str = "POST_QUANTUM_REQUIRED";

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

/// Every node post-quantum only: `/health` names it; X25519 backup keys (an
/// organization's, an account's), Ed25519 recovery keys (at
/// creation and set) and an Ed25519 recovery signature are refused
/// `400 POST_QUANTUM_REQUIRED` before any passkey; their hybrid forms work.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_post_quantum_only_cluster_refuses_classic_keys_and_signatures() {
    let c = Cluster::start_with(3, |cfg| cfg.post_quantum_only = true).await;
    let health: Value = reqwest::get(format!("{}health", c.urls[0]))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["postQuantumOnly"], json!(true), "{health}");

    let (_, x25519) = disk::new_keypair(KeyKind::X25519);
    let (_, x_wing) = disk::new_keypair(KeyKind::XWing);

    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mine = home_org(&alice).await;
    let e = alice
        .orgs()
        .set_backup_key(&mine, &x25519.to_hex(), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let e = alice
        .auth()
        .account_set_backup_key(&x25519.to_hex(), None)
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
        .create("Acme", Some(&recovery_public(&seed)), None)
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
        .recovery_set(&org, Some(Some(&recovery_public(&[8; 32]))), None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let e = bob
        .orgs()
        .recovery_start(&org, "n-1", &sign_recovery(&seed, &org, &bob_id, "n-1"))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "a v1 signature: {e}");
    let started = bob.start_recovery(&org, &bob_id, &seed).await.unwrap();
    assert!(started["readyAt"].as_u64().is_some(), "{started}");
}

/// Node 1 without the flag, nodes 2 and 3 with it, the operator upgrading apps.
/// Node 2 refuses the operator's X25519 backup key; set through node 1: node 1 writes format-1 files to it as
/// before, node 2 writes none and counts its apps as without a key. Once the
/// key is an X-Wing one, node 2 writes format 3.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_post_quantum_only_node_writes_no_format_1_recovery_file() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance.app_upgrades = Authority::Operator;
        cfg.post_quantum_only = cfg.node_id != 1;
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

    let (_, x25519) = disk::new_keypair(KeyKind::X25519);
    let e = ops(&c.urls[1])
        .await
        .ops()
        .set_backup_key(&x25519.to_hex(), Some(&operator_sign))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some(REFUSED), "{e}");
    let _set = ops(&c.urls[0])
        .await
        .ops()
        .set_backup_key(&x25519.to_hex(), Some(&operator_sign))
        .await
        .unwrap();
    let classic = c.nodes[0].as_ref().unwrap().node.clone();
    let strict = c.nodes[1].as_ref().unwrap().node.clone();
    assert_eq!(
        written(&classic, &kv).await,
        Some(disk::FORMAT_X25519),
        "a node without the flag"
    );
    let pass = strict.write_recovery().await.unwrap();
    assert_eq!(pass.written, 0, "{pass:?}");
    assert!(pass.without_key >= 1, "{pass:?}");
    assert_eq!(app_format(&strict, &kv), None);

    let (_, x_wing) = disk::new_keypair(KeyKind::XWing);
    let _set = ops(&c.urls[1])
        .await
        .ops()
        .set_backup_key(&x_wing.to_hex(), Some(&operator_sign))
        .await
        .unwrap();
    assert_eq!(written(&strict, &kv).await, Some(disk::FORMAT_HYBRID));
}
