//! Bytes egress ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)):
//! a view's stream to a caller who is neither the app's owner nor a member of its organization
//! goes only when the release declares `bytes.egress` and the owner turned it on; core logs it.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use serde_json::{json, Value};

use crate::common;
use common::{signed_up, typed, wire, Cluster};

const PACKAGE: &str = "com.test.egress-files";
const FILE_LEN: usize = 5000; // one small file, streamed whole

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

/// The node's refusal as `(status, code)`.
fn refusal(e: &calimero_client::Error) -> (u16, String) {
    match e {
        calimero_client::Error::Api { status, code, .. } => (*status, code.clone()),
        other => panic!("{other:?}"),
    }
}

fn file_bytes() -> Vec<u8> {
    (0..FILE_LEN).map(|n| (n % 251) as u8).collect()
}

struct World {
    c: Cluster,
    alice: Client,
    alice_pk: SoftAuthenticator,
    org: String,
    app: String,
    file: String,
    /// Bob is a member of alice's organization.
    bob: Client,
    bob_id: String,
    /// Carol is signed in on every node and is no member.
    carol: Vec<Client>,
    carol_pk: SoftAuthenticator,
}

async fn applied_everywhere(c: &Cluster, app: &str, index: u64) {
    for _ in 0..100 {
        if (0..c.nodes.len()).all(|i| c.applied_on(i, app) >= index) {
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    panic!("not every replica applied entry {index}");
}

/// Makes `who` a member of `org` at `role`, invited by `alice`.
async fn join(alice: &Client, pk: &mut SoftAuthenticator, org: &str, role: &str, who: &Client) {
    let token = alice
        .orgs()
        .invite_create(org, typed(json!({ "role": role })), Some(&mut *pk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ok = who.orgs().invite_redeem(&token).await.unwrap();
}

/// An app of alice's organization anyone signed in reaches, from a release that declares
/// `bytes.egress` when `declared`, holding one file.
async fn open(declared: bool) -> World {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let (carol0, mut carol_pk) = signed_up(&c, 2, "carol").await;
    let mut carol = vec![];
    for i in 0..2 {
        let client = c.client(i);
        let _s = client.sign_in(&mut carol_pk).await;
        carol.push(client);
    }
    carol.push(carol0);
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    join(&alice, &mut alice_pk, &org, "member", &bob).await;
    let _s = bob.sign_in(&mut bob_pk).await;
    let bob_id = s(&bob.auth().me().await.map(wire).unwrap()["accountId"]);
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let mpk = if declared {
        common::mpk_with_bytes_egress(PACKAGE, "1.0.0", &wasm, &key)
    } else {
        common::mpk_parts(PACKAGE, "1.0.0", Some(&wasm), None, "0.1.0", &key)
    };
    let _ok = alice.packages().upload(mpk, Some(&org)).await.unwrap();
    let app = s(&alice
        .apps()
        .create(typed(json!({
            "name": "files", "org": org, "package": PACKAGE, "version": "1.0.0",
            "grants": [{ "kind": "anyone" }]
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let put = alice
        .call_with_body(&app, "putBody", &json!({}), None, file_bytes())
        .await
        .unwrap();
    applied_everywhere(&c, &app, put.index).await;
    World {
        c,
        alice,
        alice_pk,
        org,
        app,
        file: s(&put.result),
        bob,
        bob_id,
        carol,
        carol_pk,
    }
}

/// What `client` receives streaming the world's file whole.
#[allow(
    clippy::result_large_err,
    reason = "the client's own error type, as its calls return it"
)]
async fn stream(w: &World, client: &Client) -> Result<Vec<u8>, calimero_client::Error> {
    let mut out = Vec::new();
    client
        .view_stream_to(
            &w.app,
            "streamParts",
            &json!({ "parts": [{ "id": w.file }] }),
            None,
            &mut out,
        )
        .await
        .map(|_done| out)
}

async fn set(w: &mut World, on: bool) {
    let _logged = w
        .alice
        .apps()
        .bytes_egress_set(&w.app, on, Some(&mut w.alice_pk))
        .await
        .unwrap();
}

async fn log(w: &World) -> Vec<calimero_client::types::BytesEgressLogRowsItem> {
    w.alice.apps().bytes_egress_log(&w.app).await.unwrap().rows
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
fn not_found(got: Result<Vec<u8>, calimero_client::Error>, who: &str) {
    let e = got.expect_err(who);
    assert_eq!(refusal(&e), (404, "NOT_FOUND".to_owned()), "{who}: {e}");
}

/// Members stream with no declaration; a non-member is refused when the release declares
/// nothing, and the owner cannot switch on what is not declared.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn without_a_declaration_a_member_streams_and_a_non_member_does_not() {
    let mut w = open(false).await;
    assert_eq!(
        stream(&w, &w.alice).await.unwrap(),
        file_bytes(),
        "the owner"
    );
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes(), "a member");
    for client in &w.carol {
        not_found(stream(&w, client).await, "a non-member");
    }
    let e = w
        .alice
        .apps()
        .bytes_egress_set(&w.app, true, Some(&mut w.alice_pk))
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), (409, "BYTES_EGRESS_NOT_DECLARED".to_owned()));
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(!state.declared && state.switch.is_none(), "{state:?}");
    assert!(log(&w).await.is_empty(), "nothing left the app");
}

/// Declared and off (the default after install) is `404`; on, a non-member streams from any
/// node and each stream is logged with who, what and how many bytes; members are never logged;
/// off again stops non-members at once on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_declared_egress_streams_only_while_the_owner_has_it_on_and_is_logged() {
    let mut w = open(true).await;
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(
        state.declared && state.switch.is_none(),
        "off by default: {state:?}"
    );
    for client in &w.carol {
        not_found(stream(&w, client).await, "declared but off");
    }
    assert_eq!(
        stream(&w, &w.bob).await.unwrap(),
        file_bytes(),
        "a member, off"
    );

    set(&mut w, true).await;
    for client in &w.carol {
        assert_eq!(stream(&w, client).await.unwrap(), file_bytes(), "on");
    }
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());
    assert_eq!(stream(&w, &w.alice).await.unwrap(), file_bytes());
    let carol_id = s(&w.carol[0].auth().me().await.map(wire).unwrap()["accountId"]);
    let rows = log(&w).await;
    assert_eq!(rows.len(), 3, "one row per non-member stream: {rows:?}");
    for (n, row) in rows.iter().enumerate() {
        assert_eq!(row.seq, n as u64 + 1);
        assert_eq!(row.refs, [w.file.clone()]);
        assert_eq!((row.ref_count, row.bytes), (1, FILE_LEN as u64));
        assert_eq!(row.by, format!("account:{carol_id}"));
    }

    let (key_id, key) = w.carol[0]
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut w.carol_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(1);
    agent.use_api_key(&key).await;
    assert_eq!(
        stream(&w, &agent).await.unwrap(),
        file_bytes(),
        "a key of a non-member"
    );
    assert_eq!(log(&w).await.last().unwrap().by, format!("key:{key_id}"));

    set(&mut w, false).await;
    for client in &w.carol {
        not_found(stream(&w, client).await, "off again");
    }
    not_found(stream(&w, &agent).await, "off again, a key");
    assert_eq!(
        stream(&w, &w.bob).await.unwrap(),
        file_bytes(),
        "a member, off again"
    );
    assert_eq!(stream(&w, &w.alice).await.unwrap(), file_bytes());
    assert_eq!(log(&w).await.len(), 4, "refused streams are not logged");
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| !sw.on));
}

