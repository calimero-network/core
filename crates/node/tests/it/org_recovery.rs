//! Organization recovery ([Organization recovery](https://calimero-network.github.io/core/protocol/organizations/#recovery)) through the API, on a
//! three-node cluster: an owner who lost every passkey gets the organization
//! back with its recovery seed, after the delay; a wrong seed, a non-owner, a
//! rotated seed and a node writing to the log on its own recover nothing; a
//! hybrid key ([Hybrid recovery keys](https://calimero-network.github.io/core/protocol/organizations/#hybrid-recovery-keys))
//! takes only hybrid signatures, and waits for every node to take it.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

use calimero_client::types::OrgRole;
use calimero_client::{Client, Request};
use calimero_identity::recovery::{
    recovery_hybrid_public, recovery_public, sign_recovery, sign_recovery_v2,
};
use calimero_node::system::SystemCmd;
use calimero_node::types::RECOVERY_DELAY_SECS;
use serde_json::{json, Value};

use crate::harness;

use harness::{kv_wasm, signed_up, typed, wire, Cluster};
use reqwest::Method;

async fn account_of(client: &Client) -> String {
    client.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// Moves every node's clock by `secs`.
fn advance(c: &Cluster, secs: u64) {
    let ms = i64::try_from(secs * 1000).unwrap();
    for r in c.nodes.iter().flatten() {
        r.node.advance_clock(ms);
    }
}

fn code(e: &calimero_client::Error) -> Option<&str> {
    e.code()
}

/// Alice creates an organization with a recovery key, then loses every
/// passkey. Signed up again with a new passkey, she starts a recovery with
/// the seed; every member sees it; it finishes only after the delay, and
/// only for the account the seed signed for. Then the new account owns the
/// organization and its apps, and the old one reaches neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_who_lost_every_passkey_recovers_the_org() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = account_of(&bob).await;
    let seed = calimero_identity::recovery::new_recovery_seed();
    let org = alice
        .orgs()
        .create("Acme", Some(&recovery_public(&seed)), None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Member, Some(&mut apk))
        .await
        .unwrap();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": bundle, "org": org })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let o = bob
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["recovery"]["publicKey"], json!(recovery_public(&seed)));
    assert_eq!(o["recovery"]["pending"], Value::Null);

    // Every passkey lost: alice signs up again, with a new passkey.
    drop(apk);
    let (again, mut again_pk) = signed_up(&c, 2, "alice-again").await;
    let again_id = account_of(&again).await;
    let started = again.start_recovery(&org, &again_id, &seed).await.unwrap();
    let ready = started["readyAt"].as_u64().unwrap();
    assert_eq!(
        ready - started["startedAt"].as_u64().unwrap(),
        RECOVERY_DELAY_SECS
    );
    // Every member sees it.
    let o = bob
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["recovery"]["pending"]["account"], json!(again_id));
    assert_eq!(o["recovery"]["pending"]["readyAt"], json!(ready));

    // Not before the delay; not for anyone else.
    let e = again
        .orgs()
        .recovery_finish(&org, Some(&mut again_pk))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("RECOVERY_NOT_READY"), "{e}");
    advance(&c, RECOVERY_DELAY_SECS);
    let (carol, mut cpk) = signed_up(&c, 0, "carol").await;
    let e = carol
        .orgs()
        .recovery_finish(&org, Some(&mut cpk))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("NOT_FOUND"), "{e}");

    let done = again
        .orgs()
        .recovery_finish(&org, Some(&mut again_pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(done["previousOwners"], json!([account_of(&alice).await]));
    let o = again
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["members"][&again_id], json!("owner"));
    assert_eq!(o["members"][&bob_id], json!("member"));
    assert!(o["members"].get(account_of(&alice).await).is_none());
    assert_eq!(o["recovery"]["pending"], Value::Null);
    // The app moved with the organization; the old account reaches neither.
    let a = again.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(a["owner"], json!(again_id));
    assert!(alice.orgs().get(&org, None, None, None).await.is_err());
    assert!(alice.apps().get(&app).await.is_err());
    // The new owner acts for the organization with the new passkey.
    let _ = again
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut again_pk))
        .await
        .map(wire)
        .unwrap();
}

