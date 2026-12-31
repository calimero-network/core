//! Updates that apply on their own: a green update of an app that sends no data out
//! applies after its hold under its organization's policy, with a restore point an owner
//! or admin may undo for a week. Time is moved with `shift_clock`, which advances every
//! node's app clock: every rule judges the logged times, so a hold or the undo window
//! passes at once.
//!
//! Builds the component fixture `apps/fixture-kv` from this checkout (see
//! `harness/cluster.rs`). Run one at a time (`--test-threads 1`): `fail_restore_points` is the
//! process's.

#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::Duration;

use calimero_client::types::{OrgRole, ViewsRequestConsistency};
use calimero_client::Request;
use calimero_identity::testing::SoftAuthenticator;
use calimero_log::testing::BuildPoint;
use calimero_node::types::RestorePointFile;
use reqwest::Method;
use serde_json::{json, Value};

#[path = "harness/cluster.rs"]
#[allow(
    dead_code,
    reason = "shared with tests/it/cluster.rs, which uses the parts this test does not"
)]
mod harness;

use harness::{home_org, kv_wasm, signed_up, typed, wire, Cluster};

const PACKAGE: &str = "com.test.auto";
const DAY: u64 = 24 * 3600;
/// How long the nodes of a test about large apps wait for a restore point somebody waits for.
const SHORT_WAIT: Duration = Duration::from_secs(1);
/// How far each cluster's app clocks run ahead, by cluster name.
static SHIFTS: Mutex<Option<HashMap<String, u64>>> = Mutex::new(None);

/// Puts every node of `c` `secs` ahead of the real clock (absolute, not cumulative), so
/// a hold or the undo window passes without waiting for it.
fn shift_clock(c: &Cluster, secs: u64) {
    let mut shifts = SHIFTS.lock().unwrap();
    let prev = shifts
        .get_or_insert_with(HashMap::new)
        .insert(c.name.clone(), secs)
        .unwrap_or(0);
    let ms = i64::try_from(secs).unwrap() * 1000 - i64::try_from(prev).unwrap() * 1000;
    for r in c.nodes.iter().flatten() {
        r.node.advance_clock(ms);
    }
}

/// A signed single-service `.mpk` of `PACKAGE` at `version`, declaring no destination.
fn release(version: &str, wasm: &[u8], key: &ed25519_dalek::SigningKey) -> Vec<u8> {
    release_of(PACKAGE, version, wasm, key, Value::Null)
}

/// [`release`] of `package`, its manifest's `uses` set to `uses` (JSON; `null` for none).
fn release_of(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    uses: Value,
) -> Vec<u8> {
    release_sending(package, version, wasm, key, uses, &[])
}

/// [`release_of`] declaring the `outbound` destinations it sends data to.
fn release_sending(
    package: &str,
    version: &str,
    wasm: &[u8],
    key: &ed25519_dalek::SigningKey,
    uses: Value,
    outbound: &[&str],
) -> Vec<u8> {
    let sha = |b: &[u8]| hex::encode(calimero_identity::sha256(b));
    let manifest = calimero_bundle::BundleManifest {
        version: "1.0".to_owned(),
        package: package.to_owned(),
        app_version: version.to_owned(),
        signer_id: Some(calimero_bundle::derive_signer_id_did_key(
            key.verifying_key().as_bytes(),
        )),
        min_runtime_version: "0.1.0".to_owned(),
        metadata: None,
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: Some(calimero_bundle::BundleArtifact {
            path: "app.wasm".to_owned(),
            hash: sha(wasm),
            size: wasm.len() as u64,
        }),
        abi: None,
        compute: None,
        links: None,
        frontend: None,
        frontend_aliases: Vec::new(),
        outbound: outbound.iter().map(|o| (*o).to_owned()).collect(),
        secrets: None,
        uses: serde_json::from_value(uses).unwrap(),
        upgrades: None,
        instance_org: None,
        guests: None,
        lineage: None,
        services: None,
        files: None,
        bytes: None,
        visitors: None,
        recipes: Vec::new(),
        signature: None,
    };
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm.to_vec()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// `wasm` with a custom section named `tag`: another module that runs the same.
fn variant(wasm: &[u8], tag: &str) -> Vec<u8> {
    let mut out = wasm.to_vec();
    out.push(0);
    out.push(u8::try_from(1 + tag.len()).unwrap());
    out.push(u8::try_from(tag.len()).unwrap());
    out.extend_from_slice(tag.as_bytes());
    out
}

/// `wasm` with its embedded ABI (`calimero:abi`) declaring state version `version`: a
/// release an update to which is red (`stateVersionChanged`) though it sends no data out.
fn state_version(wasm: &[u8], version: u64) -> Vec<u8> {
    let data = wasmparser::Parser::new(0)
        .parse_all(wasm)
        .find_map(|p| match p {
            Ok(wasmparser::Payload::CustomSection(s)) if s.name() == "calimero:abi" => {
                let at = usize::try_from(s.data_offset()).unwrap();
                Some(at..at + s.data().len())
            }
            _ => None,
        })
        .expect("the fixture embeds its ABI");
    let abi: Value = serde_json::from_slice(&wasm[data.clone()]).unwrap();
    let was = abi["state"]["version"].as_u64().expect("a state version");
    let (from, to) = (
        format!("\"version\":{was}"),
        format!("\"version\":{version}"),
    );
    assert_eq!(
        from.len(),
        to.len(),
        "a same-length edit keeps the section's size"
    );
    // The one occurrence whose change moves the state's version and nothing else.
    let section = &wasm[data.clone()];
    for at in (0..section.len()).filter(|i| section[*i..].starts_with(from.as_bytes())) {
        let mut edited = section.to_vec();
        edited[at..at + to.len()].copy_from_slice(to.as_bytes());
        let Ok(mut new) = serde_json::from_slice::<Value>(&edited) else {
            continue;
        };
        if new["state"]["version"] != json!(version) {
            continue;
        }
        new["state"]["version"] = json!(was);
        if new == abi {
            let mut out = wasm.to_vec();
            out[data].copy_from_slice(&edited);
            return out;
        }
    }
    panic!("no state version to change in the fixture's ABI");
}

/// `wasm` whose embedded ABI no longer lists method `from` and lists `to` (same length)
/// instead: to the node and the classifier, a release that removed `from`.
fn rename_method(wasm: &[u8], from: &str, to: &str) -> Vec<u8> {
    assert_eq!(
        from.len(),
        to.len(),
        "a same-length edit keeps the section's size"
    );
    let data = wasmparser::Parser::new(0)
        .parse_all(wasm)
        .find_map(|p| match p {
            Ok(wasmparser::Payload::CustomSection(s)) if s.name() == "calimero:abi" => {
                let at = usize::try_from(s.data_offset()).unwrap();
                Some(at..at + s.data().len())
            }
            _ => None,
        })
        .expect("the fixture embeds its ABI");
    let (from, to) = (format!("\"{from}\""), format!("\"{to}\""));
    let edited = String::from_utf8(wasm[data.clone()].to_vec())
        .unwrap()
        .replace(&from, &to);
    let abi: Value = serde_json::from_str(&edited).unwrap();
    assert!(
        abi["methods"].get(from.trim_matches('"')).is_none(),
        "{abi}"
    );
    assert!(abi["methods"].get(to.trim_matches('"')).is_some(), "{abi}");
    let mut out = wasm.to_vec();
    out[data].copy_from_slice(edited.as_bytes());
    out
}

#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its status"
)]
async fn get(c: &calimero_client::Client, path: &str) -> Result<Value, calimero_client::Error> {
    c.transport().json(Request::new(Method::GET, path)).await
}

