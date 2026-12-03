//! Whole-app export and per-ref export ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)):
//! the owner and the organization's members take an app's state and files out whatever the app's
//! code does and whatever the egress switch says.
//!
//! Builds the files fixture `apps/fixture-files` from this checkout.

#![allow(clippy::disallowed_methods)]

use calimero_client::visitor::Visitor;
use calimero_client::{Client, Passkey, Request};
use calimero_identity::testing::SoftAuthenticator;
use reqwest::Method;
use serde_json::json;

use crate::bytes_egress::{
    file_bytes, hold_mirrors, join, on_own_page, open, open_with, s, set, set_role, PACKAGE,
    SHORT_READ_WAIT,
};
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

/// The whole-app export of `app` into `dir` by `client`, with `pk` answering the step-up.
#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn export_whole(
    client: &Client,
    app: &str,
    dir: &std::path::Path,
    pk: Option<&mut SoftAuthenticator>,
) -> Result<calimero_sealed::file::ExportManifest, calimero_client::Error> {
    client
        .export_app(app, dir, pk.map(|p| p as &mut dyn Passkey))
        .await
}

/// The `confirm` of `pk` over the step-up `client` is asked for the whole export at `path`.
async fn step_up(client: &Client, pk: &mut SoftAuthenticator, path: &str) -> serde_json::Value {
    step_up_for(client, pk, path, json!({})).await
}

/// The `confirm` of `pk` over the step-up `client` is asked for the POST of `body` to `path`.
async fn step_up_for(
    client: &Client,
    pk: &mut SoftAuthenticator,
    path: &str,
    body: serde_json::Value,
) -> serde_json::Value {
    let asked = client
        .transport()
        .send(Request::new(Method::POST, path.to_owned()).json(body))
        .await
        .unwrap();
    assert_eq!(asked.status().as_u16(), 412);
    let body: serde_json::Value = asked.json().await.unwrap();
    let details = &body["details"];
    let challenge = calimero_identity::from_b64url(details["challenge"].as_str().unwrap()).unwrap();
    json!({ "challengeId": details["challengeId"], "assertion": pk.assert(&challenge) })
}

/// Starts the whole export at `path` as `client` with a step-up and leaves the stream unread.
async fn hold_whole(client: &Client, pk: &mut SoftAuthenticator, path: &str) -> reqwest::Response {
    let confirm = step_up(client, pk, path).await;
    let req = Request::new(Method::POST, path.to_owned()).json(json!({ "confirm": confirm }));
    let held = client.transport().send(req).await.unwrap();
    assert_eq!(held.status().as_u16(), 200);
    held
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

/// The owner takes the whole app out and a member one ref at a time, with no egress declaration
/// and the switch off: the files equal what was stored and no app code runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_owner_exports_the_whole_app_and_a_member_one_ref_without_running_app_code() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 7).await;
    let small = put(&w.alice, &w.app, 70_000, 9).await;
    let held = [
        (w.file.clone(), file_bytes()),
        (big.clone(), stream(BIG_LEN, 7)),
        (small.clone(), stream(70_000, 9)),
    ];
    let before = calls_run(&w.c, &w.app).await;

    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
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
}

/// The whole app leaves only with its owner or an organization admin who answers a passkey
/// step-up bound to this export: without it, or with one already spent, nothing is sent.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_owner_and_an_admin_export_the_whole_app_with_a_fresh_passkey_step_up() {
    let mut w = open(false).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;

    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .expect("the owner with a step-up");
    let dir = tempfile::tempdir().unwrap();
    export_whole(&dave, &w.app, dir.path(), Some(&mut dave_pk))
        .await
        .expect("an admin with a step-up");

    let none = tempfile::tempdir().unwrap();
    let e = export_whole(&w.alice, &w.app, none.path(), None)
        .await
        .unwrap_err();
    assert_eq!(
        refusal(&e),
        (412, "CONFIRM_REQUIRED".to_owned()),
        "the owner without a step-up"
    );

    let path = format!("apps/{}/export", w.app);
    let confirm = step_up(&w.alice, &mut w.alice_pk, &path).await;
    let send = |confirm: serde_json::Value| {
        let req = Request::new(Method::POST, path.clone()).json(json!({ "confirm": confirm }));
        w.alice.transport().send(req)
    };
    let first = send(confirm.clone()).await.unwrap();
    assert_eq!(first.status().as_u16(), 200, "the signed challenge, once");
    drop(first);
    let replay = send(confirm).await.unwrap();
    assert!(
        replay.status().is_client_error(),
        "a spent step-up is refused: {}",
        replay.status()
    );
}

