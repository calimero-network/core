//! Changes that wait ([Changes that wait](https://calimero-network.github.io/core/protocol/identities/#changes-that-wait))
//! through the API, on a three-node cluster at the cluster version that brings them:
//! removing a passkey and replacing the recovery code wait a day, shown to every signed-in
//! device, cancelled by another passkey but not by a newer one; signing a device out stays
//! immediate; rotating an organization's recovery key waits three days; the security alerts
//! list each change.

use calimero_client::types::AccountChange;
use calimero_client::Client;
use calimero_identity::recovery::{new_recovery_seed, recovery_public};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::cluster_version::Feature;
use calimero_node::types::{ACCOUNT_CHANGE_DELAY_SECS, RECOVERY_KEY_CHANGE_DELAY_SECS};
use serde_json::{json, Value};

use crate::harness;

use harness::{signed_up, wire, Cluster, ORIGIN};

/// Moves every node's clock by `secs`, as `tests/it/recovery.rs` does.
fn advance(c: &Cluster, secs: u64) {
    let ms = i64::try_from(secs * 1000).unwrap();
    for r in c.nodes.iter().flatten() {
        r.node.advance_clock(ms);
    }
}

/// A cluster whose logged version brings the waits, on every node.
async fn waiting_cluster() -> Cluster {
    let c = Cluster::start(3).await;
    let first = &c.nodes[0].as_ref().unwrap().node;
    first
        .require_features(&[Feature::ChangeWaits])
        .await
        .unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
    while !c
        .nodes
        .iter()
        .flatten()
        .all(|n| n.node.sys(|s| s.cluster_brings(Feature::SecurityAlerts)))
    {
        assert!(
            std::time::Instant::now() < deadline,
            "the version never came"
        );
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    c
}

fn removal(id: &str) -> AccountChange {
    AccountChange::RemovePasskey {
        credential_id: id.to_owned(),
    }
}

async fn alert_kinds(client: &Client) -> Vec<String> {
    let list = client
        .auth()
        .alert_list(None, None)
        .await
        .map(wire)
        .unwrap();
    let mut kinds: Vec<String> = list["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["kind"].as_str().unwrap().to_owned())
        .collect();
    kinds.reverse();
    kinds
}

/// Removing a passkey waits a day: every signed-in device sees it under way, the passkey
/// still signs in, and signing its device out ends that session at once. Finishing early is
/// refused with `readyAt`; after the wait the passkey is gone. Another passkey cancels a
/// removal; a passkey added within the wait cannot, and the older passkey removes it at once.
/// The alerts list each change.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn removing_a_passkey_waits_a_day_and_another_passkey_cancels_it() {
    let c = waiting_cluster().await;
    let (laptop, mut pk) = signed_up(&c, 0, "alice").await;
    let mut phone_pk = SoftAuthenticator::new("localhost", ORIGIN);
    let phone_id = laptop.add_passkey(&mut phone_pk, &mut pk).await.unwrap();
    let phone = c.client(1);
    let _s = phone.sign_in(&mut phone_pk).await.unwrap();
    // Past the wait in which the phone counts as newly added.
    advance(&c, 2 * ACCOUNT_CHANGE_DELAY_SECS);

    let started = laptop
        .auth()
        .passkey_remove(&phone_id, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    let pending = &started["pending"];
    assert_eq!(pending["kind"], json!("removePasskey"), "{started}");
    assert_eq!(
        pending["readyAt"].as_u64().unwrap() - pending["startedAt"].as_u64().unwrap(),
        ACCOUNT_CHANGE_DELAY_SECS
    );
    // The phone itself sees the removal under way, and is still signed in.
    let me = phone.auth().me().await.map(wire).unwrap();
    assert_eq!(
        me["pendingChanges"][0]["credentialId"],
        json!(phone_id),
        "{me}"
    );
    assert_eq!(me["passkeys"].as_array().unwrap().len(), 2, "{me}");

    // Signing the phone out is immediate.
    let sessions = laptop
        .auth()
        .sessions_list(None, None)
        .await
        .map(wire)
        .unwrap();
    let phone_session = sessions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["passkey"] == json!(phone_id))
        .unwrap()["session"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = laptop.auth().session_revoke(&phone_session).await.unwrap();
    let e = phone.auth().me().await.unwrap_err();
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");

    // Not before the wait.
    let e = laptop
        .auth()
        .change_finish(removal(&phone_id))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CHANGE_NOT_READY"), "{e}");
    advance(&c, ACCOUNT_CHANGE_DELAY_SECS);
    let _ok = laptop
        .auth()
        .change_finish(removal(&phone_id))
        .await
        .unwrap();
    let me = laptop.auth().me().await.map(wire).unwrap();
    assert_eq!(me["passkeys"].as_array().unwrap().len(), 1, "{me}");
    assert!(
        me["pendingChanges"].as_array().is_none_or(Vec::is_empty),
        "{me}"
    );

    // Another passkey cancels a removal.
    let mut key_pk = SoftAuthenticator::new("localhost", ORIGIN);
    let key_id = laptop.add_passkey(&mut key_pk, &mut pk).await.unwrap();
    advance(&c, 2 * ACCOUNT_CHANGE_DELAY_SECS);
    let started = laptop
        .auth()
        .passkey_remove(&key_id, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert!(started["pending"].is_object(), "{started}");
    let other = c.client(2);
    let _s = other.sign_in(&mut key_pk).await.unwrap();
    let e = other
        .auth()
        .change_cancel(removal(&key_id), Some(&mut key_pk))
        .await
        .unwrap_err();
    assert_eq!(
        e.code(),
        Some("REJECTED"),
        "the removed passkey saves itself: {e}"
    );

    // A passkey added now cannot cancel it.
    let mut thief_pk = SoftAuthenticator::new("localhost", ORIGIN);
    let thief_id = laptop.add_passkey(&mut thief_pk, &mut pk).await.unwrap();
    let thief = c.client(1);
    let _s = thief.sign_in(&mut thief_pk).await.unwrap();
    let e = thief
        .auth()
        .change_cancel(removal(&key_id), Some(&mut thief_pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("PASSKEY_TOO_NEW"), "{e}");
    let _ok = laptop
        .auth()
        .change_cancel(removal(&key_id), Some(&mut pk))
        .await
        .unwrap();
    // The older passkey removes the new one at once.
    let gone = laptop
        .auth()
        .passkey_remove(&thief_id, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert!(gone["pending"].is_null(), "{gone}");
    let e = thief.auth().me().await.unwrap_err();
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "its sessions ended: {e}");

    // Entries of one second list in no fixed order among themselves.
    let mut kinds = alert_kinds(&laptop).await;
    kinds.sort();
    assert_eq!(
        kinds,
        [
            "passkeyAdded",
            "passkeyAdded",
            "passkeyAdded",
            "passkeyRemovalCancelled",
            "passkeyRemovalPending",
            "passkeyRemovalPending",
            "passkeyRemoved",
            "passkeyRemoved",
        ]
    );
}

/// Replacing the recovery code waits a day, the old code still working; rotating an
/// organization's recovery key waits three days, the owner finishing it after.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn replacing_the_code_and_rotating_an_org_key_wait() {
    let c = waiting_cluster().await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let first = alice
        .auth()
        .recovery_create(Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        first["pending"],
        Value::Null,
        "the first code works at once"
    );
    let second = alice
        .auth()
        .recovery_create(Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(
        second["pending"]["kind"],
        json!("replaceRecoveryCode"),
        "{second}"
    );
    // The old code still begins a recovery; the new one does not yet.
    let anyone = c.client(1);
    let _begun = anyone
        .auth()
        .account_recovery_begin(first["code"].as_str().unwrap())
        .await
        .unwrap();
    let e = anyone
        .auth()
        .account_recovery_begin(second["code"].as_str().unwrap())
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("UNAUTHENTICATED"), "{e}");
    advance(&c, ACCOUNT_CHANGE_DELAY_SECS);
    let _ok = alice
        .auth()
        .change_finish(AccountChange::RecoveryCode)
        .await
        .unwrap();
    let _begun = anyone
        .auth()
        .account_recovery_begin(second["code"].as_str().unwrap())
        .await
        .unwrap();

    let seed = new_recovery_seed();
    let org = alice
        .orgs()
        .create("Acme", Some(&recovery_public(&seed)), None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let next = new_recovery_seed();
    let set = alice
        .orgs()
        .recovery_set(&org, Some(Some(&recovery_public(&next))), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    let ready = set["pending"]["readyAt"]
        .as_u64()
        .unwrap_or_else(|| panic!("{set}"));
    assert_eq!(
        ready - set["pending"]["startedAt"].as_u64().unwrap(),
        RECOVERY_KEY_CHANGE_DELAY_SECS
    );
    let e = alice
        .orgs()
        .recovery_key_change_finish(&org)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CHANGE_NOT_READY"), "{e}");
    let o = alice.orgs().get(&org, None, None).await.map(wire).unwrap();
    assert_eq!(o["recovery"]["publicKey"], json!(recovery_public(&seed)));
    assert_eq!(o["recovery"]["rotation"]["readyAt"], json!(ready));
    advance(&c, RECOVERY_KEY_CHANGE_DELAY_SECS);
    let _ok = alice.orgs().recovery_key_change_finish(&org).await.unwrap();
    let o = alice.orgs().get(&org, None, None).await.map(wire).unwrap();
    assert_eq!(o["recovery"]["publicKey"], json!(recovery_public(&next)));
    assert!(o["recovery"].get("rotation").is_none(), "{o}");
}
