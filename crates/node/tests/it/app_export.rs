//! Whole-app export and per-ref export ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)):
//! the owner and the organization's members take an app's state and files out whatever the app's
//! code does and whatever the egress switch says.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

#![allow(clippy::disallowed_methods)]

use calimero_client::{Client, Request};
use reqwest::Method;
use serde_json::json;

use crate::bytes_egress::{file_bytes, open, s};
use crate::common::{signed_up, typed, wire, Cluster};

const BIG_LEN: usize = 16 * 1024 * 1024 + 1000; // a file of two segments

/// The `len` bytes `putFile(len, seed)` writes: splitmix64 words, little endian.
fn stream(len: usize, seed: u64) -> Vec<u8> {
    let mut state = seed;
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        out.extend_from_slice(&(z ^ (z >> 31)).to_le_bytes());
    }
    out.truncate(len);
    out
}

fn refusal(e: &calimero_client::Error) -> (u16, String) {
    match e {
        calimero_client::Error::Api { status, code, .. } => (*status, code.clone()),
        other => panic!("{other:?}"),
    }
}

/// Uploads a file of `len` bytes of `seed`'s stream into `app` and answers its id.
async fn put(client: &Client, app: &str, len: usize, seed: u64) -> String {
    let bytes = std::io::Cursor::new(stream(len, seed));
    let up = client.upload_file(app, bytes, len as u64).await.unwrap();
    s(&up["id"])
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn export_ref(
    client: &Client,
    app: &str,
    id: &str,
) -> Result<Vec<u8>, calimero_client::Error> {
    let mut out = Vec::new();
    client.export_ref(app, id, &mut out).await.map(|_| out)
}

/// The calls every node ran for `app`, from its metrics.
async fn calls_run(c: &Cluster, app: &str) -> u64 {
    let mut total = 0;
    for i in 0..c.nodes.len() {
        let ops = c.client(i);
        ops.use_api_key("ops-secret").await;
        let metrics = ops.ops().metrics().await.unwrap();
        total += (metrics.lines())
            .filter(|l| l.starts_with("calimero_app_calls_total{") && l.contains(app))
            .filter_map(|l| l.rsplit(' ').next()?.parse::<f64>().ok())
            .sum::<f64>() as u64;
    }
    total
}

/// A member takes the whole app and a ref out, with no egress declaration and the switch off:
/// the files equal what was stored, the state holds their records, no app code runs and each
/// export is logged for the owner.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_exports_the_whole_app_and_one_ref_without_running_app_code() {
    let w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 7).await;
    let small = put(&w.alice, &w.app, 70_000, 9).await;
    let held = [
        (w.file.clone(), file_bytes()),
        (big.clone(), stream(BIG_LEN, 7)),
        (small.clone(), stream(70_000, 9)),
    ];
    let before = calls_run(&w.c, &w.app).await;

    let dir = tempfile::tempdir().unwrap();
    let manifest = w.bob.export_app(&w.app, dir.path()).await.unwrap();
    assert_eq!(manifest.app, w.app);
    assert!(manifest.index > 0 && manifest.at_ms > 0);
    assert_eq!(manifest.refs.len(), held.len(), "{manifest:?}");
    for (id, bytes) in &held {
        let got = std::fs::read(dir.path().join(calimero_client::REFS_DIR).join(id)).unwrap();
        assert!(got == *bytes, "file {id} equals what was stored");
        let listed = manifest.refs.iter().find(|r| r.id == *id).unwrap();
        assert_eq!(listed.size, bytes.len() as u64);
    }
    let state = std::fs::read(dir.path().join(calimero_client::STATE_FILE)).unwrap();
    assert_eq!(state.len() as u64, manifest.state.size);
    let raw: Vec<u8> = hex::decode(&big).unwrap();
    assert!(
        state.windows(32).any(|w| w == raw.as_slice()),
        "the state holds the record of a file"
    );
    assert!(dir.path().join(calimero_client::MANIFEST_FILE).exists());

    for (id, bytes) in &held {
        assert!(
            export_ref(&w.bob, &w.app, id).await.unwrap() == *bytes,
            "ref {id}"
        );
    }
    assert!(
        export_ref(&w.alice, &w.app, &small).await.is_ok(),
        "the owner"
    );
    assert_eq!(calls_run(&w.c, &w.app).await, before, "no app code ran");

    let log = w.alice.apps().bytes_egress_log(&w.app).await.unwrap().rows;
    let by = format!("export:account:{}", w.bob_id);
    let whole = log.iter().find(|r| r.by == by && r.ref_count == 4).unwrap();
    assert_eq!(
        whole.refs[0], manifest.state.sha256,
        "a whole export names its state first"
    );
    let sent: u64 = manifest.state.size + held.iter().map(|(_, b)| b.len() as u64).sum::<u64>();
    assert_eq!(whole.bytes, sent);
    let one = log
        .iter()
        .filter(|r| r.by == by && r.ref_count == 1)
        .count();
    assert_eq!(one, held.len(), "one row per ref export: {log:?}");
}