/// Everyone else is refused the whole export as the egress log refuses them (no account `401`, a
/// non-member or a member as that route answers), and any API key `403` whatever its scope: not a
/// byte is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_the_owner_or_an_admin_exports_the_whole_app() {
    let mut w = open(false).await;
    let dir = tempfile::tempdir().unwrap();
    let mut keys = Vec::new();
    for (who, body) in [
        (
            "an all-scope key that may confirm",
            json!({ "label": "all", "allowConfirm": true }),
        ),
        (
            "a files-only key",
            json!({ "apps": [w.app], "methods": ["__blob"] }),
        ),
        (
            "a read-only key",
            json!({ "apps": [w.app], "methods": ["__blob"], "readOnly": true }),
        ),
    ] {
        let made = w
            .alice
            .auth()
            .apikey_create(typed(body), Some(&mut w.alice_pk))
            .await
            .unwrap();
        let agent = w.c.client(0);
        agent.use_api_key(&made.key).await;
        keys.push((who, agent));
    }
    for (who, agent) in &keys {
        let e = export_whole(agent, &w.app, dir.path(), Some(&mut w.alice_pk))
            .await
            .unwrap_err();
        assert_eq!(refusal(&e).0, 403, "{who}: {e}");
    }
    for (who, client, pk) in [
        ("a plain member", &w.bob, None),
        ("a non-member", &w.carol[0], Some(&mut w.carol_pk)),
    ] {
        let want = refusal(&client.apps().bytes_egress_log(&w.app).await.unwrap_err()).0;
        let e = export_whole(client, &w.app, dir.path(), pk)
            .await
            .unwrap_err();
        assert_eq!(refusal(&e).0, want, "{who} as the egress log answers: {e}");
        assert!(matches!(want, 403 | 404), "{who}: {want}");
    }
    let nobody = w.c.client(0);
    let e = export_whole(&nobody, &w.app, dir.path(), None)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e).0, 401, "no account: {e}");
    assert_eq!(
        std::fs::read_dir(dir.path()).unwrap().count(),
        0,
        "no byte written"
    );
}

/// Only members get bytes, per ref: a non-member, a caller with no account, a key scoped to
/// methods without `__blob` and a removed member are refused, also on a node behind the removal.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn only_members_export_a_ref_and_a_removed_one_is_refused() {
    let mut w = open(true).await;
    let file = w.file.clone();
    let refused = |who: &str, e: calimero_client::Error, want: u16| {
        assert_eq!(refusal(&e).0, want, "{who}: {e}");
    };
    for carol in &w.carol {
        let e = export_ref(carol, &w.app, &file).await.unwrap_err();
        refused("a non-member ref", e, 404);
    }
    let nobody = w.c.client(0);
    let e = export_ref(&nobody, &w.app, &file).await.unwrap_err();
    refused("no account ref", e, 401);

    let made = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "apps": [w.app], "methods": ["putFile"] })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let agent = w.c.client(0);
    agent.use_api_key(&made.key).await;
    let e = export_ref(&agent, &w.app, &file).await.unwrap_err();
    refused("a method-scoped key ref", e, 403);

    let files = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "apps": [w.app], "methods": ["__blob"] })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let keyed = w.c.client(0);
    keyed.use_api_key(&files.key).await;
    assert_eq!(
        export_ref(&keyed, &w.app, &file).await.unwrap(),
        file_bytes(),
        "a files-only key exports a file as it may on every files route"
    );

    assert!(export_ref(&w.bob, &w.app, &file).await.is_ok());
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    let e = export_ref(&w.bob, &w.app, &file).await.unwrap_err();
    refused("a removed member ref", e, 404);
}