/// `GET path` until `done` holds of the answer, for at most `secs`.
async fn get_until(
    c: &calimero_client::Client,
    path: &str,
    secs: u64,
    done: impl Fn(&Value) -> bool,
) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    loop {
        let last = get(c, path).await;
        if let Ok(v) = &last {
            if done(v) {
                return v.clone();
            }
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "{path} never got there; last answer {last:?}"
        );
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// The release `app` runs, as `GET /apps/{app}` answers it.
async fn running(c: &calimero_client::Client, app: &str) -> Value {
    get(c, &format!("apps/{app}")).await.unwrap()["release"]["version"].clone()
}

/// One of the system leader's passes, run now on the leader rather than waited for (one
/// comes every [`calimero_node::node::AUTO_UPDATE_EVERY`]): it is the same decision, so a
/// pass that applies nothing here is one the leader's own would. Answers how many applied.
async fn pass(c: &Cluster) -> usize {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(leader) = c
            .nodes
            .iter()
            .flatten()
            .find(|r| r.node.system.status().is_leader)
        {
            return leader.node.auto_update_once().await;
        }
        assert!(tokio::time::Instant::now() < deadline, "no system leader");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// At most this many passes for something the leader's passes should bring about.
const PASSES: usize = 20;

/// Run the leader's passes until `done` holds, at most [`PASSES`] of them.
async fn passes_until<F, Fut>(c: &Cluster, done: F, what: &str)
where
    F: Fn() -> Fut,
    Fut: std::future::Future<Output = bool>,
{
    for _ in 0..PASSES {
        if done().await {
            return;
        }
        let _ = pass(c).await;
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(done().await, "{what}");
}

async fn read(c: &calimero_client::Client, app: &str, key: &str) -> Value {
    c.apps()
        .view(
            app,
            "get",
            Some(json!({ "key": key })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result
}

/// Under an organization's `noDestinations` policy, a green update applies on its own
/// once its hold has passed since the release was installed, never before; its restore
/// point is the app's one undo: within a week an owner undoes it with their passkey, the
/// app goes back to the release and the state it had (what it wrote since is lost, and
/// the route said so first), and that release never applies on its own again. Past the
/// week an undo is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_green_update_applies_after_its_hold_and_is_undone_within_a_week() {
    let c = Cluster::start_with(3, |cfg| {
        calimero_node::testing::restore_resume_after(&cfg.data_dir, Duration::from_secs(1));
    })
    .await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    let _ = alice
        .packages()
        .upload(release("1.0.0", &kv_wasm(), &publisher), None)
        .await
        .unwrap();
    let org = home_org(&alice).await;
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "before" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy").as_str())
                .json(json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    assert_eq!(set["policy"]["autoApply"], "noDestinations", "{set}");
    let _ = alice
        .packages()
        .upload(
            release("1.1.0", &variant(&kv_wasm(), "v11"), &publisher),
            None,
        )
        .await
        .unwrap();
    let update = get_until(&alice, &format!("apps/{app}/update"), 15, |u| {
        u["available"]["version"] == "1.1.0"
    })
    .await;
    assert_eq!(update["available"]["class"], "green", "{update}");

    // Nothing applies before the hold: the leader's passes leave it where it is.
    shift_clock(&c, DAY - 600);
    assert_eq!(pass(&c).await, 0);
    assert_eq!(running(&alice, &app).await, "1.0.0");
    let nothing = get(&alice, &format!("apps/{app}/undo")).await.unwrap();
    assert_eq!(nothing["available"], false, "{nothing}");
    assert_eq!(nothing["reason"]["code"], "NO_RESTORE_POINT", "{nothing}");

    // Past it, it applies on its own, as the policy's, after a restore point.
    shift_clock(&c, DAY + 600);
    passes_until(
        &c,
        || async { running(&alice, &app).await == "1.1.0" },
        "it never applied",
    )
    .await;
    let moved = get_until(&alice, &format!("apps/{app}"), 15, |a| {
        a["release"]["version"] == "1.1.0"
    })
    .await;
    let last = &moved["lastUpgrade"];
    assert_eq!(last["auto"], true, "{moved}");
    assert_eq!(last["by"], "policy:auto-update", "{moved}");
    assert_eq!(last["class"], "green", "{moved}");
    assert_eq!(
        moved["restorePoint"]["fromRelease"]["version"], "1.0.0",
        "{moved}"
    );
    assert!(moved["restorePoint"]["file"]["node"].is_u64(), "{moved}");
    assert_eq!(read(&alice, &app, "k").await, json!("before"));

    // It writes on the new release; the undo says that write goes with it.
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "after" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let plan = get(&alice, &format!("apps/{app}/undo")).await.unwrap();
    assert_eq!(plan["available"], true, "{plan}");
    let part = &plan["apps"][0];
    assert_eq!(part["from"]["version"], "1.1.0", "{plan}");
    assert_eq!(part["to"]["version"], "1.0.0", "{plan}");
    assert_eq!(part["auto"], true, "{plan}");
    assert_eq!(part["lostWrites"]["any"], true, "{plan}");
    assert!(
        part["lostWrites"]["entriesSince"].as_u64().unwrap() >= 2,
        "{plan}"
    );

    // Undone with the owner's passkey: the release and the state from before.
    // Its seed waits while a move holds the app there, and restores it after.
    let holder = moved["restorePoint"]["file"]["node"].as_u64().unwrap();
    let seed = &c.nodes[usize::try_from(holder).unwrap() - 1]
        .as_ref()
        .unwrap()
        .node;
    let moving = seed.begin_move(&app).unwrap();
    let request = Request::new(Method::POST, format!("apps/{app}/undo").as_str()).json(json!({}));
    let (undone, ()) = tokio::join!(alice.transport().confirmed(request, &mut alice_pk), async {
        while seed.sys(|s| s.apps.records[&app].restore.is_none()) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
        let group = seed.sys(|s| s.apps.records[&app].group);
        let seeded = seed
            .hosted(&app)
            .is_some_and(|g| g.id() == group && g.read_local(|m, _| m.state.bundle.is_some()));
        assert!(!seeded, "the undo was seeded while a move held the app");
        drop(moving);
    });
    let undone = undone.unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    let back = get_until(&alice, &format!("apps/{app}"), 15, |a| {
        a["release"]["version"] == "1.0.0" && a["restore"].is_null()
    })
    .await;
    assert_eq!(back["lastUpgrade"]["undo"], true, "{back}");
    assert!(back["restorePoint"].is_null(), "spent: {back}");
    assert_eq!(read(&alice, &app, "k").await, json!("before"));
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "again" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // The release it undid never applies on its own again.
    assert_eq!(pass(&c).await, 0);
    assert_eq!(running(&alice, &app).await, "1.0.0");

    // A manual upgrade takes a restore point too; past a week it is no longer undone.
    let _up = alice
        .apps()
        .upgrade(
            &app,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap();
    let moved = get_until(&alice, &format!("apps/{app}"), 15, |a| {
        a["release"]["version"] == "1.1.0"
    })
    .await;
    assert!(moved["restorePoint"]["file"].is_object(), "{moved}");
    shift_clock(&c, DAY + 600 + 8 * DAY);
    let late = get(&alice, &format!("apps/{app}/undo")).await.unwrap();
    assert_eq!(late["available"], false, "{late}");
    assert_eq!(late["reason"]["code"], "UNDO_WINDOW_PASSED", "{late}");
    let e = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("apps/{app}/undo").as_str()).json(json!({})),
            &mut alice_pk,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("UNDO_WINDOW_PASSED"), "{e}");
    assert_eq!(read(&alice, &app, "k").await, json!("again"));
}

/// A developer who uninstalls a release it no longer offers takes it from the customer's
/// undo too, even where the release the app runs ships the same WASM and keeps the bundle:
/// the route says why before the passkey is asked for, and the app stays where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_is_refused_to_a_release_that_was_uninstalled() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[41; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    let same_wasm = variant(&kv_wasm(), "v11");
    for version in ["1.1.0", "1.1.1"] {
        let _ = alice
            .packages()
            .upload(release(version, &same_wasm, &publisher), None)
            .await
            .unwrap();
        let _up = alice
            .apps()
            .upgrade(
                &app,
                typed(json!({ "version": version })),
                Some(&mut alice_pk),
            )
            .await
            .unwrap();
        let _moved = get_until(&alice, &format!("apps/{app}"), 15, |a| {
            a["release"]["version"] == version
        })
        .await;
    }
    let plan = get(&alice, &format!("apps/{app}/undo")).await.unwrap();
    assert_eq!(plan["available"], true, "{plan}");
    let _gone = alice
        .packages()
        .version_uninstall(PACKAGE, "1.1.0")
        .await
        .unwrap();
    let plan = get(&alice, &format!("apps/{app}/undo")).await.unwrap();
    assert_eq!(plan["available"], false, "{plan}");
    assert_eq!(plan["reason"]["code"], "UNDO_RELEASE_GONE", "{plan}");
    let e = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("apps/{app}/undo").as_str()).json(json!({})),
            &mut alice_pk,
        )
        .await
        .unwrap_err();
    assert!(e.to_string().contains("UNDO_RELEASE_GONE"), "{e}");
    assert_eq!(running(&alice, &app).await, "1.1.1");
}

/// An app on a `noDestinations` policy (`holdHours` 24), at 1.0.0 with key `k` set, and
/// its organization: what the tests below start from.
async fn auto_app(
    alice: &calimero_client::Client,
    alice_pk: &mut calimero_identity::testing::SoftAuthenticator,
    publisher: &ed25519_dalek::SigningKey,
) -> String {
    let _ = alice
        .packages()
        .upload(
            release("1.0.0", &kv_wasm(), publisher),
            Some(&home_org(alice).await),
        )
        .await
        .unwrap();
    let org = home_org(alice).await;
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": PACKAGE, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "before" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy").as_str())
                .json(json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } })),
            alice_pk,
        )
        .await
        .unwrap();
    app
}

