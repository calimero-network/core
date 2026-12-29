//! Ids a caller names in a system command: one over the limit is refused where the command is
//! logged, whichever node forwards it
//! ([Limits](https://calimero-network.github.io/core/protocol/limits/)).

use calimero_identity::testing::SoftAuthenticator;
use calimero_node::system::{account_args, SystemCmd};
use calimero_node::types::Account;
use serde_json::{json, Value};

use crate::harness::{home_org, poll, signed_up, typed, wire, Cluster, ORIGIN};
use crate::sign_up::org_invite;

/// A passkey with a credential id of `raw` bytes.
fn passkey(raw: usize) -> SoftAuthenticator {
    let mut pk = SoftAuthenticator::new("localhost", ORIGIN);
    pk.set_credential_id(calimero_identity::random::<1023>()[..raw].to_vec());
    pk
}

/// The sign-up of account `id` with `pk`.
fn sign_up_of(id: &str, pk: &mut SoftAuthenticator) -> SystemCmd {
    let rp = calimero_identity::RelyingParty {
        id: "localhost".into(),
        origins: vec![ORIGIN.into()],
        require_uv: false,
    };
    let challenge = calimero_identity::random::<32>();
    let credential =
        calimero_identity::verify_registration(&rp, &challenge, &pk.register(&challenge)).unwrap();
    let account: Account = serde_json::from_value(json!({
        "accountId": id, "name": id, "createdAt": 0, "passkeys": [credential],
    }))
    .unwrap();
    let args = account_args(&account, None);
    let consent = consent(pk, &format!("account:{id}"), "__create_account", &args);
    SystemCmd::CreateAccount {
        account,
        invite: None,
        refresh: None,
        consent,
        at: 0,
    }
}

fn consent(pk: &mut SoftAuthenticator, subject: &str, method: &str, args: &Value) -> Value {
    let statement = calimero_node::proof::Statement::new(subject, method, args);
    let assertion = pk.assert(&statement.challenge().unwrap());
    serde_json::to_value(calimero_node::proof::Consent {
        statement,
        assertion,
        at: 0,
    })
    .unwrap()
}

/// Every node's system state holds the same rows.
async fn all_agree(c: &Cluster) {
    let nodes = || c.nodes.iter().flatten().map(|r| &r.node);
    poll::until(poll::EVENTUALLY, "the replicas agree", || {
        let mut rows = nodes().map(|n| n.sys(|s| s.to_rows().unwrap()));
        let first = rows.next().unwrap();
        rows.all(|r| r == first)
    })
    .await;
}

/// The longest passkey id that signs up everywhere signs in; a longer one is refused in every
/// way a passkey is registered, and so is any other id that is too long, on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_id_over_the_limit_is_refused_before_it_is_logged() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (_org, invite) = org_invite(&alice, &mut alice_pk).await;
    let org = home_org(&alice).await;
    let code = alice.auth().recovery_create(Some(&mut alice_pk)).await;
    let code = code.map(wire).unwrap()["code"].as_str().unwrap().to_owned();
    let refused = |what: &str, e: calimero_client::Error| {
        assert_eq!(e.code(), Some("REJECTED"), "{what}: {e}");
        assert!(e.to_string().contains("longer than"), "{what}: {e}");
    };
    for (i, raw) in [(0, 685), (1, 700), (2, 1023)] {
        let client = c.client(i);
        let e = client.sign_up(&mut passkey(raw), "eve").await.unwrap_err();
        refused("a sign-up", e);
        let e = client
            .sign_up_invited(&mut passkey(raw), "eve", Some(&invite))
            .await
            .unwrap_err();
        refused("an invited sign-up", e);
        client.use_session(alice.session().await.unwrap()).await;
        let e = client
            .add_passkey(&mut passkey(raw), &mut alice_pk)
            .await
            .unwrap_err();
        refused("another passkey", e);
        let out = c.client(i);
        let begin = out.auth().account_recovery_begin(&code).await.unwrap();
        let begin = wire(begin);
        let new = calimero_client::Passkey::create(&mut passkey(raw), &begin["options"]);
        let e = out
            .auth()
            .account_recovery_start(begin["challengeId"].as_str().unwrap(), &code, new)
            .await
            .unwrap_err();
        refused("a recovery", e);
        // A member nobody is: judged, or refused for its length, but never logged.
        let e = client
            .orgs()
            .set_member(
                &org,
                &"a".repeat(raw * 20),
                typed(json!("admin")),
                Some(&mut alice_pk),
            )
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("REJECTED"), "a member: {e}");
        // A consent by a passkey nobody has, and a sign-in with one.
        let mut unknown = passkey(raw);
        let role = typed(json!("admin"));
        let by = client
            .orgs()
            .set_member(&org, "bob", role, Some(&mut unknown));
        assert!(by.await.is_err(), "a consent by an unknown passkey");
        assert!(c.client(i).sign_in(&mut unknown).await.is_err());
    }
    let mut longest = passkey(684);
    let bob = c.client(1);
    let _session = bob.sign_up(&mut longest, "bob").await.unwrap();
    let _session = c.client(2).sign_in(&mut longest).await.unwrap();
    let (_carol, _pk) = signed_up(&c, 2, "carol").await;
    all_agree(&c).await;
}

/// The leader checks what another node forwards.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_refuses_a_forwarded_id_over_the_limit() {
    let c = Cluster::start(3).await;
    let nodes: Vec<_> = c.nodes.iter().flatten().map(|r| r.node.clone()).collect();
    let cmd = serde_json::to_value(sign_up_of("eve", &mut passkey(700))).unwrap();
    for (from, to) in [(0, 1), (1, 2), (2, 0)] {
        let sent = nodes[from].peer_post(&c.urls[to], "internal/system", &cmd);
        let e = sent.await.unwrap_err().to_string();
        assert!(e.contains("longer than"), "{e}");
    }
    let known =
        |n: &std::sync::Arc<calimero_node::Node>| n.sys(|s| s.accounts.records.contains_key("eve"));
    assert!(!nodes.iter().any(known));
}

/// What a node keeps in memory of the accounts asked for does not grow with ids nobody has.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn ids_nobody_has_are_not_kept_in_memory() {
    let c = Cluster::start(1).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = home_org(&alice).await;
    let (stranger, mut pk) = signed_up(&c, 0, "stranger").await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let kept = || node.sys(|s| s.accounts.records.cached());
    let before = kept();
    for n in 0..20 {
        let id = format!("{n}{}", "a".repeat(3_000_000));
        let role = typed(json!("admin"));
        let named = stranger.orgs().set_member(&org, &id, role, Some(&mut pk));
        assert!(named.await.is_err(), "an account nobody has");
    }
    assert!(kept() < before + 20, "20 ids of 3 MB each are kept");
}