/// An admin removed through the leader gets nothing from a node whose organization state has not
/// applied the removal: `503`, on both routes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_removed_admin_gets_nothing_from_a_node_behind_the_removal() {
    let mut w = open_with(false, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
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
    let dir = tempfile::tempdir().unwrap();
    export_whole(&dave, &w.app, dir.path(), Some(&mut dave_pk))
        .await
        .unwrap();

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
    let fresh = tempfile::tempdir().unwrap();
    let whole = export_whole(&dave, &w.app, fresh.path(), Some(&mut dave_pk)).await;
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
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 5).await;
    let _ = big;
    let path = format!("apps/{}/export", w.app);
    let first = hold_whole(&w.alice, &mut w.alice_pk, &path).await;
    let dir = tempfile::tempdir().unwrap();
    let e = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap_err();
    assert_eq!(refusal(&e), (503, "BUSY".to_owned()), "{e}");
    drop(first);
    let mut done = false;
    for _ in 0..100 {
        let fresh = tempfile::tempdir().unwrap();
        if export_whole(&w.alice, &w.app, fresh.path(), Some(&mut w.alice_pk))
            .await
            .is_ok()
        {
            done = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(done, "the app is exported again once the first ended");
}

/// A segment missing on the serving node is fetched from a peer; a file no replica holds is
/// listed as `missing` and left out, every other file still exports and verifies, and the export
/// says it is not complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_missing_segment_is_fetched_and_an_unfetchable_file_is_listed_as_missing() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 7).await;
    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert!(
        manifest.complete && manifest.missing.is_empty(),
        "{manifest:?}"
    );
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
    let cut = export_whole(&w.alice, &w.app, again.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert_eq!(cut.missing, std::slice::from_ref(&big));
    assert!(!cut.complete);
    assert!(cut.refs.iter().all(|r| r.id != big), "{cut:?}");
    assert!(
        cut.refs.iter().any(|r| r.id == w.file),
        "the other files export"
    );
    assert!(!again
        .path()
        .join(calimero_client::REFS_DIR)
        .join(&big)
        .exists());
    assert!(again.path().join(calimero_client::MANIFEST_FILE).exists());
    assert!(export_ref(&w.bob, &w.app, &big).await.is_err());
}

/// A plain blob has its record in the state and its bytes nowhere in the export: the manifest
/// names it and says the export is not complete.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_plain_blob_is_named_in_the_manifest_and_the_export_is_not_complete() {
    let mut w = open(false).await;
    let blob = s(&w
        .alice
        .apps()
        .blob_upload(&w.app, b"plain bytes".to_vec(), None)
        .await
        .map(wire)
        .unwrap()["id"]);
    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert_eq!(manifest.plain_blobs, [blob], "{manifest:?}");
    assert!(!manifest.complete);
    assert!(manifest.missing.is_empty());
}

/// An export goes only into an empty directory, so a stale `manifest.json` never vouches for a
/// cut export; a cut export leaves no manifest.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_empty_directory_is_refused_and_a_cut_export_leaves_no_manifest() {
    let mut w = open(false).await;
    let stale = tempfile::tempdir().unwrap();
    let old = stale.path().join(calimero_client::MANIFEST_FILE);
    std::fs::write(&old, b"stale").unwrap();
    let e = export_whole(&w.alice, &w.app, stale.path(), Some(&mut w.alice_pk))
        .await
        .unwrap_err();
    let calimero_client::Error::Transport(report) = &e else {
        panic!("{e:?}")
    };
    assert!(
        report
            .downcast_ref::<calimero_client::DirNotEmpty>()
            .is_some(),
        "{e}"
    );
    assert_eq!(
        std::fs::read(&old).unwrap(),
        b"stale",
        "nothing was written"
    );

    for config in &w.c.configs {
        calimero_node::testing::view_stream_limits(
            &config.data_dir,
            std::time::Duration::from_secs(30),
            std::time::Duration::from_millis(1),
        );
    }
    put(&w.alice, &w.app, BIG_LEN, 5).await;
    let cut = tempfile::tempdir().unwrap();
    let got = export_whole(&w.alice, &w.app, cut.path(), Some(&mut w.alice_pk)).await;
    assert!(got.is_err(), "the stream was cut");
    assert!(!cut.path().join(calimero_client::MANIFEST_FILE).exists());
}