/// A failure before an automatic update runs anything (here its restore point, as when
/// the replica that would take it is briefly down) is not the release's fault: it leaves
/// no failed upgrade on the app, and once the problem is gone the same release applies
/// on its own after the leader's backoff, with nobody stepping in. The backoff holds the
/// retry for a while, so a lasting problem is not tried on every pass.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_passing_failure_before_an_automatic_update_is_retried_not_held_against_it() {
    calimero_node::testing::fail_restore_points(false);
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[43; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    let _ = alice
        .packages()
        .upload(
            release("1.1.0", &variant(&kv_wasm(), "v11"), &publisher),
            None,
        )
        .await
        .unwrap();
    let _ = get_until(&alice, &format!("apps/{app}/update"), 15, |u| {
        u["available"]["class"] == "green"
    })
    .await;

    // Past the hold, no node can take a restore point: nothing applies, nothing is held
    // against the release.
    calimero_node::testing::fail_restore_points(true);
    shift_clock(&c, DAY + 600);
    assert_eq!(pass(&c).await, 0);
    let after = get(&alice, &format!("apps/{app}")).await.unwrap();
    assert_eq!(after["release"]["version"], "1.0.0", "{after}");
    assert!(
        after["lastUpgrade"].is_null(),
        "a passing failure is no failed upgrade: {after}"
    );

    // The problem is gone; the leader waits out its backoff, then the update applies.
    calimero_node::testing::fail_restore_points(false);
    assert_eq!(pass(&c).await, 0, "retried before the backoff passed");
    assert_eq!(running(&alice, &app).await, "1.0.0");
    // Past the longest backoff, whatever the leader counted.
    shift_clock(
        &c,
        DAY + 600 + calimero_node::node::AUTO_UPDATE_RETRY_MAX_SECS,
    );
    passes_until(
        &c,
        || async { running(&alice, &app).await == "1.1.0" },
        "the update never applied once restore points could be taken again",
    )
    .await;
    let moved = get(&alice, &format!("apps/{app}")).await.unwrap();
    assert_eq!(moved["lastUpgrade"]["auto"], true, "{moved}");
    assert_eq!(moved["lastUpgrade"]["ok"], true, "{moved}");
}

/// An app of alice's whose `init` never applied, on a cluster of `n` nodes that all hold its
/// organization, with a release 1.1.0 whose `init` does not end either.
struct NeverStarted {
    c: Cluster,
    alice: calimero_client::Client,
    alice_pk: calimero_identity::testing::SoftAuthenticator,
    app: String,
}

impl NeverStarted {
    async fn on(n: u64) -> Self {
        calimero_node::testing::fail_restore_points(false);
        // Unlimited fuel: the spinning init ends at its wall clock, which is not logged as a failure.
        let c = Cluster::start_dense_with(n, |cfg| {
            cfg.budget = Some(calimero_app_host::Budget {
                fuel: u64::MAX,
                ..calimero_app_host::Budget::call()
            });
        })
        .await;
        for r in c.nodes.iter().flatten() {
            r.node.set_app_start_wait(Duration::from_millis(500));
        }
        let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
        let publisher = ed25519_dalek::SigningKey::from_bytes(&[53; 32]);
        let spin = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../app-engine-wasmtime/tests/guests/spin");
        let spin = calimero_app_build::build_in_repo_cache(&spin).unwrap();
        let spin = spin.app.component;
        let org = home_org(&alice).await;
        let first = release("1.0.0", &spin, &publisher);
        let _ = (alice.packages().upload(first, Some(&org)).await).unwrap();
        let body = json!({ "name": "stuck", "package": PACKAGE, "version": "1.0.0", "org": org });
        let _not_started = alice.apps().create(typed(body)).await;
        let node = &c.nodes[0].as_ref().unwrap().node;
        let app = node.sys(|s| s.apps.records.keys().next().cloned()).unwrap();
        let policy = json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } });
        let route = format!("orgs/{org}/upgrade-policy");
        let policy = Request::new(Method::POST, route.as_str()).json(policy);
        let _set = (alice.transport().confirmed(policy, &mut alice_pk).await).unwrap();
        let next = release("1.1.0", &variant(&spin, "v11"), &publisher);
        let _ = alice.packages().upload(next, None).await.unwrap();
        Self {
            c,
            alice,
            alice_pk,
            app,
        }
    }

    /// It had no state to go back to, so its restore point offers no undo.
    async fn has_no_undo(&self) {
        let route = format!("apps/{}/undo", self.app);
        let undo = get(&self.alice, &route).await.unwrap();
        assert_eq!(undo["available"], false, "{undo}");
        let why = &undo["reason"];
        assert_eq!(why["code"], "RESTORE_POINT_UNAVAILABLE", "{undo}");
        let message = why["message"].as_str().unwrap();
        assert!(message.contains("holds no app state"), "{undo}");
    }
}

/// An app whose `init` never applied, on each release it is given, is updated on its own as any
/// other.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_never_started_is_updated_on_its_own() {
    let w = NeverStarted::on(3).await;
    shift_clock(&w.c, DAY + 600);
    passes_until(
        &w.c,
        || async { running(&w.alice, &w.app).await == "1.1.0" },
        "the app that never started was not updated",
    )
    .await;
    w.has_no_undo().await;
}

/// ... and a person upgrades it through a replica that does not lead, which asks the leader: that
/// one says that it never started.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_that_never_started_is_upgraded_through_a_replica_that_does_not_lead() {
    let mut w = NeverStarted::on(3).await;
    let mut nodes = w.c.nodes.iter().flatten();
    let follower = nodes
        .position(|r| (r.node.hosted_even_empty(&w.app)).is_some_and(|g| !g.status().is_leader));
    let on = w.c.client(follower.expect("a replica that does not lead"));
    on.use_session(w.alice.session().await.unwrap()).await;
    let to = typed(json!({ "version": "1.1.0" }));
    let up = on.apps().upgrade(&w.app, to, Some(&mut w.alice_pk)).await;
    let _up = up.unwrap();
    assert_eq!(running(&w.alice, &w.app).await, "1.1.0");
    w.has_no_undo().await;
}

/// Uploads 1.1.0 of the package and waits until it is a green update of `app`.
async fn green_update(
    alice: &calimero_client::Client,
    publisher: &ed25519_dalek::SigningKey,
    app: &str,
) {
    let next = release("1.1.0", &variant(&kv_wasm(), "v11"), publisher);
    let _ok = alice.packages().upload(next, None).await.unwrap();
    let _green = get_until(alice, &format!("apps/{app}/update"), 15, |u| {
        u["available"]["class"] == "green"
    })
    .await;
}

fn group_of(c: &Cluster, app: &str) -> u64 {
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.sys(|s| s.apps.records[app].group)
}

/// Holds every snapshot of `group` once it is built, before it counts, or lets them go on.
fn hold_builds(c: &Cluster, group: u64, hold: bool) {
    for r in c.nodes.iter().flatten() {
        let dir = &r.node.config.data_dir;
        if hold {
            calimero_log::testing::hold_build(dir, group, BuildPoint::Record);
        } else {
            calimero_log::testing::release_build(dir, group);
        }
    }
}

fn short_waits(c: &Cluster) {
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::short_restore_point_wait(&r.node.config.data_dir, SHORT_WAIT);
    }
}

