//! What one organization and one account keep in the system state is bounded: teams per
//! organization (`maxTeamsPerOrg`) and metadata bytes per organization and per owning account
//! (`maxMetadataBytesPerOrg`, `maxMetadataBytesPerAccount`), and publisher keys per organization,
//! refused `429 QUOTA_EXCEEDED`; and
//! `GET /orgs/{org}` answers its teams and members in pages.
//! [Quotas](https://calimero-network.github.io/core/protocol/limits/#quotas)

use calimero_client::types::TeamJoin;
use calimero_client::{Client, Request};
use calimero_identity::testing::SoftAuthenticator;
use reqwest::Method;
use serde_json::{json, Value};

use crate::harness;

use harness::{signed_up, typed, wire, Cluster};

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

async fn new_team(
    c: &Client,
    org: &str,
    name: &str,
) -> Result<String, Box<calimero_client::Error>> {
    let v = c
        .orgs()
        .team_create(org, name, TeamJoin::Invite, None)
        .await
        .map(wire)?;
    Ok(s(&v["teamId"]))
}

/// JSON metadata of `bytes` bytes.
fn metadata(bytes: usize) -> Value {
    json!("x".repeat(bytes - 2))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn teams_and_metadata_are_bounded_per_organization_and_account() {
    let c = Cluster::start(3).await;
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let _ok = ops
        .ops()
        .quotas_set(
            typed(json!({
                "maxTeamsPerOrg": 2,
                "maxMetadataBytesPerOrg": 30_000,
                "maxMetadataBytesPerAccount": 40_000,
            })),
            Some(&harness::operator_sign),
        )
        .await
        .unwrap();
    let (alice, _a) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let org2 = s(&alice
        .orgs()
        .create("Acme Two", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);

    let t1 = new_team(&alice, &org, "one").await.unwrap();
    let _t2 = new_team(&alice, &org, "two").await.unwrap();
    let err = new_team(&alice, &org, "three").await.unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");

    // 15 000 + 15 000 fit the organization's 30 000; a third does not.
    let _ok = alice.orgs().metadata(&org, metadata(15_000)).await.unwrap();
    let _ok = alice
        .orgs()
        .team_update(&org, &t1, None, None, None, Some(metadata(15_000)))
        .await
        .unwrap();
    let me = s(&alice.auth().me().await.map(wire).unwrap()["accountId"]);
    let err = alice
        .orgs()
        .member_metadata(&org, &me, metadata(100))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");
    // Alice's other organization fits its own bound, not hers: 30 000 + 15 000 > 40 000.
    let err = alice
        .orgs()
        .metadata(&org2, metadata(15_000))
        .await
        .unwrap_err();
    assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");
    let _ok = alice
        .orgs()
        .metadata(&org2, metadata(10_000))
        .await
        .unwrap();
    // Shrinking always passes.
    let _ok = alice.orgs().metadata(&org, metadata(10)).await.unwrap();

    let o = alice.orgs().get(&org, None, None).await.map(wire).unwrap();
    assert_eq!(o["teams"].as_object().unwrap().len(), 2, "{o}");
    assert_eq!(o["metadata"], metadata(10));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_answers_its_members_in_pages() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
        .await
        .map(wire)
        .unwrap();
    let _r = bob.orgs().invite_redeem(&s(&token["token"])).await.unwrap();
    let mut teams = Vec::new();
    for name in ["one", "two", "three"] {
        teams.push(new_team(&alice, &org, name).await.unwrap());
    }
    teams.sort();

    let all = alice.orgs().get(&org, None, None).await.map(wire).unwrap();
    assert_eq!(all["teams"].as_object().unwrap().len(), 3, "{all}");
    assert_eq!(all["members"].as_object().unwrap().len(), 2, "{all}");
    assert_eq!(all["next"], Value::Null, "{all}");
    let caller = all["members"]
        .as_object()
        .unwrap()
        .iter()
        .find(|(_, role)| **role == json!("owner"))
        .map(|(k, _)| k.clone())
        .unwrap();

    // One member a page, plus the caller's own row; every page holds all the teams.
    let (mut members, mut after) = (Vec::new(), None::<String>);
    loop {
        let page = alice
            .orgs()
            .get(&org, after.as_deref(), Some(1))
            .await
            .map(wire)
            .unwrap();
        assert_eq!(page["teams"].as_object().unwrap().len(), 3, "{page}");
        let ids = page["members"].as_object().unwrap();
        assert!((1..=2).contains(&ids.len()), "{page}");
        assert!(ids.contains_key(&caller), "{page}");
        members.extend(ids.keys().filter(|k| **k != caller).cloned());
        after = page["next"].as_str().map(str::to_owned);
        if after.is_none() {
            break;
        }
    }
    let want: Vec<String> = all["members"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    members.push(caller.clone());
    members.sort();
    let mut want = want;
    want.sort();
    assert_eq!(members, want);
    let mut teams_seen: Vec<String> = all["teams"].as_object().unwrap().keys().cloned().collect();
    teams_seen.sort();
    assert_eq!(teams_seen, teams);

    for (cursor, limit, code) in [
        (None, Some(101), "BAD_LIMIT"),
        (Some("!!"), None, "BAD_CURSOR"),
    ] {
        let err = alice.orgs().get(&org, cursor, limit).await.unwrap_err();
        assert_eq!(err.code(), Some(code), "{err}");
    }
}

/// The number of publisher keys an organization binds is bounded: one more answers
/// `429 QUOTA_EXCEEDED` on every node, and one it binds already is bound again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn publisher_keys_are_bounded_per_organization() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let elsewhere = c.client(1);
    elsewhere.use_session(alice.session().await.unwrap()).await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for n in 0..MAX_PUBLISHER_KEYS_PER_ORG {
        let bound = bind(&alice, &mut pk, &org, n).await;
        assert!(bound.is_ok(), "key {n}: {:?}", bound.err());
    }
    for at in [&alice, &elsewhere] {
        let err = bind(at, &mut pk, &org, MAX_PUBLISHER_KEYS_PER_ORG)
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some("QUOTA_EXCEEDED"), "{err}");
    }
    let again = bind(&elsewhere, &mut pk, &org, 0).await;
    assert!(again.is_ok(), "{:?}", again.err());
}

/// `state_caps::MAX_PUBLISHER_KEYS_PER_ORG`.
const MAX_PUBLISHER_KEYS_PER_ORG: usize = 32;

/// Publisher key `n` bound to `org`.
async fn bind(
    at: &Client,
    pk: &mut SoftAuthenticator,
    org: &str,
    n: usize,
) -> Result<(), Box<calimero_client::Error>> {
    let key = ed25519_dalek::SigningKey::from_bytes(&[u8::try_from(n + 1).unwrap(); 32]);
    let binding = crate::cluster::publisher_binding(at, &key, org).await;
    let request = Request::new(Method::POST, format!("orgs/{org}/publishers")).json(binding);
    let _bound = at.transport().confirmed(request, pk).await?;
    Ok(())
}