/// Plaintext export segments a crash left under the data directory are gone once the node starts.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn leftover_export_segments_are_removed_when_the_node_starts() {
    let mut w = open(false).await;
    let left = w.c.configs[0]
        .data_dir
        .join("exports")
        .join("export-crashed");
    std::fs::create_dir_all(&left).unwrap();
    std::fs::write(left.join("ab"), b"plaintext state").unwrap();
    w.c.restart(0, |_| {}).await;
    assert!(!left.exists(), "the leftover is gone");
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
/// The export log of an app: `{ rows, totals }`, as its owner or an admin reads it.
async fn export_log(
    client: &Client,
    app: &str,
) -> Result<serde_json::Value, calimero_client::Error> {
    let req = Request::new(Method::GET, format!("apps/{app}/export/log"));
    client.transport().json(req).await
}

/// Exports are logged in their own log, with who, whole or which ref, and bytes; the egress log
/// and its totals keep only the streams to non-members; only the owner and admins read it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn exports_have_their_own_log_and_the_egress_log_keeps_only_non_members() {
    let mut w = open(true).await;
    crate::bytes_egress::set(&mut w, true).await;
    assert_eq!(
        crate::bytes_egress::stream(&w, &w.carol[0]).await.unwrap(),
        file_bytes(),
        "a non-member streams while egress is on"
    );
    let dir = tempfile::tempdir().unwrap();
    let manifest = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    for _ in 0..3 {
        export_ref(&w.bob, &w.app, &w.file).await.unwrap();
    }

    let egress = w.alice.apps().bytes_egress_log(&w.app).await.unwrap();
    assert_eq!(
        egress.rows.len(),
        1,
        "only the non-member's stream: {egress:?}"
    );
    assert_eq!(egress.totals.rows, 1);
    assert_eq!(egress.totals.bytes, file_bytes().len() as u64);

    let alice_id = s(&w.alice.auth().me().await.map(wire).unwrap()["accountId"]);
    let log = export_log(&w.alice, &w.app).await.unwrap();
    let rows = log["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 4, "{log}");
    let whole = &rows[0];
    assert_eq!(whole["by"], format!("account:{alice_id}"));
    assert_eq!(whole["refCount"], 1 + manifest.refs.len() as u64);
    assert_eq!(whole["refs"][0], manifest.state.sha256);
    let sent = manifest.state.size + manifest.refs.iter().map(|r| r.size).sum::<u64>();
    assert_eq!(whole["bytes"], sent);
    for row in &rows[1..] {
        assert_eq!(row["by"], format!("account:{}", w.bob_id));
        assert_eq!(
            (row["refCount"].as_u64(), row["bytes"].as_u64()),
            (Some(1), Some(file_bytes().len() as u64))
        );
        assert_eq!(row["refs"][0], w.file);
    }
    assert_eq!(log["totals"]["rows"], 4);
    assert_eq!(log["totals"]["bytes"], sent + 3 * file_bytes().len() as u64);

    let e = export_log(&w.bob, &w.app).await.unwrap_err();
    assert!(matches!(refusal(&e).0, 403 | 404), "a member: {e}");
    let e = export_log(&w.carol[0], &w.app).await.unwrap_err();
    assert!(matches!(refusal(&e).0, 403 | 404), "a non-member: {e}");
    let e = export_log(&w.c.client(0), &w.app).await.unwrap_err();
    assert_eq!(refusal(&e).0, 401, "no account: {e}");
}