async fn builds_wait(c: &Cluster, group: u64) {
    for _ in 0..1200 {
        let mut nodes = c.nodes.iter().flatten();
        if nodes.any(|r| calimero_log::testing::build_waiting(&r.node.config.data_dir, group)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("no snapshot build waits");
}

/// Two apps that update on their own, the first a pass comes to first.
async fn two_auto_apps(
    alice: &calimero_client::Client,
    alice_pk: &mut calimero_identity::testing::SoftAuthenticator,
    publisher: &ed25519_dalek::SigningKey,
) -> (String, String) {
    let one = auto_app(alice, alice_pk, publisher).await;
    let org = home_org(alice).await;
    let two = json!({ "name": "notes 2", "package": PACKAGE, "version": "1.0.0", "org": org });
    let two = alice.apps().create(typed(two)).await.map(wire).unwrap();
    let two = two["appId"].as_str().unwrap().to_owned();
    if one < two {
        (one, two)
    } else {
        (two, one)
    }
}

fn updated(app: &Value) -> bool {
    app["release"]["version"] == "1.1.0"
}

/// The updates that outlive their pass count toward the most that run at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn updates_that_go_on_beside_the_passes_stay_within_the_most_at_once() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[64; 32]);
    let (first, second) = two_auto_apps(&alice, &mut alice_pk, &publisher).await;
    green_update(&alice, &publisher, &first).await;
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::most_auto_updates(&r.node.config.data_dir, 1);
    }
    let group = group_of(&c, &first);
    hold_builds(&c, group, true);
    shift_clock(&c, DAY + 600);
    // The pass that begins it, and one after that.
    assert_eq!(pass(&c).await, 0);
    builds_wait(&c, group).await;
    assert_eq!(pass(&c).await, 0);
    assert_eq!(running(&alice, &second).await, "1.0.0");
    hold_builds(&c, group, false);
    let _first = get_until(&alice, &format!("apps/{first}"), 60, updated).await;
    let _applied = pass(&c).await;
    let _second = get_until(&alice, &format!("apps/{second}"), 60, updated).await;
}

/// An update that still runs on a node that leads the system no more, and the new leader's own of
/// the same app, end in one upgrade that can be undone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_the_new_leader_begins_again_applies_once() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[65; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    green_update(&alice, &publisher, &app).await;
    let group = group_of(&c, &app);
    hold_builds(&c, group, true);
    shift_clock(&c, DAY + 600);
    builds_wait(&c, group).await;
    let nodes: Vec<_> = c.nodes.iter().flatten().map(|r| &r.node).collect();
    let busy = |n: &calimero_node::Node| !n.auto_updates_running().is_empty();
    let old = nodes.iter().find(|n| busy(n)).expect("the leader's update");
    let new = nodes.iter().find(|n| !busy(n)).unwrap();
    for _ in 0..1200 {
        if new.system.status().is_leader && busy(new) {
            break;
        }
        if !new.system.status().is_leader {
            // Refused while the old leader's lease lasts.
            let _r = new.system.raft().trigger().elect(false).await;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(busy(old) && busy(new), "both at it");
    hold_builds(&c, group, false);
    let _moved = get_until(&alice, &format!("apps/{app}"), 60, updated).await;
    for _ in 0..1200 {
        if !busy(old) && !busy(new) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    let app = get(&alice, &format!("apps/{app}")).await.unwrap();
    assert_eq!(app["lastUpgrade"]["ok"], true, "{app}");
    assert_eq!(
        app["lastUpgrade"]["fromRelease"]["version"], "1.0.0",
        "{app}"
    );
    assert!(app["restorePoint"]["file"].is_object(), "{app}");
}

/// The snapshot of a large app takes longer than a person's upgrade waits: the update applies
/// with its restore point all the same, and the other apps do not wait for it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_large_app_updates_on_its_own_without_holding_the_others_up() {
    // One node is enough: each replica more loads every release too, most of the test's time.
    let c = Cluster::start(1).await;
    short_waits(&c);
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::auto_update_turn(&r.node.config.data_dir, SHORT_WAIT);
    }
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[61; 32]);
    let (large, small) = two_auto_apps(&alice, &mut alice_pk, &publisher).await;
    let org = home_org(&alice).await;
    green_update(&alice, &publisher, &large).await;
    let group = group_of(&c, &large);
    hold_builds(&c, group, true);
    shift_clock(&c, DAY + 600);
    let began = tokio::time::Instant::now();
    let first = tokio::time::timeout(Duration::from_secs(10), pass(&c)).await;
    let _applied = first.expect("the pass waits for the large app");
    let _small = get_until(&alice, &format!("apps/{small}"), 10, updated).await;
    assert_eq!(running(&alice, &large).await, "1.0.0");
    // A later pass finds the large one still at it, and goes past it.
    let later = json!({ "name": "notes 3", "package": PACKAGE, "version": "1.0.0", "org": org });
    let later = alice.apps().create(typed(later)).await.map(wire).unwrap();
    let later = later["appId"].as_str().unwrap().to_owned();
    // The node's own pass may have found the app half made: it tries it again a minute later.
    let _applied = pass(&c).await;
    shift_clock(&c, DAY + 600 + 120);
    let _applied = pass(&c).await;
    let _later = get_until(&alice, &format!("apps/{later}"), 10, updated).await;
    let mut nodes = c.nodes.iter().flatten();
    let counted = nodes.any(|r| r.node.auto_updates_running().contains(&large));
    assert!(counted, "the large one still counts as running");
    // Past what a person's would wait.
    tokio::time::sleep_until(began + SHORT_WAIT * 2).await;
    assert_eq!(running(&alice, &large).await, "1.0.0");
    hold_builds(&c, group, false);
    let moved = get_until(&alice, &format!("apps/{large}"), 10, updated).await;
    assert_eq!(moved["lastUpgrade"]["auto"], true, "{moved}");
    assert!(moved["restorePoint"]["file"].is_object(), "{moved}");
}