/// A wrong seed, a member who is not the owner, a rotated seed and a replayed
/// signature recover nothing; neither does a node that writes a recovery to
/// the system log without the seed or the recovering account's passkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_wrong_seed_a_non_owner_a_rotated_seed_and_a_node_recover_nothing() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = account_of(&bob).await;
    // Created without a key, as every organization before this change.
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Admin, Some(&mut apk))
        .await
        .unwrap();
    assert!(alice
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap()
        .get("recovery")
        .is_none());
    let seed = [5_u8; 32];
    let e = bob.start_recovery(&org, &bob_id, &seed).await.unwrap_err();
    assert_eq!(code(&e), Some("WRONG_RECOVERY_KEY"), "{e}");

    // Only the owner sets it, with a passkey: an admin cannot.
    let e = bob
        .orgs()
        .recovery_set(&org, Some(Some(&recovery_public(&seed))), Some(&mut bpk))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("FORBIDDEN"), "{e}");
    let e = alice
        .orgs()
        .recovery_set(&org, Some(Some(&recovery_public(&seed))), None)
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("CONFIRM_REQUIRED"), "{e}");
    let _ = alice
        .orgs()
        .recovery_set(&org, Some(Some(&recovery_public(&seed))), Some(&mut apk))
        .await
        .unwrap();

    // A wrong seed is refused; the right one starts, once at a time.
    let e = bob
        .start_recovery(&org, &bob_id, &[6; 32])
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("WRONG_RECOVERY_KEY"), "{e}");
    let nonce = "n-1";
    let signed = json!({ "nonce": nonce, "signature": sign_recovery(&seed, &org, &bob_id, nonce) });
    let _ = bob
        .transport()
        .json(Request::new(Method::POST, format!("orgs/{org}/recovery/start")).json(signed.clone()))
        .await
        .unwrap();
    let e = bob.start_recovery(&org, &bob_id, &seed).await.unwrap_err();
    assert_eq!(code(&e), Some("RECOVERY_PENDING"), "{e}");

    // Only the owner cancels; the cancelled signature does not start again.
    assert!(bob
        .orgs()
        .recovery_cancel(&org, Some(&mut bpk))
        .await
        .is_err());
    let _ = alice
        .orgs()
        .recovery_cancel(&org, Some(&mut apk))
        .await
        .unwrap();
    let e = bob
        .orgs()
        .recovery_start(&org, nonce, &sign_recovery(&seed, &org, &bob_id, nonce))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("REJECTED"), "{e}");

    // A node logging a start the seed signed for someone else, or a finish
    // without the account's passkey, is refused where it applies.
    let node = &c.nodes[0].as_ref().unwrap().node;
    let redirected = SystemCmd::StartRecovery {
        org: org.clone(),
        account: account_of(&alice).await,
        nonce: "n-2".into(),
        signature: sign_recovery(&seed, &org, &bob_id, "n-2"),
        at: 0,
    };
    assert!(node.sys_write(&redirected).await.is_err());
    let _ = bob.start_recovery(&org, &bob_id, &seed).await.unwrap();
    advance(&c, RECOVERY_DELAY_SECS);
    let forged_finish = SystemCmd::FinishRecovery {
        org: org.clone(),
        at: u64::MAX,
        actor: bob_id.clone(),
        consent: Value::Null,
    };
    assert!(node.sys_write(&forged_finish).await.is_err());

    // Rotation cancels the recovery under way and retires the old seed.
    let new_seed = [7_u8; 32];
    let _ = alice
        .orgs()
        .recovery_set(
            &org,
            Some(Some(&recovery_public(&new_seed))),
            Some(&mut apk),
        )
        .await
        .unwrap();
    let e = bob
        .orgs()
        .recovery_finish(&org, Some(&mut bpk))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("NOT_FOUND"), "{e}");
    let e = bob.start_recovery(&org, &bob_id, &seed).await.unwrap_err();
    assert_eq!(code(&e), Some("WRONG_RECOVERY_KEY"), "{e}");
    let o = alice
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["members"][account_of(&alice).await], json!("owner"));
    assert_eq!(
        o["recovery"]["publicKey"],
        json!(recovery_public(&new_seed))
    );

    // Removing the key: nothing to recover with.
    let _ = alice
        .orgs()
        .recovery_set(&org, Some(None), Some(&mut apk))
        .await
        .map(wire)
        .unwrap();
    let e = bob
        .start_recovery(&org, &bob_id, &new_seed)
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("WRONG_RECOVERY_KEY"), "{e}");
}

