//! What the account holder sees of what their passkeys did
//! (`GET /auth/activity`): each sign-in, with the app and origin its session
//! is bound to, and each change a passkey approved (a step-up), with its
//! method and subject, newest first. A refresh is no sign-in. Nobody else
//! sees it: another account reads only its own, and an API key is refused.

use std::sync::Arc;
use std::time::Duration;

use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::cluster_version::Feature;
use serde_json::{json, Value};

use crate::harness;

use harness::{signed_up, typed, wire, Cluster, ORIGIN};

/// The listed entries, newest first.
fn entries(list: &Value) -> Vec<Value> {
    list["items"].as_array().unwrap().clone()
}

/// A passkey that moves every node's app clock while it signs: the time a person takes
/// between a ceremony's two requests.
struct SlowPasskey {
    inner: SoftAuthenticator,
    nodes: Vec<Arc<calimero_node::Node>>,
    ms: i64,
}

impl calimero_client::Passkey for SlowPasskey {
    fn create(&mut self, options: &Value) -> calimero_identity::Registration {
        calimero_client::Passkey::create(&mut self.inner, options)
    }

    fn get(&mut self, challenge: &[u8]) -> calimero_identity::Assertion {
        for n in &self.nodes {
            n.advance_clock(self.ms);
        }
        calimero_client::Passkey::get(&mut self.inner, challenge)
    }
}

/// A sign-up's sign-in is listed at the time the sign-up committed (its passkey's
/// `lastSignInAt`), and its passkey was added when the sign-up began (the account's
/// `createdAt`, which the passkey signs, `system::account_args`): seconds apart when the
/// person takes seconds between the two requests, and a second apart whenever the two
/// straddle one. `sign_ins_and_approvals_are_listed_with_their_passkey` took them as one time
/// and failed then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_sign_up_is_listed_at_its_commit() {
    let c = Cluster::start(3).await;
    c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .require_features(&[Feature::ChangeWaits])
        .await
        .unwrap();
    let nodes = c
        .nodes
        .iter()
        .flatten()
        .map(|r| Arc::clone(&r.node))
        .collect();
    let mut pk = SlowPasskey {
        inner: SoftAuthenticator::new("localhost", ORIGIN),
        nodes,
        ms: 3_000,
    };
    let laptop = c.client(0);
    let _s = laptop.sign_up(&mut pk, "alice").await.unwrap();
    let me = laptop.auth().me().await.map(wire).unwrap();
    let added = me["passkeys"][0]["addedAt"].as_u64().unwrap();
    let signed_in = me["passkeys"][0]["lastSignInAt"].as_u64().unwrap();
    let list = laptop
        .auth()
        .activity_list(None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(entries(&list)[0]["at"].as_u64(), Some(signed_in), "{list}");
    assert!(
        signed_in >= added + 3,
        "the passkey was added when the sign-up began, three seconds before it signed in: \
         added {added}, signed in {signed_in}"
    );
}