/// The same where the system leader hosts none of the app's replicas and the app is written to
/// all the time: no snapshot ever holds all of it, only all it had when the update began.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_large_busy_app_the_leader_does_not_host_updates_on_its_own() {
    let c = Cluster::start(4).await;
    short_waits(&c);
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[63; 32]);
    let leader = c.nodes.iter().flatten();
    let leader = leader
        .map(|r| &r.node)
        .find(|n| n.system.status().is_leader);
    let leader = leader.expect("a system leader");
    // An organization's apps are on its own voters, chosen by load: one of a few is elsewhere.
    let mut found = None;
    for n in 0..8 {
        let (alice, mut pk) = signed_up(&c, 0, &format!("alice{n}")).await;
        let app = auto_app(&alice, &mut pk, &publisher).await;
        let id = leader.config.node_id;
        if leader.sys(|s| !s.apps.records[&app].replicas.contains(&id)) {
            found = Some((alice, app));
            break;
        }
    }
    let (alice, app) = found.expect("an app that is not on the leader");
    green_update(&alice, &publisher, &app).await;
    let group = group_of(&c, &app);
    // Each snapshot takes longer than a replica waits for it.
    let slow = SHORT_WAIT + Duration::from_secs(1);
    let mut busy = tokio::task::JoinSet::new();
    for r in c.nodes.iter().flatten() {
        let (node, dir) = (r.node.clone(), r.node.config.data_dir.clone());
        calimero_log::testing::hold_build(&dir, group, BuildPoint::Record);
        let _slow = busy.spawn(async move {
            let index = || node.engine.snapshot_file(group).ok().flatten().map(|s| s.0);
            loop {
                while !calimero_log::testing::build_waiting(&dir, group) {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
                tokio::time::sleep(slow).await;
                let before = index();
                calimero_log::testing::release_build(&dir, group);
                while index() == before {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                calimero_log::testing::hold_build(&dir, group, BuildPoint::Record);
            }
        });
    }
    let (writer, to) = (c.client(0), app.clone());
    writer.use_session(alice.session().await.unwrap()).await;
    let _writes = busy.spawn(async move {
        for n in 0..2000 {
            let args = json!({ "key": "k", "value": n.to_string() });
            let _any = (writer.apps())
                .call(&to, "set", Some(args), None, None, None)
                .await;
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    shift_clock(&c, DAY + 600);
    let _applied = pass(&c).await;
    let moved = get_until(&alice, &format!("apps/{app}"), 90, |a| {
        a["release"]["version"] == "1.1.0"
    })
    .await;
    busy.shutdown().await;
    hold_builds(&c, group, false);
    assert_eq!(moved["lastUpgrade"]["auto"], true, "{moved}");
    assert!(moved["restorePoint"]["file"].is_object(), "{moved}");
}

/// The time an update took to fail does not count toward the wait before it is tried again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_waits_from_when_it_failed_before_it_is_tried_again() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[62; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    green_update(&alice, &publisher, &app).await;
    for r in c.nodes.iter().flatten() {
        let dir = &r.node.config.data_dir;
        calimero_node::testing::restore_point_wait(dir, Duration::from_secs(3));
    }
    let group = group_of(&c, &app);
    hold_builds(&c, group, true);
    shift_clock(&c, DAY + 600);
    builds_wait(&c, group).await;
    shift_clock(&c, DAY + 690); // past the first backoff, counted from the pass's start
    for _ in 0..1200 {
        let mut nodes = c.nodes.iter().flatten();
        if nodes.all(|r| r.node.auto_updates_running().is_empty()) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    hold_builds(&c, group, false);
    assert_eq!(pass(&c).await, 0, "tried again at once");
    assert_eq!(running(&alice, &app).await, "1.0.0");
}

/// The newest release may be red for its code alone (its state version changed) while
/// sending no data out: the leader's classification finds it red, and the app moves on
/// its own to the newest release below it that is green, never left where it is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_red_newest_release_does_not_hold_back_a_green_one_below_it() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[44; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    for (version, wasm) in [
        ("1.1.0", variant(&kv_wasm(), "v11")),
        ("1.2.0", state_version(&variant(&kv_wasm(), "v12"), 2)),
    ] {
        let _ = alice
            .packages()
            .upload(release(version, &wasm, &publisher), None)
            .await
            .unwrap();
    }
    let update = get_until(&alice, &format!("apps/{app}/update"), 15, |u| {
        u["available"]["version"] == "1.2.0"
    })
    .await;
    assert_eq!(update["available"]["class"], "red", "{update}");

    shift_clock(&c, DAY + 600);
    passes_until(
        &c,
        || async { running(&alice, &app).await == "1.1.0" },
        "the green release below a red newest one never applied",
    )
    .await;
    // And the red one never does on its own.
    assert_eq!(pass(&c).await, 0);
    assert_eq!(running(&alice, &app).await, "1.1.0");
}

/// The node that took a restore point may no longer host the app when an undo is asked
/// for (a replica move took the app off it): what the app wrote since is then read from a
/// replica it is on now, and the undo never says it loses no writes when they are there.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_undo_counts_lost_writes_after_the_restore_points_node_lost_the_app() {
    let c = Cluster::start(4).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[45; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    let _ = alice
        .packages()
        .upload(
            release("1.1.0", &variant(&kv_wasm(), "v11"), &publisher),
            None,
        )
        .await
        .unwrap();
    let info = get(&alice, &format!("apps/{app}")).await.unwrap();
    let replicas: Vec<u64> = serde_json::from_value(info["replicas"].clone()).unwrap();
    let leader = c.app_leader(&app).expect("the app's leader") as u64 + 1;
    let follower = *replicas.iter().find(|r| **r != leader).unwrap();
    let spare = (1..=4).find(|n| !replicas.contains(n)).unwrap();

    // Upgraded through the follower, which takes the restore point itself.
    let at_follower = c.client(follower as usize - 1);
    let _s = at_follower.sign_in(&mut alice_pk).await.unwrap();
    let _up = at_follower
        .apps()
        .upgrade(
            &app,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut alice_pk),
        )
        .await
        .unwrap();
    let moved = get_until(&alice, &format!("apps/{app}"), 15, |a| {
        a["release"]["version"] == "1.1.0"
    })
    .await;
    assert_eq!(
        moved["restorePoint"]["file"]["node"],
        json!(follower),
        "{moved}"
    );
    let _r = alice
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "after" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    // The app moves off the follower; its restore point stays there.
    let ops = c.client(leader as usize - 1);
    ops.use_api_key("ops-secret").await;
    let kept: Vec<u64> = replicas
        .iter()
        .copied()
        .filter(|r| *r != follower)
        .chain([spare])
        .collect();
    let _ = ops
        .ops()
        .set_replicas(&app, typed(json!(kept)), Some(&harness::operator_sign))
        .await
        .unwrap();
    let gone = &c.nodes[follower as usize - 1].as_ref().unwrap().node;
    for _ in 0..100 {
        if gone.hosted(&app).is_none() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        gone.hosted(&app).is_none(),
        "the follower still hosts the app"
    );

    let plan = get(&alice, &format!("apps/{app}/undo")).await.unwrap();
    assert_eq!(plan["available"], true, "{plan}");
    let lost = &plan["apps"][0]["lostWrites"];
    assert_eq!(
        lost["any"], true,
        "the write since the upgrade is lost: {plan}"
    );
    assert!(
        lost["entriesSince"].as_u64().is_some_and(|n| n >= 1),
        "{plan}"
    );
}

/// Passes take turns: one called while the leader's own timed pass runs, or two called
/// together, never overlap, so a green update is moved once and no pass races another
/// on the same app (whose loser would note the winner's move as a failed upgrade).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn passes_take_turns_and_move_an_app_once() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[46; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    let _ = alice
        .packages()
        .upload(
            release("1.1.0", &variant(&kv_wasm(), "v11"), &publisher),
            None,
        )
        .await
        .unwrap();
    let _ = get_until(&alice, &format!("apps/{app}/update"), 15, |u| {
        u["available"]["class"] == "green"
    })
    .await;

    // The leader's own timed pass may run too (and apply it first): whichever pass moves
    // the app, the others find nothing left to do.
    shift_clock(&c, DAY + 600);
    let (a, b) = tokio::join!(pass(&c), pass(&c));
    assert!(
        a + b <= 1,
        "the app moved once, not by both passes: {a} + {b}"
    );
    let moved = get_until(&alice, &format!("apps/{app}"), 15, |a| {
        a["release"]["version"] == "1.1.0"
    })
    .await;
    // Moved once: its last upgrade is that move, on its own, not a racing pass's failure.
    let last = &moved["lastUpgrade"];
    assert_eq!(last["ok"], true, "{moved}");
    assert_eq!(last["auto"], true, "{moved}");
    assert_eq!(last["toRelease"]["version"], "1.1.0", "{moved}");
    let nodes = c.nodes.iter().flatten();
    let most = nodes
        .map(|r| calimero_node::testing::most_auto_update_passes_at_once(&r.node.config.data_dir));
    assert_eq!(most.max(), Some(1), "two passes ran at once");
}

/// Only the system leader's pass moves anything: a pass on a node that does not lead the
/// system group (one that lost the leadership mid-pass, as after a failover) upgrades
/// nothing, so it never races the new leader's pass on the same apps.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pass_off_the_system_leader_moves_nothing() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[47; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    let _ = alice
        .packages()
        .upload(
            release("1.1.0", &variant(&kv_wasm(), "v11"), &publisher),
            None,
        )
        .await
        .unwrap();
    let _ = get_until(&alice, &format!("apps/{app}/update"), 15, |u| {
        u["available"]["class"] == "green"
    })
    .await;
    shift_clock(&c, DAY + 600);
    let follower = c
        .nodes
        .iter()
        .flatten()
        .find(|r| !r.node.system.status().is_leader)
        .expect("a follower");
    assert_eq!(
        follower.node.auto_update_once().await,
        0,
        "a node that does not lead the system group upgraded an app"
    );
}

/// An update applies on its own only to a release the app's owner may use: Mal, once a
/// member of Bobco, made an instance of Bobco's private release in his own organization
/// under the automatic policy; removed from Bobco, he never gets its next private release,
/// however many passes run past the hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_never_applies_on_its_own_to_a_release_its_owner_may_not_use() {
    let c = Cluster::start(3).await;
    let (bob, mut bob_pk) = signed_up(&c, 0, "bob").await;
    let (mal, mut mal_pk) = signed_up(&c, 1, "mal").await;
    let bobco = bob
        .orgs()
        .create("Bobco", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let malco = mal
        .orgs()
        .create("Malco", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let mal_id = mal.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = bob
        .orgs()
        .set_member(&bobco, &mal_id, OrgRole::Member, Some(&mut bob_pk))
        .await
        .unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[48; 32]);
    let _ = bob
        .packages()
        .upload(release("1.0.0", &kv_wasm(), &publisher), Some(&bobco))
        .await
        .unwrap();
    let app = mal
        .apps()
        .create(typed(
            json!({ "name": "p", "package": PACKAGE, "version": "1.0.0", "org": malco }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _set = mal
        .transport()
        .confirmed(
            Request::new(
                Method::POST,
                format!("orgs/{malco}/upgrade-policy").as_str(),
            )
            .json(json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } })),
            &mut mal_pk,
        )
        .await
        .unwrap();
    let _ = bob
        .orgs()
        .remove_member(&bobco, &mal_id, Some(&mut bob_pk))
        .await
        .unwrap();
    let _ = bob
        .packages()
        .upload(
            release("1.1.0", &variant(&kv_wasm(), "v11"), &publisher),
            Some(&bobco),
        )
        .await
        .unwrap();

    shift_clock(&c, DAY + 600);
    for _ in 0..3 {
        let _ = pass(&c).await;
    }
    assert_eq!(running(&mal, &app).await, "1.0.0");
}