/// Only the owner and members get bytes: a non-member, a caller with no account, a key scoped to
/// methods and a removed member are refused on both routes, also on a node behind the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_members_export_and_a_removed_one_is_refused() {
    let mut w = open(true).await;
    let file = w.file.clone();
    let dir = tempfile::tempdir().unwrap();
    let refused = |who: &str, e: calimero_client::Error, want: u16| {
        assert_eq!(refusal(&e).0, want, "{who}: {e}");
    };
    for carol in &w.carol {
        let e = carol.export_app(&w.app, dir.path()).await.unwrap_err();
        refused("a non-member", e, 404);
        let e = export_ref(carol, &w.app, &file).await.unwrap_err();
        refused("a non-member ref", e, 404);
    }
    let nobody = w.c.client(0);
    let e = nobody.export_app(&w.app, dir.path()).await.unwrap_err();
    refused("no account", e, 401);
    let e = export_ref(&nobody, &w.app, &file).await.unwrap_err();
    refused("no account ref", e, 401);

    let (_id, key) = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "apps": [w.app], "methods": ["putFile"] })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(|k| (k.key_id, k.key))
        .unwrap();
    let agent = w.c.client(0);
    agent.use_api_key(&key).await;
    let e = agent.export_app(&w.app, dir.path()).await.unwrap_err();
    refused("a method-scoped key", e, 403);
    let e = export_ref(&agent, &w.app, &file).await.unwrap_err();
    refused("a method-scoped key ref", e, 403);

    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no byte written"
    );
    assert!(w.bob.export_app(&w.app, dir.path()).await.is_ok());
    let fresh = tempfile::tempdir().unwrap();
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let e = w.bob.export_app(&w.app, fresh.path()).await.unwrap_err();
    refused("a removed member", e, 404);
    let e = export_ref(&w.bob, &w.app, &file).await.unwrap_err();
    refused("a removed member ref", e, 404);
    assert_eq!(
        std::fs::read_dir(fresh.path()).unwrap().count(),
        0,
        "no byte written"
    );
}

/// A member removed through the leader gets nothing from a node whose organization state has not
/// applied the removal: `503`, on both routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_member_gets_nothing_from_a_node_behind_the_removal() {
    let mut w = open(false).await;
    let behind = (0..3)
        .find(|i| {
            let n = &w.c.nodes[*i].as_ref().unwrap().node;
            !n.system.status().is_leader && !n.leads_org(&w.org)
        })
        .unwrap();
    let (dave, mut dave_pk) = signed_up(&w.c, behind, "dave").await;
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
    let _ok = dave.orgs().invite_redeem(&token).await.unwrap();
    let _s = dave.sign_in(&mut dave_pk).await;
    let dave_id = s(&dave.auth().me().await.map(wire).unwrap()["accountId"]);
    let dir = tempfile::tempdir().unwrap();
    dave.export_app(&w.app, dir.path()).await.unwrap();

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let data = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&data, tenant);
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &dave_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let whole = dave.export_app(&w.app, dir.path()).await;
    let one = export_ref(&dave, &w.app, &w.file).await;
    calimero_log::testing::release_apply(&data, tenant);
    for (what, got) in [("whole", whole.map(|_| ())), ("ref", one.map(|_| ()))] {
        let e = got.expect_err(what);
        assert_eq!(refusal(&e).0, 503, "{what}: {e}");
    }
}

/// A ref the app does not hold, a malformed one and a ref only another app holds are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_ref_the_app_does_not_hold_is_refused() {
    let w = open(true).await;
    let other = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "files-two", "org": w.org, "package": crate::bytes_egress::PACKAGE,
            "version": "1.0.0", "grants": [{ "kind": "anyone" }]
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let theirs = put(&w.alice, &other, 70_000, 3).await;
    for (what, id, want) in [
        ("unknown", "ab".repeat(32), 404),
        ("another app's", theirs, 404),
        ("malformed", "not-a-ref".to_owned(), 400),
    ] {
        let e = export_ref(&w.bob, &w.app, &id).await.unwrap_err();
        assert_eq!(refusal(&e).0, want, "{what}: {e}");
    }
    assert!(
        export_ref(&w.bob, &w.app, &w.file).await.is_ok(),
        "the switch is off"
    );
}

/// A second whole export of an app is refused while one is under way, and allowed once it ends.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_second_whole_export_of_the_same_app_is_refused() {
    let w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 5).await;
    let _ = big;
    let path = format!("apps/{}/export", w.app);
    let first = w
        .bob
        .transport()
        .send(Request::new(Method::POST, path))
        .await
        .unwrap();
    assert_eq!(first.status().as_u16(), 200);
    let dir = tempfile::tempdir().unwrap();
    let e = w.bob.export_app(&w.app, dir.path()).await.unwrap_err();
    assert_eq!(refusal(&e), (503, "BUSY".to_owned()), "{e}");
    drop(first);
    let mut done = false;
    for _ in 0..100 {
        if w.bob.export_app(&w.app, dir.path()).await.is_ok() {
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(done, "the app is exported again once the first ended");
}

/// A segment missing on the serving node is fetched from a peer; one no replica holds ends the
/// export cut short, so no manifest is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_missing_segment_is_fetched_and_an_unfetchable_one_fails_the_export() {
    let w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 7).await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = w.bob.export_app(&w.app, dir.path()).await.unwrap();
    let segment = manifest.refs.iter().find(|r| r.id == big).unwrap().segments[1].clone();
    let node = w.c.nodes[1].as_ref().unwrap().node.clone();
    node.engine.delete_segment(&segment).unwrap();
    assert!(export_ref(&w.bob, &w.app, &big).await.unwrap() == stream(BIG_LEN, 7));

    for i in 0..3 {
        w.c.nodes[i]
            .as_ref()
            .unwrap()
            .node
            .engine
            .delete_segment(&segment)
            .unwrap();
    }
    let again = tempfile::tempdir().unwrap();
    assert!(w.bob.export_app(&w.app, again.path()).await.is_err());
    assert!(!again.path().join(calimero_client::MANIFEST_FILE).exists());
    assert!(export_ref(&w.bob, &w.app, &big).await.is_err());
}