/// A sign-up is a sign-in; later sign-ins and step-ups are listed newest
/// first, each with the passkey that made it; a refresh adds nothing; the
/// same entries are read through every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn sign_ins_and_approvals_are_listed_with_their_passkey() {
    let c = Cluster::start(3).await;
    // A change is recorded only from the cluster version that brings `ChangeWaits`.
    c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .require_features(&[Feature::ChangeWaits])
        .await
        .unwrap();
    let (laptop, mut pk) = signed_up(&c, 0, "alice").await;
    let me = laptop.auth().me().await.map(wire).unwrap();
    let cred = me["passkeyId"].clone();
    let added = me["passkeys"][0]["addedAt"].as_u64().unwrap();
    // The sign-up's sign-in is at its commit, the passkey added as it began, at most
    // as long before as the ceremony took (`a_slow_sign_up_is_listed_at_its_commit`).
    let signed_in = me["passkeys"][0]["lastSignInAt"].as_u64().unwrap();
    assert!(
        added <= signed_in,
        "added {added} after signing in {signed_in}"
    );

    let list = laptop
        .auth()
        .activity_list(None, None)
        .await
        .map(wire)
        .unwrap();
    // The node writes every key of an entry (`ActivityView`), so the route's answer
    // type does too: a sign-in names no method nor subject (`null`).
    assert_eq!(
        entries(&list),
        vec![json!({
            "at": signed_in, "passkey": cred, "kind": "signIn", "app": null, "origin": null,
            "method": null, "subject": null,
            "credentialId": null, "change": null, "readyAt": null,
        })],
        "{list}"
    );

    // A step-up: the approval, by the passkey that made it.
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let (_id, key) = laptop
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let list = laptop
        .auth()
        .activity_list(None, None)
        .await
        .map(wire)
        .unwrap();
    let newest = &entries(&list)[0];
    assert_eq!(newest["kind"], "approval", "{list}");
    assert_eq!(newest["method"], "__create_api_key", "{list}");
    assert_eq!(newest["passkey"], cred, "{list}");
    let approved = newest["at"].as_u64().unwrap();
    assert!(approved > added, "{list}");

    // An added passkey (approved by the first) signs in on another node.
    let mut phone_key = SoftAuthenticator::new("localhost", ORIGIN);
    let phone_cred = laptop.add_passkey(&mut phone_key, &mut pk).await.unwrap();
    let phone = c.client(1);
    let _s = phone.sign_in(&mut phone_key).await.unwrap();

    // A refresh is no sign-in.
    let _s = laptop.refresh().await.unwrap();

    for i in 0..3 {
        let at = c.client(i);
        at.use_session(phone.session().await.unwrap()).await;
        let list = at.auth().activity_list(None, None).await.map(wire).unwrap();
        let got: Vec<(Value, Value, Value)> = entries(&list)
            .iter()
            .map(|e| (e["kind"].clone(), e["passkey"].clone(), e["method"].clone()))
            .collect();
        // Entries of one second come in no fixed order, so each side is sorted.
        let want = vec![
            (json!("signIn"), json!(phone_cred), Value::Null),
            (json!("approval"), cred.clone(), json!("__add_passkey")),
            (json!("passkeyAdded"), cred.clone(), Value::Null),
            (json!("approval"), cred.clone(), json!("__create_api_key")),
            (json!("signIn"), cred.clone(), Value::Null),
        ];
        let (mut got, mut want) = (got, want);
        got.sort_by_key(|g| format!("{g:?}"));
        want.sort_by_key(|g| format!("{g:?}"));
        assert_eq!(got, want, "node {i}: {list}");
    }

    // The API key is the account's, but not its holder's session.
    let machine = c.client(2);
    machine.use_api_key(&key).await;
    let e = machine
        .auth()
        .activity_list(None, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("403"), "{e}");
}

/// Another account's activity is never listed: each account reads its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_account_reads_only_its_own_activity() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, _bob_pk) = signed_up(&c, 1, "bob").await;
    let alices = alice.auth().me().await.map(wire).unwrap()["passkeyId"].clone();
    let bobs = bob.auth().me().await.map(wire).unwrap()["passkeyId"].clone();
    let _key = alice
        .auth()
        .apikey_create(typed(json!({ "label": "ci" })), Some(&mut alice_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();

    let list = bob
        .auth()
        .activity_list(None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(entries(&list).len(), 1, "{list}");
    assert!(
        entries(&list).iter().all(|e| e["passkey"] == bobs),
        "{list}"
    );
    let list = alice
        .auth()
        .activity_list(None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(entries(&list).len(), 2, "{list}");
    assert!(
        entries(&list).iter().all(|e| e["passkey"] == alices),
        "{list}"
    );

    // Signed out, nobody reads any.
    let e = c
        .client(2)
        .auth()
        .activity_list(None, None)
        .await
        .unwrap_err()
        .to_string();
    assert!(e.starts_with("401"), "{e}");
}