/// An update applies on its own to an instance from a deployment only while its offer
/// serves: Mal, a member of Bobco, offers Bobco's private release in his deployment and
/// moves the offer to its next one; removed from Bobco, his offer no longer serves, and
/// Carol's instance from it stays where it is, however many passes run past the hold.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_never_applies_on_its_own_from_an_offer_that_no_longer_serves() {
    let c = Cluster::start(3).await;
    let (bob, mut bob_pk) = signed_up(&c, 0, "bob").await;
    let (mal, mut mal_pk) = signed_up(&c, 1, "mal").await;
    let (carol, mut carol_pk) = signed_up(&c, 2, "carol").await;
    let org_of = |answer: Value| answer["orgId"].as_str().unwrap().to_owned();
    let bobco = org_of(
        bob.orgs()
            .create("Bobco", None, None)
            .await
            .map(wire)
            .unwrap(),
    );
    let caro = org_of(
        carol
            .orgs()
            .create("Caro", None, None)
            .await
            .map(wire)
            .unwrap(),
    );
    let mal_id = mal.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = bob
        .orgs()
        .set_member(&bobco, &mal_id, OrgRole::Member, Some(&mut bob_pk))
        .await
        .unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[49; 32]);
    let _ = bob
        .packages()
        .upload(release("1.0.0", &kv_wasm(), &publisher), Some(&bobco))
        .await
        .unwrap();
    let d = mal
        .deployments()
        .create(
            "labs",
            typed(json!({ "account": mal_id })),
            Some(&mut mal_pk),
        )
        .await
        .map(wire)
        .unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = mal
        .deployments()
        .offer(&d, "p", PACKAGE, "1.0.0", Some(&mut mal_pk))
        .await
        .unwrap();
    let app = carol
        .apps()
        .create(typed(
            json!({ "name": "p", "deployment": d, "package": PACKAGE, "org": caro }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _set = carol
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{caro}/upgrade-policy").as_str())
                .json(json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } })),
            &mut carol_pk,
        )
        .await
        .unwrap();
    let _ = bob
        .packages()
        .upload(
            release("1.1.0", &variant(&kv_wasm(), "v11"), &publisher),
            Some(&bobco),
        )
        .await
        .unwrap();
    let _ = mal
        .deployments()
        .offer(&d, "p", PACKAGE, "1.1.0", Some(&mut mal_pk))
        .await
        .unwrap();
    let _ = bob
        .orgs()
        .remove_member(&bobco, &mal_id, Some(&mut bob_pk))
        .await
        .unwrap();

    shift_clock(&c, DAY + 600);
    for _ in 0..3 {
        let _ = pass(&c).await;
    }
    assert_eq!(running(&carol, &app).await, "1.0.0");
}

/// A green update that drops a method waits for a person: another app may call it (here
/// the plugin's `askWho` calls the calendar's `whoView`), so it never applies on its own,
/// and a quiet release below it still does. A person may still approve it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_green_update_that_drops_a_method_waits_for_a_person() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[47; 32]);
    let uses = json!({
        "cal": { "package": PACKAGE, "range": "^1", "mode": "attach", "methods": ["whoView"] },
    });
    for mpk in [
        release("1.0.0", &kv_wasm(), &publisher),
        release_of("com.test.plugin", "1.0.0", &kv_wasm(), &publisher, uses),
    ] {
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let org = home_org(&alice).await;
    let create = |name: &str, package: &str| {
        typed(json!({ "name": name, "package": package, "version": "1.0.0", "org": org }))
    };
    let calendar = alice
        .apps()
        .create(create("calendar", PACKAGE))
        .await
        .unwrap()
        .app_id;
    let plugin = alice
        .apps()
        .create(create("plugin", "com.test.plugin"))
        .await
        .unwrap()
        .app_id;
    let ask = || {
        alice.apps().call(
            &plugin,
            "askWho",
            Some(json!({ "app": calendar })),
            None,
            None,
            None,
        )
    };
    let _granted = alice
        .apps()
        .delegate(&plugin, &calendar, Some(&mut alice_pk))
        .await
        .unwrap();
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let person = json!(format!("account:{alice_id} via:{plugin}"));
    assert_eq!(ask().await.unwrap().result, person);

    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy").as_str())
                .json(json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    let dropped = rename_method(&kv_wasm(), "whoView", "whoVieX");
    for mpk in [
        release("1.0.1", &variant(&kv_wasm(), "v101"), &publisher),
        release("1.1.0", &dropped, &publisher),
    ] {
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let update = get_until(&alice, &format!("apps/{calendar}/update"), 15, |u| {
        u["available"]["version"] == "1.1.0"
    })
    .await;
    assert_eq!(update["available"]["class"], "green", "{update}");
    assert_eq!(
        update["available"]["removedMethods"],
        json!(["whoView"]),
        "{update}"
    );

    // Past the hold, the quiet 1.0.1 applies on its own and 1.1.0 never does.
    shift_clock(&c, DAY + 600);
    passes_until(
        &c,
        || async { running(&alice, &calendar).await == "1.0.1" },
        "the release below it never applied",
    )
    .await;
    for _ in 0..3 {
        assert_eq!(
            pass(&c).await,
            0,
            "a release that drops a method applied on its own"
        );
    }
    assert_eq!(running(&alice, &calendar).await, "1.0.1");
    assert_eq!(ask().await.unwrap().result, person);
    let waiting = get(&alice, &format!("apps/{calendar}/update"))
        .await
        .unwrap();
    assert_eq!(waiting["available"]["version"], "1.1.0", "{waiting}");
    assert_eq!(waiting["mayApprove"], true, "{waiting}");
}

/// An update that would move the unit's members waits for a person: an update on its own
/// moves the instance alone, so `notes` 0.2.0, whose lock pins its member `kv` at 0.1.1,
/// never applies on its own while `kv` runs 0.1.0, and a release below it that keeps
/// `kv` where it is still does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_that_would_move_the_units_members_waits_for_a_person() {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[53; 32]);
    let (notes, kv) = ("com.test.unit-notes", "com.test.unit-kv");
    let kv_at =
        |version: &str| json!({ "kv": { "package": kv, "range": "^0.1", "version": version } });
    for mpk in [
        release_of(kv, "0.1.0", &kv_wasm(), &publisher, Value::Null),
        release_of(
            kv,
            "0.1.1",
            &variant(&kv_wasm(), "kv011"),
            &publisher,
            Value::Null,
        ),
        release_of(notes, "0.1.0", &kv_wasm(), &publisher, kv_at("0.1.0")),
    ] {
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let org = home_org(&alice).await;
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": notes, "version": "0.1.0", "org": org }),
        ))
        .await
        .unwrap()
        .app_id;
    let created = get(&alice, &format!("apps/{app}")).await.unwrap();
    let member = created["links"]["kv"]
        .as_str()
        .expect("the unit's member")
        .to_owned();
    assert_eq!(running(&alice, &member).await, "0.1.0");

    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy").as_str())
                .json(json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    for mpk in [
        release_of(
            notes,
            "0.1.5",
            &variant(&kv_wasm(), "n015"),
            &publisher,
            kv_at("0.1.0"),
        ),
        release_of(
            notes,
            "0.2.0",
            &variant(&kv_wasm(), "n020"),
            &publisher,
            kv_at("0.1.1"),
        ),
    ] {
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let update = get_until(&alice, &format!("apps/{app}/update"), 15, |u| {
        u["available"]["version"] == "0.2.0"
    })
    .await;
    assert_eq!(update["available"]["class"], "green", "{update}");
    assert_eq!(update["unit"], true, "{update}");

    // Past the hold, 0.1.5 applies on its own and 0.2.0 never does.
    shift_clock(&c, DAY + 600);
    passes_until(
        &c,
        || async { running(&alice, &app).await == "0.1.5" },
        "the release that keeps the members never applied",
    )
    .await;
    for _ in 0..3 {
        assert_eq!(
            pass(&c).await,
            0,
            "an update that moves the members applied on its own"
        );
    }
    assert_eq!(running(&alice, &app).await, "0.1.5");
    assert_eq!(running(&alice, &member).await, "0.1.0");
    let waiting = get(&alice, &format!("apps/{app}/update")).await.unwrap();
    assert_eq!(waiting["available"]["version"], "0.2.0", "{waiting}");
}

/// A green update creates and links an app its release uses before the instance moves; one whose
/// new member (or that member's own) sends data out is red, waits for a person, creates nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_creates_the_member_it_adds_on_its_own_unless_that_member_sends_data_out() {
    let sending = &["https://api.example.com/"];
    let chatty = (
        "com.test.add-chatty",
        "com.test.add-chatty-kv",
        &sending[..],
    );
    only_the_quiet_member_is_created(chatty, Value::Null).await;
}

/// The same where the member it adds sends nothing, but one that member creates does.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_creates_the_member_it_adds_on_its_own_unless_a_member_of_that_one_sends_data_out(
) {
    let index =
        json!({ "package": "com.test.add-nested-index", "range": "^0.1", "version": "0.1.0" });
    let nested = ("com.test.add-nested", "com.test.add-nested-kv", &[][..]);
    only_the_quiet_member_is_created(nested, json!({ "index": index })).await;
}