/// A busy node or an account at its share of streams answers before an export spends the
/// account's budget or writes a log row: refused ones leave both as they were.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_stream_slot_spends_no_budget_and_writes_no_row() {
    let w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 3).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let mut held = Vec::new();
    for _ in 0..4 {
        let resp = w
            .bob
            .transport()
            .send(Request::new(Method::POST, path.clone()))
            .await
            .unwrap();
        assert_eq!(resp.status().as_u16(), 200);
        held.push(resp);
    }
    for n in 0..40 {
        let e = export_ref(&w.bob, &w.app, &big).await.unwrap_err();
        assert_eq!(
            refusal(&e),
            (429, "RATE_LIMITED".to_owned()),
            "attempt {n}: {e}"
        );
    }
    let rows = |log: serde_json::Value| log["rows"].as_array().unwrap().len();
    assert_eq!(
        rows(export_log(&w.alice, &w.app).await.unwrap()),
        4,
        "only the four that started"
    );
    drop(held);
    let mut ok = false;
    for _ in 0..100 {
        if export_ref(&w.bob, &w.app, &w.file).await.is_ok() {
            ok = true;
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    assert!(
        ok,
        "the budget the refused attempts did not spend is still there"
    );
}

/// The rows of the app's export log.
async fn export_rows(client: &Client, app: &str) -> usize {
    let log = export_log(client, app).await.unwrap();
    log["rows"].as_array().unwrap().len()
}

/// A whole export is asked for by a caller no key or session of which may export: refused, and
/// the export log is as it was.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_method_scoped_key_and_a_visitor_are_refused_the_whole_export() {
    let mut w = open(false).await;
    let made = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "apps": [w.app], "methods": ["putBody"] })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let key = w.c.client(0);
    key.use_api_key(&made.key).await;
    let link = w
        .alice
        .apps()
        .public_link_create(&w.app, None, None, None, Some(&mut w.alice_pk))
        .await
        .map(wire)
        .unwrap();
    let visitor = w.c.client(0);
    visitor
        .use_visitor(Visitor::new(&s(&link["token"]), [3; 32]))
        .await;
    let dir = tempfile::tempdir().unwrap();
    for (who, client) in [("a method-scoped key", &key), ("a visitor", &visitor)] {
        let e = export_whole(client, &w.app, dir.path(), Some(&mut w.alice_pk))
            .await
            .unwrap_err();
        assert!(matches!(refusal(&e).0, 401 | 403), "{who}: {e}");
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert_eq!(export_rows(&w.alice, &w.app).await, 0, "no row written");
}

/// A passkey signature is bound to its action: one made for another app's whole export, or for
/// the same app's egress switch, opens nothing here; no row is written.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_step_up_signed_for_another_app_or_the_egress_switch_opens_no_whole_export() {
    let mut w = open(true).await;
    let other = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "files-too", "org": w.org, "package": PACKAGE, "version": "1.0.0",
            "grants": [{ "kind": "anyone" }]
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let theirs = step_up(&w.alice, &mut w.alice_pk, &format!("apps/{other}/export")).await;
    let switch = step_up_for(
        &w.alice,
        &mut w.alice_pk,
        &format!("apps/{}/egress/bytes", w.app),
        json!({ "on": true }),
    )
    .await;
    let path = format!("apps/{}/export", w.app);
    for (what, confirm) in [
        ("another app's export", theirs),
        ("the egress switch", switch),
    ] {
        let req = Request::new(Method::POST, path.clone()).json(json!({ "confirm": confirm }));
        let resp = w.alice.transport().send(req).await.unwrap();
        assert!(resp.status().is_client_error(), "{what}: {}", resp.status());
    }
    assert_eq!(export_rows(&w.alice, &w.app).await, 0, "no row written");
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .expect("its own step-up still opens it");
}

/// Refused by access, or busy: a whole export writes no row and spends none of the account's
/// 30 a minute, which the per-ref export shares.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_export_refused_by_access_or_busy_spends_no_budget_and_writes_no_row() {
    let mut w = open(false).await;
    let made = w
        .alice
        .auth()
        .apikey_create(
            typed(json!({ "label": "all", "allowConfirm": true })),
            Some(&mut w.alice_pk),
        )
        .await
        .unwrap();
    let key = w.c.client(0);
    key.use_api_key(&made.key).await;
    let dir = tempfile::tempdir().unwrap();
    for n in 0..35 {
        let e = export_whole(&key, &w.app, dir.path(), None)
            .await
            .unwrap_err();
        assert_eq!(refusal(&e).0, 403, "key attempt {n}: {e}");
        let e = export_whole(&w.bob, &w.app, dir.path(), None)
            .await
            .unwrap_err();
        assert!(
            matches!(refusal(&e).0, 403 | 404),
            "member attempt {n}: {e}"
        );
    }
    assert_eq!(export_rows(&w.alice, &w.app).await, 0, "no row written");
    export_ref(&w.alice, &w.app, &w.file).await.unwrap();
    export_ref(&w.bob, &w.app, &w.file).await.unwrap();

    put(&w.alice, &w.app, BIG_LEN, 5).await;
    let path = format!("apps/{}/export", w.app);
    let first = hold_whole(&w.alice, &mut w.alice_pk, &path).await;
    for n in 0..35 {
        let e = export_whole(&w.alice, &w.app, dir.path(), None)
            .await
            .unwrap_err();
        assert_eq!(refusal(&e), (503, "BUSY".to_owned()), "attempt {n}: {e}");
    }
    assert_eq!(
        export_rows(&w.alice, &w.app).await,
        3,
        "two refs and the first whole export"
    );
    drop(first);
    export_ref(&w.alice, &w.app, &w.file)
        .await
        .expect("the budget the busy attempts did not spend is still there");
}

