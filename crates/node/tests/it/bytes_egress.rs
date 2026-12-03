//! Bytes egress ([Bytes egress](https://calimero-network.github.io/core/protocol/blobs/#bytes-egress)):
//! a view's stream to a caller who is neither the app's owner nor a member of its organization
//! goes only when the release declares `bytes.egress` and the owner turned it on; core logs it.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::{Client, Passkey, Request};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::node::CallRequest;
use calimero_node::types::Caller;
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{json, Value};

use crate::common;
use common::{signed_up, typed, wire, Cluster};

const PACKAGE: &str = "com.test.egress-files";
const FILE_LEN: usize = 5000; // one small file, streamed whole
const SHORT_READ_WAIT: Duration = Duration::from_millis(500); // a lagging node's answer, not the 2 s default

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
    open_with(declared, |_| {}).await
}

/// [`open`] on a cluster whose nodes `configure` changes.
async fn open_with(declared: bool, configure: impl Fn(&mut calimero_node::Config)) -> World {
    let c = Cluster::start_with(3, configure).await;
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
    let totals = w
        .alice
        .apps()
        .bytes_egress_log(&w.app)
        .await
        .unwrap()
        .totals;
    assert_eq!((totals.rows, totals.bytes), (3, 3 * FILE_LEN as u64));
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
    let mut streamed = None;
    for _ in 0..100 {
        match stream(&w, carol).await {
            Err(e) if e.code() == Some("UNAVAILABLE") => {
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
            got => {
                streamed = Some(got);
                break;
            }
        }
    }
    assert_eq!(
        streamed.expect("a stream answered").unwrap(),
        file_bytes(),
        "still on"
    );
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

const EGRESS_OFF: &str = "EGRESS_OFF";

/// What `client`'s view `readFile` answers for the world's file, read on its own node.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn read_view(w: &World, client: &Client) -> Result<Value, calimero_client::Error> {
    let got = client
        .apps()
        .view(
            &w.app,
            "readFile",
            Some(json!({ "id": w.file })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await;
    got.map(|v| v.result)
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn read_call(w: &World, client: &Client) -> Result<Value, calimero_client::Error> {
    let got = client
        .apps()
        .call(
            &w.app,
            "touchFile",
            Some(json!({ "id": w.file })),
            None,
            None,
        )
        .await;
    got.map(|v| v.result)
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
fn egress_off(got: Result<Value, calimero_client::Error>, who: &str) {
    let e = got.expect_err(who);
    assert_eq!(e.code(), Some("APP_ERROR"), "{who}: {e}");
    assert!(
        format!("{:?}", e.details()).contains(EGRESS_OFF),
        "{who}: {e}"
    );
}

fn read_ok() -> Value {
    json!({ "size": FILE_LEN.to_string(), "sha256": sha256_hex(&file_bytes()) })
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_with_no_declaration_hands_no_file_bytes_to_a_view_or_a_call() {
    let w = open(false).await;
    egress_off(read_view(&w, &w.alice).await, "the owner's view");
    egress_off(read_call(&w, &w.alice).await, "the owner's call");
    assert_eq!(
        stream(&w, &w.alice).await.unwrap(),
        file_bytes(),
        "a stream passes a ref, not content"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_reads_no_file_bytes_while_egress_is_off_because_a_call_could_copy_them_into_state(
) {
    let mut w = open(true).await;
    egress_off(
        read_view(&w, &w.bob).await,
        "a member's view, declared and off",
    );
    egress_off(
        read_call(&w, &w.bob).await,
        "a member's call, declared and off",
    );
    set(&mut w, true).await;
    assert_eq!(read_view(&w, &w.bob).await.unwrap(), read_ok());
    assert_eq!(read_call(&w, &w.bob).await.unwrap(), read_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn reads_work_within_the_bounds_while_on_and_fail_on_every_node_once_it_is_off() {
    let mut w = open(true).await;
    egress_off(read_view(&w, &w.alice).await, "declared, off");
    set(&mut w, true).await;
    assert_eq!(read_view(&w, &w.alice).await.unwrap(), read_ok());
    assert_eq!(read_call(&w, &w.alice).await.unwrap(), read_ok());
    let over = (1_048_576 + 1).to_string();
    let e = w
        .alice
        .apps()
        .view(
            &w.app,
            "readSum",
            Some(json!({ "id": w.file, "max": over, "rounds": "1" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        format!("{:?}", e.details()).contains("read too large"),
        "{e}"
    );

    set(&mut w, false).await;
    for i in 0..3 {
        let client = w.c.client(i);
        let _s = client.sign_in(&mut w.alice_pk).await;
        egress_off(read_view(&w, &client).await, "off again, a view");
    }
    egress_off(read_call(&w, &w.alice).await, "off again, a call");
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn stale_view(w: &World, client: &Client) -> Result<Value, calimero_client::Error> {
    let got = client
        .apps()
        .view(
            &w.app,
            "readFile",
            Some(json!({ "id": w.file })),
            Some(ViewsRequestConsistency::Stale),
            None,
        )
        .await;
    got.map(|v| v.result)
}

/// A follower that has not applied the turn-off still answers a stale view from its own
/// state, which says on: the view runs, but is told egress is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_behind_the_turn_off_serves_no_bytes_to_a_stale_view() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let client = w.c.client(behind);
    let _s = client.sign_in(&mut w.alice_pk).await;
    assert_eq!(
        stale_view(&w, &client).await.unwrap(),
        read_ok(),
        "on, a stale view reads"
    );

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let group = node.hosted(&w.app).unwrap().id();
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, group);
    set(&mut w, false).await;
    let still_on = node
        .hosted(&w.app)
        .unwrap()
        .read_local(|m, _| m.bytes_egress(false).on_under().is_some());
    assert!(still_on, "the follower must still hold the switch on");
    egress_off(
        stale_view(&w, &client).await,
        "a stale view on the follower behind",
    );
    calimero_log::testing::release_apply(&dir, group);
}

/// A follower whose system state lags cannot confirm the switch with the leader: a view there
/// answers `503` and does not run with a wrong permission, so no "no such file" is cached.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_that_cannot_confirm_egress_answers_503_not_the_off_branch() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let client = w.c.client(behind);
    let _s = client.sign_in(&mut w.alice_pk).await;
    assert_eq!(stale_view(&w, &client).await.unwrap(), read_ok(), "on");

    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _noise = w.alice.orgs().create("Noise", None, None).await.unwrap();
    let req = Request::new(Method::POST, format!("apps/{}/views", w.app)).json(json!({
        "method": "readFile", "args": { "id": w.file }, "consistency": "stale"
    }));
    let got = client.transport().send(req).await.unwrap();
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    assert_eq!(got.status().as_u16(), 503, "{:?}", got.text().await);
}

/// A node behind on system state does not read the move as not having happened: a stream
/// it would serve on the old epoch is refused until it catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_behind_on_system_state_starts_no_stream_after_a_move() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let behind = (0..3)
        .find(|i| {
            !w.c.nodes[*i]
                .as_ref()
                .unwrap()
                .node
                .system
                .status()
                .is_leader
        })
        .unwrap();
    assert_eq!(stream(&w, &w.carol[behind]).await.unwrap(), file_bytes());
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let got = stream(&w, &w.carol[behind]).await;
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let e = got.expect_err("a stream on a node behind the move");
    assert_eq!(e.code(), Some("EGRESS_UNCONFIRMED"), "{e}");
}

/// A leader whose organization state lags (an entry committed, not applied) cannot tell its
/// system state is caught up: a call there reads no bytes and is not logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_on_a_leader_behind_on_organization_state_reads_no_bytes() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let other = (leader + 1) % 3;
    let client = w.c.client(leader);
    let _s = client.sign_in(&mut w.alice_pk).await;
    assert_eq!(
        read_call(&w, &client).await.unwrap(),
        read_ok(),
        "on, caught up"
    );
    let before = w.c.applied_on(leader, &w.app);
    let (erin, _pk) = signed_up(&w.c, other, "erin").await;
    let token = w
        .alice
        .orgs()
        .invite_create(
            &w.org,
            typed(json!({ "role": "member" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let node = w.c.nodes[leader].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let dir = w.c.configs[leader].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let joining = erin.orgs().invite_redeem(&token);
    let calling = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        // A client retries a call the node did not log, so a read that is refused never answers.
        let call = client.apps().call(
            &w.app,
            "touchFile",
            Some(json!({ "id": w.file })),
            None,
            None,
        );
        let got = tokio::time::timeout(std::time::Duration::from_millis(1500), call).await;
        let applied = w.c.applied_on(leader, &w.app);
        calimero_log::testing::release_apply(&dir, tenant);
        (got, applied)
    };
    let (joined, (got, applied)) = tokio::join!(joining, calling);
    let _joined = joined.unwrap();
    assert!(got.is_err(), "a call answered on a lagging leader: {got:?}");
    assert_eq!(applied, before, "nothing was logged");
}

/// An admin removed through the leader does not read the switch on a node whose organization
/// state has not applied the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_admin_does_not_read_the_switch_on_a_node_behind_the_removal() {
    let mut w = open(true).await;
    let behind = (0..3)
        .find(|i| {
            let n = &w.c.nodes[*i].as_ref().unwrap().node;
            !n.system.status().is_leader && !n.leads_org(&w.org)
        })
        .unwrap();
    let (dave, mut dave_pk) = signed_up(&w.c, behind, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let dave_id = s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    dave.apps().bytes_egress_read(&w.app).await.unwrap();

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &dave_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let got = dave.apps().bytes_egress_read(&w.app).await;
    calimero_log::testing::release_apply(&dir, tenant);
    let e = got.expect_err("a removed admin on a node behind the removal");
    assert_eq!(e.code(), Some("UNAVAILABLE"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_arrives_with_egress_off_until_an_admin_there_turns_it_on() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| !sw.on), "off in the target");
    for client in &w.carol {
        not_found(stream(&w, client).await, "moved, off");
    }
    egress_off(
        read_view(&w, &w.alice).await,
        "the owner's view after the move",
    );
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[1]).await.unwrap(), file_bytes());
    assert_eq!(read_view(&w, &w.alice).await.unwrap(), read_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn declaring_again_after_a_release_that_does_not_needs_a_fresh_turn_on() {
    let mut w = open(true).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let plain = common::mpk_parts(PACKAGE, "1.1.0", Some(&wasm), None, "0.1.0", &key);
    let again = common::mpk_with_bytes_egress(PACKAGE, "1.2.0", &wasm, &key);
    for mpk in [plain, again] {
        let _ok = w.alice.packages().upload(mpk, Some(&w.org)).await.unwrap();
    }
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    for version in ["1.1.0", "1.2.0"] {
        let up = w
            .alice
            .apps()
            .upgrade(
                &w.app,
                typed(json!({ "version": version })),
                Some(&mut w.alice_pk),
            )
            .await
            .map(wire)
            .unwrap();
        assert_eq!(up["status"], "ok", "{version}: {up}");
    }
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.declared, "{state:?}");
    assert!(state.switch.is_some_and(|sw| !sw.on), "off after the gap");
    not_found(
        stream(&w, &w.carol[0]).await,
        "declared again, not turned on",
    );
    egress_off(read_view(&w, &w.alice).await, "declared again, a view");
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
}

/// Keeps every node from mirroring a tenant to root, or lets them again.
pub(crate) fn hold_mirrors(c: &Cluster, hold: bool) {
    for config in &c.configs {
        calimero_node::testing::hold_mirror(&config.public_url, hold);
    }
}

/// The switch ends with a move as soon as the organization's own record says so, before root's
/// mirror of it does: no stream, view or call reads bytes on the old consent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_is_off_while_roots_mirror_still_names_the_old_epoch() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    hold_mirrors(&w.c, true);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let node = w.c.nodes[0].as_ref().unwrap().node.clone();
    assert_eq!(
        node.sys(|s| s.apps[&w.app].org.clone()),
        w.org,
        "root's mirror must still lag"
    );
    for client in &w.carol {
        not_found(stream(&w, client).await, "moved, mirror behind");
    }
    egress_off(read_view(&w, &w.alice).await, "a view, mirror behind");
    egress_off(read_call(&w, &w.alice).await, "a call, mirror behind");
    set(&mut w, true).await;
    assert_eq!(
        stream(&w, &w.carol[1]).await.unwrap(),
        file_bytes(),
        "turned on in the target"
    );
    assert_eq!(read_view(&w, &w.alice).await.unwrap(), read_ok());
    hold_mirrors(&w.c, false);
}

/// A node that applied the source letting the app go and not the target taking it holds no
/// record of it but root's mirror, which still says on: it serves nothing from that.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_between_the_two_halves_of_a_move_does_not_trust_roots_mirror() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let behind = (1..3)
        .find(|i| !w.c.nodes[*i].as_ref().unwrap().node.leads_org(&target))
        .unwrap();
    assert_eq!(stream(&w, &w.carol[behind]).await.unwrap(), file_bytes());
    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&target]);
    let dir = w.c.configs[behind].data_dir.clone();
    hold_mirrors(&w.c, true);
    calimero_log::testing::hold_apply(&dir, tenant);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let got = stream(&w, &w.carol[behind]).await;
    calimero_log::testing::release_apply(&dir, tenant);
    hold_mirrors(&w.c, false);
    got.expect_err("a stream on a node between the halves of the move");
}

/// A client of node `i` signed in with `pk` on the package's own page, the frontend the
/// cluster serves (nodes started with `apps_domain` `localhost`).
pub(crate) async fn on_own_page(c: &Cluster, i: usize, pk: &SoftAuthenticator) -> Client {
    let port = url::Url::parse(&c.urls[i]).unwrap().port().unwrap();
    let page = format!(
        "http://{}.localhost:{port}",
        calimero_node::app_host::label(PACKAGE)
    );
    let client = c.client(i);
    let mut there = SoftAuthenticator::with_key(pk, "localhost", &page);
    let _s = client.sign_in_at(&mut there, Some(&page)).await.unwrap();
    let me = client.auth().me().await.map(wire).unwrap();
    assert_eq!(me["app"], PACKAGE, "bound to the app's page: {me}");
    client
}

/// The app's own page runs the release's code under the member's session, so what it reads
/// leaves the organization: egress must be declared and on, and each stream is logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_signed_in_on_the_apps_own_page_streams_as_a_non_member() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let dave_id = s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    let (erin, mut erin_pk) = signed_up(&w.c, 0, "erin").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &erin).await;
    let _s = erin.sign_in(&mut erin_pk).await;
    let page = on_own_page(&w.c, 0, &dave_pk).await;
    let admins = on_own_page(&w.c, 0, &erin_pk).await;
    not_found(stream(&w, &page).await, "a member on the app's page, off");
    not_found(stream(&w, &admins).await, "an admin on the app's page, off");
    assert_eq!(stream(&w, &dave).await.unwrap(), file_bytes(), "console");
    assert!(log(&w).await.is_empty());

    set(&mut w, true).await;
    assert_eq!(stream(&w, &page).await.unwrap(), file_bytes(), "on");
    assert_eq!(stream(&w, &dave).await.unwrap(), file_bytes(), "console");
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "only the page's stream: {rows:?}");
    assert_eq!(rows[0].by, format!("account:{dave_id}"));

    set(&mut w, false).await;
    not_found(stream(&w, &page).await, "off again");
}

pub(crate) async fn set_role(
    alice: &Client,
    pk: &mut SoftAuthenticator,
    org: &str,
    account: &str,
    role: &str,
) {
    let _ok = alice
        .orgs()
        .set_member(org, account, typed(json!(role)), Some(&mut *pk))
        .await
        .unwrap();
}

/// Membership is the organization's own record: a demotion, a removal or a promotion counts
/// before root's mirror has it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_membership_change_counts_for_streams_before_roots_mirror_has_it() {
    let mut w = open(false).await;
    let bob_id = w.bob_id.clone();
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());

    hold_mirrors(&w.c, true);
    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "guest").await;
    not_found(stream(&w, &w.bob).await, "demoted, mirror behind");
    hold_mirrors(&w.c, false);

    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "guest").await;
    hold_mirrors(&w.c, true);
    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "member").await;
    assert_eq!(
        stream(&w, &w.bob).await.unwrap(),
        file_bytes(),
        "promoted, mirror behind"
    );

    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    not_found(stream(&w, &w.bob).await, "removed, mirror behind");
    hold_mirrors(&w.c, false);
}

