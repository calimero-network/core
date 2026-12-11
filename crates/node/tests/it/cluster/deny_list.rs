//! The signed deny-list (`crates/node/src/deny_list.rs`): a release version its signer never
//! promoted is refused at install and at create, whatever the registry serves later.

use super::*;
use crate::common;

/// The package every test here publishes, under [`publisher`].
const PACKAGE: &str = "com.test.denied";

/// A publisher key no other test uses, trusted as a deny-list signer by these nodes only.
fn publisher() -> ed25519_dalek::SigningKey {
    ed25519_dalek::SigningKey::from_bytes(&[42; 32])
}

fn signer() -> String {
    calimero_bundle::derive_signer_id_did_key(publisher().verifying_key().as_bytes())
}

/// `sequence`'s list from [`publisher`], denying each of `versions` of [`PACKAGE`].
fn deny_list(sequence: u64, versions: &[&str]) -> Value {
    let entries: Vec<calimero_bundle::DenyEntry> = versions
        .iter()
        .map(|v| calimero_bundle::DenyEntry {
            package: PACKAGE.to_owned(),
            version: (*v).to_owned(),
            reason: Some("never promoted".to_owned()),
        })
        .collect();
    calimero_bundle::sign_deny_list(sequence, &entries, &publisher()).unwrap()
}

async fn install(alice: &Client, version: &str) -> Result<Value, Box<Error>> {
    alice
        .packages()
        .install(PACKAGE, version, None)
        .await
        .map(wire)
        .map_err(Box::new)
}

async fn create(alice: &Client, name: &str, version: &str) -> Result<Value, Box<Error>> {
    alice
        .apps()
        .create(typed(
            json!({ "name": name, "package": PACKAGE, "version": version }),
        ))
        .await
        .map(wire)
        .map_err(Box::new)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_denied_version_is_refused_and_an_older_or_missing_list_strips_nothing() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let kv = kv_wasm();
    for v in ["1.0.0", "1.1.0", "1.2.0", "1.3.0"] {
        registry.publish(PACKAGE, v, mpk(PACKAGE, v, &kv, &publisher()));
    }
    let mut c = common::Cluster::start_with(3, |cfg| {
        cfg.registry = Some(url.clone());
        cfg.allow_unsigned_bundles = false;
        cfg.allow_package_uploads = false;
        calimero_node::testing::trust_deny_list_signer(&cfg.data_dir, &signer());
    })
    .await;
    let (alice, _pk) = common::signed_up(&c, 0, "alice").await;

    // No list from a trusted signer ever verified: its releases fail closed.
    let e = install(&alice, "1.0.0").await.unwrap_err();
    assert_eq!(e.code(), Some("DENY_LIST_UNAVAILABLE"), "{e}");

    registry.serve_deny_lists(Some(vec![deny_list(2, &["1.1.0"])]));
    let _ok = install(&alice, "1.0.0").await.unwrap();
    let e = install(&alice, "1.1.0").await.unwrap_err();
    assert_eq!(e.code(), Some("VERSION_DENIED"), "{e}");

    // A registry rolled back to an older list, then dropping the route, strips nothing.
    registry.serve_deny_lists(Some(vec![deny_list(1, &[])]));
    let e = install(&alice, "1.1.0").await.unwrap_err();
    assert_eq!(e.code(), Some("VERSION_DENIED"), "{e}");
    registry.serve_deny_lists(None);
    let e = install(&alice, "1.1.0").await.unwrap_err();
    assert_eq!(e.code(), Some("VERSION_DENIED"), "{e}");

    // A version denied after it was installed makes no new app. The install of another
    // version fetches the newer list.
    let _app = create(&alice, "before", "1.0.0").await.unwrap();
    registry.serve_deny_lists(Some(vec![deny_list(3, &["1.1.0", "1.0.0"])]));
    let _ok = install(&alice, "1.2.0").await.unwrap();
    let e = create(&alice, "after", "1.0.0").await.unwrap_err();
    assert_eq!(e.code(), Some("VERSION_DENIED"), "{e}");

    // The accepted sequence outlives a restart: with the registry serving only the older
    // list, the node judges by the one it stored, and does not fail closed.
    registry.serve_deny_lists(Some(vec![deny_list(1, &[])]));
    c.restart(0, |_| {}).await;
    let e = install(&alice, "1.1.0").await.unwrap_err();
    assert_eq!(e.code(), Some("VERSION_DENIED"), "{e}");
    let _ok = install(&alice, "1.3.0").await.unwrap();
}