/// A replica too slow to answer cannot hold a whole export: files not confirmed within the
/// probe deadline are listed as missing, the export still completes, and the app can be
/// exported again at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_slow_replica_cannot_hold_a_whole_export_past_the_probe_deadline() {
    let mut w = open(false).await;
    let small = put(&w.alice, &w.app, 70_000, 9).await;
    let dir = tempfile::tempdir().unwrap();
    let whole = export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let segment = whole.refs.iter().find(|r| r.id == small).unwrap().segments[0].clone();
    w.c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .engine
        .delete_segment(&segment)
        .unwrap();
    for i in 1..3 {
        let url = &w.c.nodes[i].as_ref().unwrap().node.config.public_url;
        calimero_node::testing::slow_segment_reads(url, std::time::Duration::from_secs(4));
    }
    calimero_node::testing::export_probe_deadline(
        &w.c.configs[0].data_dir,
        std::time::Duration::from_millis(300),
    );
    for round in 0..2 {
        let started = std::time::Instant::now();
        let fresh = tempfile::tempdir().unwrap();
        let cut = export_whole(&w.alice, &w.app, fresh.path(), Some(&mut w.alice_pk))
            .await
            .unwrap_or_else(|e| panic!("round {round}: {e}"));
        assert!(
            started.elapsed() < std::time::Duration::from_secs(4),
            "round {round}"
        );
        assert_eq!(cut.missing, std::slice::from_ref(&small), "round {round}");
        assert!(!cut.complete);
        assert!(
            cut.refs.iter().any(|r| r.id == w.file),
            "the other files export: {cut:?}"
        );
    }
}

/// A member removed while a ref streams is cut off: the stream ends with an error and the file
/// does not arrive whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_removed_during_an_export_is_cut_off() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 11).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let resp = w
        .bob
        .transport()
        .send(Request::new(Method::POST, path))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut chunks = futures_util::StreamExt::boxed(resp.bytes_stream());
    let first = futures_util::StreamExt::next(&mut chunks)
        .await
        .unwrap()
        .unwrap();
    assert!(!first.is_empty());
    let _gone = w
        .alice
        .orgs()
        .remove_member(&w.org, &w.bob_id, Some(&mut w.alice_pk))
        .await
        .unwrap();
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let mut cut = false;
    while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
        if chunk.is_err() {
            cut = true;
            break;
        }
    }
    assert!(cut, "the stream ended with an error after the removal");
}

/// A demotion counts for exports before root's mirror has it: a ref is refused, and one
/// already streaming is cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_demoted_to_guest_exports_nothing_before_roots_mirror_has_it() {
    let mut w = open(false).await;
    let big = put(&w.alice, &w.app, BIG_LEN, 13).await;
    let path = format!("apps/{}/export/{big}", w.app);
    let resp = w
        .bob
        .transport()
        .send(Request::new(Method::POST, path))
        .await
        .unwrap();
    assert_eq!(resp.status().as_u16(), 200);
    let mut chunks = futures_util::StreamExt::boxed(resp.bytes_stream());
    let _first = futures_util::StreamExt::next(&mut chunks).await.unwrap();

    let bob_id = w.bob_id.clone();
    hold_mirrors(&w.c, true);
    set_role(&w.alice, &mut w.alice_pk, &w.org, &bob_id, "guest").await;
    let e = export_ref(&w.bob, &w.app, &w.file).await.unwrap_err();
    assert_eq!(refusal(&e).0, 404, "{e}");
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    let mut cut = false;
    while let Some(chunk) = futures_util::StreamExt::next(&mut chunks).await {
        if chunk.is_err() {
            cut = true;
            break;
        }
    }
    hold_mirrors(&w.c, false);
    assert!(cut, "the export under way was cut");
}