/// A member of the organization an app left is no member of the app's, whatever root's mirror
/// still names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_of_the_old_organization_is_outside_a_moved_app_before_the_mirror_lands() {
    let mut w = open(false).await;
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    assert_eq!(stream(&w, &w.bob).await.unwrap(), file_bytes());
    hold_mirrors(&w.c, true);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    not_found(stream(&w, &w.bob).await, "moved, mirror behind");
    assert_eq!(stream(&w, &w.alice).await.unwrap(), file_bytes(), "owner");
    hold_mirrors(&w.c, false);
}

/// `POST /apps/{app}/egress/bytes` with `{ on }` and, if given, a step-up answer.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn ask(w: &World, on: bool, confirm: Option<Value>) -> Result<Value, calimero_client::Error> {
    let mut body = json!({ "on": on });
    if let Some(c) = confirm {
        body["confirm"] = c;
    }
    let path = format!("apps/{}/egress/bytes", w.app);
    w.alice
        .transport()
        .json(Request::new(Method::POST, path).json(body))
        .await
}

/// The node's challenge for `{ on }`, answered with alice's passkey.
async fn answer(w: &mut World, on: bool) -> Value {
    let e = ask(w, on, None).await.unwrap_err();
    let d = e.details().cloned().unwrap();
    let raw = calimero_identity::from_b64url(d["challenge"].as_str().unwrap()).unwrap();
    json!({ "challengeId": d["challengeId"], "assertion": w.alice_pk.get(&raw) })
}