async fn only_the_quiet_member_is_created(
    (held_notes, held_kv, held_sends): (&str, &str, &[&str]),
    held_uses: Value,
) {
    let c = Cluster::start(3).await;
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[59; 32]);
    let org = home_org(&alice).await;
    let uses = |kv: &str| json!({ "kv": { "package": kv, "range": "^0.1", "version": "0.1.0" } });
    if let Some(index) = held_uses["index"]["package"].as_str() {
        let sending = &["https://api.example.com/"];
        let mpk = release_sending(index, "0.1.0", &kv_wasm(), &publisher, Value::Null, sending);
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let pairs = [
        (
            "com.test.add-quiet",
            "com.test.add-quiet-kv",
            &[][..],
            Value::Null,
        ),
        (held_notes, held_kv, held_sends, held_uses),
    ];
    let mut apps = Vec::new();
    for (notes, kv, sends, kv_uses) in pairs.clone() {
        for mpk in [
            release_sending(kv, "0.1.0", &kv_wasm(), &publisher, kv_uses, sends),
            release_of(notes, "0.1.0", &kv_wasm(), &publisher, Value::Null),
        ] {
            let _ = alice.packages().upload(mpk, None).await.unwrap();
        }
        let app = alice
            .apps()
            .create(typed(
                json!({ "name": notes, "package": notes, "version": "0.1.0", "org": org }),
            ))
            .await
            .unwrap()
            .app_id;
        apps.push(app);
    }
    let _set = alice
        .transport()
        .confirmed(
            Request::new(Method::POST, format!("orgs/{org}/upgrade-policy").as_str())
                .json(json!({ "policy": { "autoApply": "noDestinations", "holdHours": 24 } })),
            &mut alice_pk,
        )
        .await
        .unwrap();
    for (notes, kv, _, _) in pairs {
        let mpk = release_of(
            notes,
            "0.2.0",
            &variant(&kv_wasm(), "0.2.0"),
            &publisher,
            uses(kv),
        );
        let _ = alice.packages().upload(mpk, None).await.unwrap();
    }
    let (quiet, held_app) = (&apps[0], &apps[1]);
    for (app, class) in [(quiet, "green"), (held_app, "red")] {
        let update = get_until(&alice, &format!("apps/{app}/update"), 15, |u| {
            u["available"]["version"] == "0.2.0"
        })
        .await;
        assert_eq!(update["available"]["class"], class, "{update}");
    }

    shift_clock(&c, DAY + 600);
    passes_until(
        &c,
        || async { running(&alice, quiet).await == "0.2.0" },
        "the green update that adds a member never applied",
    )
    .await;
    let moved = get(&alice, &format!("apps/{quiet}")).await.unwrap();
    let kv = moved["links"]["kv"]
        .as_str()
        .expect("the member it created");
    assert_eq!(running(&alice, kv).await, "0.1.0");
    for _ in 0..3 {
        let _ = pass(&c).await;
    }
    let held = get(&alice, &format!("apps/{held_app}")).await.unwrap();
    assert_eq!(held["release"]["version"], "0.1.0", "{held}");
    assert!(
        held["links"].is_null(),
        "a held update created its member: {held}"
    );
}

/// The nodes of `c` wait only briefly for the record of an upgrade another one may be writing.
fn short_record_waits(c: &Cluster) {
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::record_wait(&r.node.config.data_dir, SHORT_WAIT);
    }
}

async fn set(alice: &calimero_client::Client, app: &str, value: &str) {
    let entry = json!({ "key": "k", "value": value });
    let set = (alice.apps()).call(app, "set", Some(entry), None, None, None);
    let _set = set.await.unwrap();
}

/// The restore point the last switch of `app`'s group names.
fn switched_with(node: &calimero_node::Node, app: &str) -> Option<Value> {
    let head = (node.hosted(app)?).read_local(|m, _| m.state.component.head.switched.clone());
    head.map(|s| json!(s.restore_point))
}

/// The leader never hears that the app's group took the new code: the next try records the update
/// with the restore point taken before the switch, and the undo goes back to it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_whose_answer_was_lost_is_recorded_with_its_restore_point() {
    let c = Cluster::start(1).await;
    short_record_waits(&c);
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[66; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    green_update(&alice, &publisher, &app).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.lose_next_switch_answer();
    shift_clock(&c, DAY + 600);
    assert_eq!(pass(&c).await, 0, "its answer was lost");
    assert_eq!(running(&alice, &app).await, "1.0.0");
    let point = switched_with(node, &app).expect("the switch names its restore point");
    set(&alice, &app, "after").await;

    shift_clock(&c, DAY + 600 + 120); // past the first backoff
    let _applied = pass(&c).await;
    let moved = get_until(&alice, &format!("apps/{app}"), 20, updated).await;
    assert_eq!(moved["lastUpgrade"]["auto"], true, "{moved}");
    assert_eq!(moved["restorePoint"]["file"], point, "{moved}");
    let plan = get(&alice, &format!("apps/{app}/undo")).await.unwrap();
    assert_eq!(plan["apps"][0]["lostWrites"]["any"], true, "{plan}");
    let undone = (alice.apps()).undo(&app, None, None, Some(&mut alice_pk));
    assert_eq!(undone.await.map(wire).unwrap()["restored"], true);
    assert_eq!(read(&alice, &app, "k").await, json!("before"));
}

/// A cluster whose app switched to 1.1.0 unrecorded, and whose node `at` that holds the restore
/// point `point` is down.
struct HolderDown {
    c: Cluster,
    alice: calimero_client::Client,
    app: String,
    point: Value,
    at: usize,
    config: calimero_node::Config,
}

impl HolderDown {
    fn left(&self) -> &calimero_node::Node {
        &self.c.nodes[(self.at + 1) % 3].as_ref().unwrap().node
    }

    fn record(&self) -> Value {
        self.left().sys(|s| json!(s.apps.records[&self.app]))
    }

    /// Several tries from `later` on, as one may end before it asks for the restore point: the
    /// time of the last.
    async fn tries(&self, mut later: u64) -> u64 {
        for _ in 0..3 {
            later += 2 * calimero_node::node::AUTO_UPDATE_RETRY_MAX_SECS;
            shift_clock(&self.c, later);
            assert_eq!(pass(&self.c).await, 0);
            tries_ended(&self.c).await;
        }
        later
    }
}

async fn tries_ended(c: &Cluster) {
    let idle = || (c.nodes.iter().flatten()).all(|r| r.node.auto_updates_running().is_empty());
    harness::poll::until(harness::poll::EVENTUALLY, "the try ended", idle).await;
}

async fn holder_down() -> HolderDown {
    let mut c = Cluster::start(3).await;
    short_record_waits(&c);
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[67; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    green_update(&alice, &publisher, &app).await;
    let session = alice.session().await.unwrap();
    for r in c.nodes.iter().flatten() {
        r.node.lose_next_switch_answer();
    }
    shift_clock(&c, DAY + 600);
    let nodes: Vec<_> = (c.nodes.iter().flatten())
        .map(|r| std::sync::Arc::clone(&r.node))
        .collect();
    let find = || nodes.iter().find_map(|n| switched_with(n, &app));
    let point = harness::poll::found(harness::poll::EVENTUALLY, "the group switched", find).await;
    drop(nodes);

    let at = usize::try_from(point["node"].as_u64().unwrap()).unwrap() - 1;
    let mut config = c.nodes[at].as_ref().unwrap().node.config.clone();
    config.bootstrap = false;
    c.stop(at).await;
    let other = (at + 1) % 3;
    let alice = c.client(other);
    alice.use_session(session).await;
    let left = &c.nodes[other].as_ref().unwrap().node;
    let led = || {
        left.system
            .status()
            .leader
            .is_some_and(|l| l != point["node"])
    };
    harness::poll::until(harness::poll::EVENTUALLY, "another node leads", led).await;
    let led = || c.app_leader(&app).is_some();
    harness::poll::until(harness::poll::EVENTUALLY, "the app has a leader", led).await;
    HolderDown {
        c,
        alice,
        app,
        point,
        at,
        config,
    }
}

/// While the node with the restore point is down the new leader records no update, and notes no
/// failure; once that node is back, the update is recorded with the point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_waits_for_the_node_that_holds_its_restore_point() {
    let down = holder_down().await;
    let later = down.tries(DAY + 600).await;
    let record = down.record();
    assert_eq!(record["release"]["version"], "1.0.0", "{record}");
    assert!(record["lastUpgrade"].is_null(), "{record}");

    let HolderDown {
        mut c,
        alice,
        app,
        point,
        at,
        config,
    } = down;
    let back = harness::poll::eventually(harness::poll::EVENTUALLY, "it is back", || {
        calimero_node::run(config.clone())
    });
    let back = back.await;
    back.node
        .advance_clock(i64::try_from(later).unwrap() * 1000);
    c.nodes[at] = Some(back);
    shift_clock(
        &c,
        later + 2 * calimero_node::node::AUTO_UPDATE_RETRY_MAX_SECS,
    );
    let _applied = pass(&c).await;
    let moved = get_until(&alice, &format!("apps/{app}"), 15, updated).await;
    assert_eq!(moved["lastUpgrade"]["auto"], true, "{moved}");
    assert_eq!(moved["restorePoint"]["file"], point, "{moved}");
}