/// A session on the app's own page takes no file out, whoever signed in and whatever the switch
/// says, and the whole app neither: the release's code runs there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_session_on_the_apps_own_page_exports_nothing() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(&w.alice, &mut w.alice_pk, &w.org, "admin", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    assert_eq!(
        export_ref(&dave, &w.app, &w.file).await.unwrap(),
        file_bytes(),
        "from the console"
    );
    let page = on_own_page(&w.c, 0, &dave_pk).await;
    for on in [false, true] {
        set(&mut w, on).await;
        let e = export_ref(&page, &w.app, &w.file).await.unwrap_err();
        assert_eq!(refusal(&e).0, 404, "switch {on}: {e}");
    }
    let dir = tempfile::tempdir().unwrap();
    let e = export_whole(&page, &w.app, dir.path(), None)
        .await
        .unwrap_err();
    assert_eq!(refusal(&e).0, 403, "the whole app: {e}");
    assert_eq!(export_rows(&w.alice, &w.app).await, 1, "the console's one");
}

/// A whole export of more files than a row names logs the first ones and counts them all.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_whole_export_of_many_files_names_the_first_and_counts_them_all() {
    let mut w = open(false).await;
    for seed in 0..20 {
        put(&w.alice, &w.app, 100, seed).await;
    }
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let log = export_log(&w.alice, &w.app).await.unwrap();
    let row = &log["rows"][0];
    assert_eq!(row["refs"].as_array().unwrap().len(), 16, "{row}");
    assert_eq!(
        row["refCount"], 22,
        "the state, the world's file and 20: {row}"
    );
}

/// Slow readers of view streams, on this app and another, fill the node's shared slots; the
/// organization still takes its data out, each account held to its own share of exports.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn full_stream_slots_do_not_keep_an_export_waiting() {
    let mut w = open(false).await;
    let other = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "other", "org": w.org, "package": PACKAGE, "version": "1.0.0"
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let idle = s(&w
        .alice
        .apps()
        .create(typed(json!({
            "name": "idle", "org": w.org, "package": PACKAGE, "version": "1.0.0"
        })))
        .await
        .map(wire)
        .unwrap()["appId"]);
    let untouched = put(&w.alice, &idle, 100, 23).await;
    let mut members = Vec::new();
    for name in ["dave", "erin", "frank", "gina"] {
        let (client, mut pk) = signed_up(&w.c, 0, name).await;
        join(&w.alice, &mut w.alice_pk, &w.org, "member", &client).await;
        let _s = client.sign_in(&mut pk).await;
        members.push(client);
    }
    let here = put(&w.alice, &w.app, BIG_LEN, 17).await;
    let there = put(&w.alice, &other, BIG_LEN, 19).await;
    let view = |app: &str, file: &str| {
        Request::new(Method::POST, format!("apps/{app}/views"))
            .json(json!({ "method": "streamParts", "args": { "parts": [{ "id": file }] } }))
    };
    let mut held = Vec::new();
    for (client, app, file) in [
        (&w.alice, &w.app, &here),
        (&members[0], &w.app, &here),
        (&members[1], &other, &there),
        (&members[2], &other, &there),
    ] {
        for _ in 0..4 {
            let resp = client.transport().send(view(app, file)).await.unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            held.push(resp);
        }
    }
    let gina = &members[3];
    let full = gina.transport().send(view(&other, &there)).await.unwrap();
    assert_ne!(full.status().as_u16(), 200, "views stay held to the shares");

    assert_eq!(
        export_ref(gina, &w.app, &w.file).await.unwrap(),
        file_bytes(),
        "one file"
    );
    assert!(
        export_ref(gina, &idle, &untouched).await.is_ok(),
        "an app with no stream, on a full node"
    );
    let dir = tempfile::tempdir().unwrap();
    export_whole(&w.alice, &w.app, dir.path(), Some(&mut w.alice_pk))
        .await
        .expect("the whole app");
}