/// A stale or replayed step-up answers nothing: a challenge is for one `{ on }` and one use.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_replayed_or_retargeted_passkey_step_up_does_not_flip_the_switch() {
    let mut w = open(true).await;
    let for_on = answer(&mut w, true).await;
    let e = ask(&w, false, Some(for_on)).await.unwrap_err();
    assert!(matches!(refusal(&e).0, 400 | 401 | 403 | 412), "{e}");
    assert!(
        log_switch_off(&w).await,
        "an answer for on is no answer for off"
    );
    let once = answer(&mut w, true).await;
    let _ok = ask(&w, true, Some(once.clone())).await.unwrap();
    let e = ask(&w, true, Some(once)).await.unwrap_err();
    assert!(
        matches!(refusal(&e).0, 400 | 401 | 403 | 412),
        "replayed: {e}"
    );
}

async fn log_switch_off(w: &World) -> bool {
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    state.switch.is_none_or(|sw| !sw.on)
}

const BIG_LEN: usize = 8 << 20; // a file that cannot sit in the socket buffers
const BIG_PARTS: usize = 6; // times the stream names it

/// Opens a stream of the big file `BIG_PARTS` times on `client` without reading its body.
async fn open_big(w: &World, client: &Client, file: &str) -> reqwest::Response {
    let parts = vec![json!({ "id": file }); BIG_PARTS];
    let req = Request::new(Method::POST, format!("apps/{}/views", w.app))
        .json(json!({ "method": "streamParts", "args": { "parts": parts } }));
    client.transport().send(req).await.unwrap()
}