async fn new_org(client: &Client, recovery_key: Option<&str>) -> String {
    client
        .orgs()
        .create("Acme", recovery_key, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// The seed's hybrid key, once registered, takes only a hybrid (v2) signature:
/// the same seed's Ed25519 (v1) signature, which a quantum attacker could forge
/// from the key's Ed25519 half, starts nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_hybrid_recovery_key_takes_only_hybrid_signatures() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = account_of(&bob).await;
    let seed = [7_u8; 32];
    let org = new_org(&alice, Some(&recovery_public(&seed))).await;
    // Rotated to the same seed's hybrid key, by the owner with a passkey.
    let _ = alice
        .orgs()
        .recovery_set(
            &org,
            Some(Some(&recovery_hybrid_public(&seed))),
            Some(&mut apk),
        )
        .await
        .unwrap();
    let o = alice
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        o["recovery"]["publicKey"],
        json!(recovery_hybrid_public(&seed))
    );

    let e = bob
        .orgs()
        .recovery_start(&org, "n-1", &sign_recovery(&seed, &org, &bob_id, "n-1"))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("WRONG_RECOVERY_KEY"), "a v1 signature: {e}");
    // A hybrid signature by another seed whose Ed25519 half is this seed's.
    let mine =
        calimero_identity::from_b64url(&sign_recovery_v2(&seed, &org, &bob_id, "n-2")).unwrap();
    let theirs =
        calimero_identity::from_b64url(&sign_recovery_v2(&[8; 32], &org, &bob_id, "n-2")).unwrap();
    let mixed = calimero_identity::b64url(&[&mine[..64], &theirs[64..]].concat());
    let e = bob
        .orgs()
        .recovery_start(&org, "n-2", &mixed)
        .await
        .unwrap_err();
    assert_eq!(
        code(&e),
        Some("WRONG_RECOVERY_KEY"),
        "a mixed signature: {e}"
    );

    let started = bob.start_recovery(&org, &bob_id, &seed).await.unwrap();
    assert!(started["readyAt"].as_u64().is_some(), "{started}");
}

/// Below the cluster version that brings `hybridRecoveryKeys` (a node still
/// advertises 1.0.0-rc.40, which refuses a hybrid key and signature as
/// malformed), a hybrid key is refused `409 FEATURE_NOT_ACTIVE`, at creation and
/// before any passkey when set; an organization with an Ed25519 key recovers as
/// before, the client signing v1 once the hybrid signature is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_hybrid_recovery_key_waits_for_every_node_on_the_release_that_takes_it() {
    const RC40: &str = "1.0.0-rc.40";
    let c = Cluster::start_with(3, |cfg| {
        if cfg.node_id == 3 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(RC40));
        }
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = account_of(&bob).await;
    let seed = [7_u8; 32];

    let e = alice
        .orgs()
        .create("Acme", Some(&recovery_hybrid_public(&seed)), None)
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("FEATURE_NOT_ACTIVE"), "{e}");
    assert_eq!(e.details().unwrap()["feature"], "hybridRecoveryKeys", "{e}");

    let org = new_org(&alice, Some(&recovery_public(&seed))).await;
    let e = alice
        .orgs()
        .recovery_set(&org, Some(Some(&recovery_hybrid_public(&seed))), None)
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("FEATURE_NOT_ACTIVE"), "{e}");
    let e = bob
        .orgs()
        .recovery_start(&org, "n-1", &sign_recovery_v2(&seed, &org, &bob_id, "n-1"))
        .await
        .unwrap_err();
    assert_eq!(code(&e), Some("FEATURE_NOT_ACTIVE"), "{e}");

    let started = bob.start_recovery(&org, &bob_id, &seed).await.unwrap();
    assert!(started["readyAt"].as_u64().is_some(), "{started}");
}