/// An API key is judged by the account that owns it: the owner's key streams like the owner and
/// is not logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_key_of_a_member_streams_as_a_member_with_no_declaration() {
    let mut w = open(false).await;
    let (_id, key) = w
        .alice
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut w.alice_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(2);
    agent.use_api_key(&key).await;
    assert_eq!(stream(&w, &agent).await.unwrap(), file_bytes());
    assert!(log(&w).await.is_empty());
}

/// Only the owner or an admin of the organization flips the switch or reads the log, and the
/// switch needs a passkey both ways.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_owner_or_an_admin_with_a_passkey_flips_the_switch_and_reads_the_log() {
    let mut w = open(true).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;

    let (_id, key) = w
        .alice
        .auth()
        .apikey_create(typed(json!({ "apps": [w.app] })), Some(&mut w.alice_pk))
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(0);
    agent.use_api_key(&key).await;
    for (who, client) in [
        ("a member", &w.bob),
        ("a non-member", &w.carol[0]),
        ("a key", &agent),
    ] {
        let apps = client.apps();
        for e in [
            apps.bytes_egress_set(&w.app, true, None).await.unwrap_err(),
            apps.bytes_egress_read(&w.app).await.unwrap_err(),
            apps.bytes_egress_log(&w.app).await.unwrap_err(),
        ] {
            assert!(matches!(refusal(&e).0, 401 | 403 | 404), "{who}: {e}");
        }
    }
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_none(), "no refused attempt switched it");

    for on in [true, false] {
        let e = w
            .alice
            .apps()
            .bytes_egress_set(&w.app, on, None)
            .await
            .unwrap_err();
        assert_eq!(refusal(&e), (412, "CONFIRM_REQUIRED".to_owned()), "on={on}");
    }
    let _logged = dave
        .apps()
        .bytes_egress_set(&w.app, true, Some(&mut dave_pk))
        .await
        .unwrap();
    let state = dave.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(
        state.switch.is_some_and(|sw| sw.on),
        "an admin switched it on"
    );
    assert!(dave
        .apps()
        .bytes_egress_log(&w.app)
        .await
        .unwrap()
        .rows
        .is_empty());
    let e = w
        .alice
        .apps()
        .bytes_egress_set(&w.app, false, None)
        .await
        .unwrap_err();
    assert_eq!(
        refusal(&e),
        (412, "CONFIRM_REQUIRED".to_owned()),
        "off needs a passkey too"
    );
    assert_eq!(
        stream(&w, &w.carol[1]).await.unwrap(),
        file_bytes(),
        "still on"
    );
}