/// ... and where it never comes back, a person is asked to repair the record once that node would
/// have dropped the file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_whose_restore_points_node_stays_down_waits_for_a_person_in_the_end() {
    let down = holder_down().await;
    let _later = down.tries(8 * DAY).await;
    let record = down.record();
    assert!(record["lastUpgrade"].is_null(), "too early: {record}");
    let _later = down.tries(9 * DAY + 1200).await;
    let noted = || !down.record()["lastUpgrade"].is_null();
    harness::poll::until(harness::poll::EVENTUALLY, "it is noted", noted).await;
    let record = down.record();
    let code = &record["lastUpgrade"]["error"]["code"];
    assert_eq!(code, "NO_UNDO_LEFT", "{record}");
    assert_eq!(record["release"]["version"], "1.0.0", "{record}");
}

/// A restore point that does not read once is asked for again, and the update recorded with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_waits_for_a_restore_point_that_does_not_read() {
    let (c, alice, _pk, app) = before_its_update().await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.lose_next_switch_answer();
    shift_clock(&c, DAY + 600);
    assert_eq!(pass(&c).await, 0);
    let named = || switched_with(node, &app);
    let point = harness::poll::found(harness::poll::EVENTUALLY, "it switched", named).await;
    let name = point["source"]["name"].as_str().unwrap();
    let manifest = (node.config.data_dir)
        .join(calimero_node::node::RESTORE_POINTS_DIR)
        .join(&app)
        .join(format!("{name}{}", calimero_node::backup::MANIFEST_SUFFIX));
    let aside = manifest.with_extension("aside");
    std::fs::rename(&manifest, &aside).unwrap();
    std::fs::create_dir(&manifest).unwrap(); // reads as an error
    shift_clock(&c, DAY + 600 + 120); // past the first backoff
    assert_eq!(pass(&c).await, 0);
    tries_ended(&c).await;
    std::fs::remove_dir(&manifest).unwrap();
    std::fs::rename(&aside, &manifest).unwrap();
    let record = node.sys(|s| json!(s.apps.records[&app]));
    assert!(record["lastUpgrade"].is_null(), "{record}");

    shift_clock(&c, 2 * DAY);
    let _applied = pass(&c).await;
    let moved = get_until(&alice, &format!("apps/{app}"), 15, updated).await;
    assert_eq!(moved["restorePoint"]["file"], point, "{moved}");
}

/// An app that runs 1.1.0 while its record names 1.0.0, with no restore point left: the update is
/// noted as failed once and tried no more, also with a newer release there, until a person's
/// upgrade repaired the record.
async fn waits_for_a_person(c: &Cluster, w: (calimero_client::Client, SoftAuthenticator, String)) {
    let (alice, mut alice_pk, app) = w;
    let path = format!("apps/{app}");
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[68; 32]);
    let _tried = pass(c).await;
    let noted = get_until(&alice, &path, 15, |a| !a["lastUpgrade"].is_null()).await;
    let last = &noted["lastUpgrade"];
    assert_eq!(last["ok"], false, "{noted}");
    assert_eq!(last["error"]["code"], "NO_UNDO_LEFT", "{noted}");
    let why =
        "the app runs com.test.auto@1.1.0, its record names com.test.auto@1.0.0, and no undo \
               is left; an upgrade to com.test.auto@1.1.0 by hand repairs the record, for an \
               instance of a deployment only while that offers com.test.auto@1.1.0";
    assert_eq!(last["error"]["message"], why);
    assert_eq!(noted["release"]["version"], "1.0.0", "{noted}");

    let next = release("1.2.0", &variant(&kv_wasm(), "v12"), &publisher);
    let _ok = alice.packages().upload(next, None).await.unwrap();
    shift_clock(c, 4 * DAY);
    for _ in 0..3 {
        assert_eq!(pass(c).await, 0);
    }
    let still = get(&alice, &path).await.unwrap();
    assert_eq!(still["lastUpgrade"], *last, "noted once");

    let by_hand = typed(json!({ "version": "1.1.0" }));
    let by_hand = (alice.apps()).upgrade(&app, by_hand, Some(&mut alice_pk));
    let _up = by_hand.await.unwrap();
    let repaired = get_until(&alice, &path, 15, |a| a["release"]["version"] != "1.0.0").await;
    let newest = || async { running(&alice, &app).await == "1.2.0" };
    passes_until(c, newest, "updates apply on their own again").await;
    let moved = get(&alice, &path).await.unwrap();
    assert!(moved["restorePoint"]["file"].is_object(), "{moved}");
    let from = &moved["lastUpgrade"]["fromRelease"]["version"];
    assert_eq!(from, "1.1.0", "{repaired}, then {moved}");
}

/// A cluster of one node and alice's app on it, which 1.1.0 would update once the clock moves on.
async fn before_its_update() -> (Cluster, calimero_client::Client, SoftAuthenticator, String) {
    let c = Cluster::start(1).await;
    short_record_waits(&c);
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[68; 32]);
    let app = auto_app(&alice, &mut alice_pk, &publisher).await;
    green_update(&alice, &publisher, &app).await;
    (c, alice, alice_pk, app)
}

/// ... as where the restore point's file is gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_whose_restore_point_is_gone_waits_for_a_person() {
    let (c, alice, pk, app) = before_its_update().await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.lose_next_switch_answer();
    shift_clock(&c, DAY + 600);
    assert_eq!(pass(&c).await, 0);
    let named = || switched_with(node, &app);
    let _point = harness::poll::found(harness::poll::EVENTUALLY, "it switched", named).await;
    let dir = (node.config.data_dir).join(calimero_node::node::RESTORE_POINTS_DIR);
    std::fs::remove_dir_all(dir.join(&app)).unwrap();
    shift_clock(&c, DAY + 600 + 120); // past the first backoff
    waits_for_a_person(&c, (alice, pk, app)).await;
}

/// ... where a leader of an earlier release switched the app, whose entry names none ...
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_switched_by_an_earlier_release_waits_for_a_person() {
    switched_by_another(|_| None).await;
}

/// ... and where the node that took it is no node of the cluster any more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_whose_restore_points_node_left_waits_for_a_person() {
    let source = json!({ "name": "p", "sha256": "", "index": 1 });
    let left = |group| json!({ "node": 9, "group": group, "source": source });
    switched_by_another(|group| Some(typed(left(group)))).await;
}

/// The app's group switches to 1.1.0 by an entry with the restore point `named` of that group.
async fn switched_by_another(named: impl Fn(u64) -> Option<RestorePointFile>) {
    use calimero_node::component::{encode_entry, ComponentCmd};
    let (c, alice, pk, app) = before_its_update().await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let bundle =
        node.sys(|s| s.packages.records[PACKAGE].versions["1.1.0"].app_parts()[""].clone());
    let group = node.hosted(&app).unwrap();
    let switch = |m: &calimero_node::app::AppMachine, _: u64| {
        calimero_log::Proposal::Append(encode_entry(&ComponentCmd::Upgrade {
            bundle: bundle.clone(),
            compute_bundle: None,
            job_delivery: None,
            base_index: m.state.last_index,
            restore_point: named(group.id()),
            ts_ms: 1,
        }))
    };
    let _p = (group.propose(switch, calimero_log::testing::soon()).await).unwrap();
    shift_clock(&c, DAY + 600);
    waits_for_a_person(&c, (alice, pk, app)).await;
}