async fn big_file(w: &World) -> String {
    let body: Vec<u8> = (0..BIG_LEN).map(|n| (n % 253) as u8).collect();
    let put = w
        .alice
        .call_with_body(&w.app, "putBody", &json!({}), None, body)
        .await
        .unwrap();
    applied_everywhere(&w.c, &w.app, put.index).await;
    s(&put.result)
}

/// Reads the rest of `resp`: its bytes and whether the body ended without an error.
async fn drain(mut resp: reqwest::Response) -> (usize, bool) {
    let mut bytes = 0;
    loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => bytes += chunk.len(),
            Ok(None) => return (bytes, true),
            Err(_) => return (bytes, false),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn turning_egress_off_cuts_a_non_members_stream_in_progress_and_not_a_members() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let mut outsider = open_big(&w, &w.carol[0], &file).await;
    let mut member = open_big(&w, &w.bob, &file).await;
    let first = outsider.chunk().await.unwrap().unwrap();
    let _first_member = member.chunk().await.unwrap().unwrap();
    set(&mut w, false).await;
    tokio::time::sleep(std::time::Duration::from_millis(800)).await;
    let (rest, whole) = drain(outsider).await;
    assert!(!whole, "the non-member's stream ended whole");
    assert!(
        first.len() + rest < BIG_PARTS * BIG_LEN,
        "the non-member received {} bytes",
        first.len() + rest
    );
    let (rest, whole) = drain(member).await;
    assert!(
        whole && rest > BIG_PARTS * BIG_LEN - (1 << 20),
        "{rest} {whole}"
    );
}