/// No route and no method of the app writes or drops a row: the node's own commands are reserved.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_app_and_its_callers_cannot_write_or_drop_the_log() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let before = log(&w).await;
    for method in ["__egressed", "__bytes_egress"] {
        let args = json!({ "refs": [w.file], "by": "account:x", "bytes": 1, "on": false });
        let e = w
            .alice
            .apps()
            .call(&w.app, method, Some(args), None, None)
            .await
            .unwrap_err();
        assert!(matches!(refusal(&e).0, 400 | 403 | 404), "{method}: {e}");
    }
    assert_eq!(log(&w).await, before);
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| sw.on));
}

/// A member removed from the organization is a non-member from then on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_member_streams_as_a_non_member() {
    let mut w = open(false).await;
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    not_found(stream(&w, &w.bob).await, "a removed member");
}

/// The switch and the log are the app's own state: after its leader stops, the others answer
/// the same, the switch holds and the log goes on from where it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_switch_and_the_log_are_the_same_on_every_replica_after_a_leader_change() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let before = log(&w).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let other = (leader + 1) % 3;
    let survivor = w.c.client(other);
    let _s = survivor.sign_in(&mut w.alice_pk).await;
    let seen = survivor.apps().bytes_egress_log(&w.app).await.unwrap().rows;
    assert_eq!(seen, before, "a follower's answer");

    w.c.stop(leader).await;
    let mut now = None;
    for _ in 0..100 {
        if let Ok(rows) = survivor.apps().bytes_egress_log(&w.app).await {
            now = Some(rows.rows);
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    assert_eq!(now.expect("a new leader answered"), before);
    let state = survivor.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| sw.on), "the switch held");
    let carol = &w.carol[other];
    assert_eq!(stream(&w, carol).await.unwrap(), file_bytes(), "still on");
    let rows = survivor.apps().bytes_egress_log(&w.app).await.unwrap().rows;
    assert_eq!(rows.iter().map(|r| r.seq).collect::<Vec<_>>(), [1, 2]);
}

/// An upgrade to a release that newly declares egress is red and leaves the switch off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_that_newly_declares_egress_is_red_and_leaves_the_switch_off() {
    let mut w = open(false).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let declares = common::mpk_with_bytes_egress(PACKAGE, "1.1.0", &wasm, &key);
    let _ok = w
        .alice
        .packages()
        .upload(declares, Some(&w.org))
        .await
        .unwrap();
    let update = w.alice.apps().update(&w.app).await.map(wire).unwrap();
    assert_eq!(update["available"]["class"], "red", "{update}");
    assert_eq!(
        update["available"]["reasons"][0]["code"], "bytesEgress",
        "{update}"
    );
    let up = w
        .alice
        .apps()
        .upgrade(
            &w.app,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(
        state.declared && state.switch.is_none(),
        "declared, still off: {state:?}"
    );
    for client in &w.carol {
        not_found(stream(&w, client).await, "newly declared, off");
    }
}