/// A stream's re-check that cannot be answered for a moment (its node lags on system state)
/// is not a turn-off: the stream goes on and ends whole once the node catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_failed_re_check_does_not_cut_a_non_members_stream() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let mut outsider = open_big(&w, &w.carol[behind], &file).await;
    let mut received = outsider.chunk().await.unwrap().unwrap().len();

    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _noise = w.alice.orgs().create("Noise", None, None).await.unwrap();
    let until = std::time::Instant::now() + std::time::Duration::from_millis(1200);
    let mut cut = false;
    while std::time::Instant::now() < until {
        match outsider.chunk().await {
            Ok(Some(chunk)) => received += chunk.len(),
            Ok(None) => break,
            Err(_) => {
                cut = true;
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    assert!(
        !cut,
        "cut after {received} bytes by a check it could not answer"
    );
    let (rest, whole) = drain(outsider).await;
    assert!(
        whole && received + rest >= BIG_PARTS * BIG_LEN,
        "{received} {rest}"
    );
}

/// A check that stays unanswered is not a turn-off either, but it does not keep a stream going
/// for ever: past the grace the stream is cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_re_check_unanswered_past_the_grace_cuts_a_non_members_stream() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_grace(&cfg.data_dir, std::time::Duration::from_secs(1));
    })
    .await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let mut outsider = open_big(&w, &w.carol[behind], &file).await;
    let _first = outsider.chunk().await.unwrap().unwrap();

    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _noise = w.alice.orgs().create("Noise", None, None).await.unwrap();
    let began = std::time::Instant::now();
    let mut cut = false;
    while began.elapsed() < std::time::Duration::from_secs(3) {
        match outsider.chunk().await {
            Ok(Some(_)) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            Ok(None) => break,
            Err(_) => {
                cut = true;
                break;
            }
        }
    }
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    assert!(
        cut,
        "not cut after {:?} without a confirmation",
        began.elapsed()
    );
    assert!(began.elapsed() < std::time::Duration::from_millis(2500));
}

const LOGGED: u64 = 1_005; // rows written, past the log's 1,000
const ROW_BYTES: u64 = 3; // bytes each row says it streamed

/// The log route keeps the newest 1,000 rows, and its totals still count every stream.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_log_route_trims_its_rows_and_keeps_counting_in_its_totals() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let node = w.c.nodes[leader].as_ref().unwrap().node.clone();
    let rows = (0..LOGGED).map(|n| {
        let node = node.clone();
        let app = w.app.clone();
        async move {
            let args =
                json!({ "refs": [hex::encode([n as u8; 32])], "by": "public", "bytes": ROW_BYTES });
            let row = CallRequest::host(app, "__egressed", args, Caller::System);
            node.call(&row).await.unwrap()
        }
    });
    let _logged = futures_util::future::join_all(rows).await;
    let log = w.alice.apps().bytes_egress_log(&w.app).await.unwrap();
    assert_eq!(log.rows.len(), 1_000, "the rows are trimmed");
    assert_eq!(log.totals.rows, LOGGED, "the totals count what was trimmed");
    assert_eq!(log.totals.bytes, LOGGED * ROW_BYTES);
}

/// A watched view that cannot confirm the switch sends nothing, instead of an answer of off
/// the client would hold as the app's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_watched_view_pushes_no_off_answer_while_its_node_cannot_confirm_the_switch() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let other = (leader + 2) % 3;
    let client = w.c.client(behind);
    let _s = client.sign_in(&mut w.alice_pk).await;
    let mut stream = client.watch_stream(&w.app, None).await.unwrap();
    let watch = client
        .add_watch(
            &w.app,
            &stream.id,
            "watchFile",
            json!({ "id": w.file }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        watch.answer,
        read_ok(),
        "on, the watch starts with the bytes read"
    );
    let (erin, _pk) = signed_up(&w.c, other, "erin").await;
    let token = w
        .alice
        .orgs()
        .invite_create(
            &w.org,
            typed(json!({ "role": "member" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let joining = erin.orgs().invite_redeem(&token);
    let watching = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let _put = w
            .alice
            .call_with_body(&w.app, "putBody", &json!({}), None, file_bytes())
            .await
            .unwrap();
        let mut frames = Vec::new();
        let until = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
        while let Ok(Some(f)) = tokio::time::timeout_at(until, stream.frames.next()).await {
            frames.push(f);
        }
        calimero_log::testing::release_apply(&dir, tenant);
        frames
    };
    let (joined, frames) = tokio::join!(joining, watching);
    let _joined = joined.unwrap();
    assert!(frames.is_empty(), "pushed while unconfirmed: {frames:?}");
}
