//! A release declaring `lineage: pinned` keeps its instances on its package and signer, moving
//! only forward (`SystemState::within_lineage`): an organization's owner moving one to an older
//! release, to another package (their own or the operator's catalog) or to a raw bundle is
//! refused before the passkey is asked for, and the operator is held to it too. Either way the
//! app's group keeps the bundle it ran: the move is refused before `__upgrade` reaches it.
//!
//! Builds the component kv fixture `apps/fixture-kv` from this checkout
//! (see `harness/cluster.rs`).

use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use serde_json::{json, Value};

use crate::harness;

use harness::poll::{settles, EVENTUALLY};
use harness::{kv_wasm, signed_up, typed, wire, Cluster};

const SEALED: &str = "com.test.sealed";
const OTHER: &str = "com.test.other";
const CATALOG: &str = "com.test.catalog";
const SIGNER: u8 = 6;

/// A signed single-service `.mpk` of `package@version`, its WASM tagged so each release ships
/// its own, declaring `lineage: pinned` when `pinned`.
fn release(package: &str, version: &str, pinned: bool) -> Vec<u8> {
    release_using(package, version, pinned, &Value::Null)
}

/// [`release`] whose manifest declares `uses`, when not null.
fn release_using(package: &str, version: &str, pinned: bool, uses: &Value) -> Vec<u8> {
    let wasm = tagged(&format!("{package}@{version}"));
    release_parts(package, version, pinned, uses, wasm, None, SIGNER)
}

/// [`release`] signed by the key `seed` names.
fn release_by(package: &str, version: &str, pinned: bool, seed: u8) -> Vec<u8> {
    let wasm = tagged(&format!("{package}@{version}"));
    release_parts(package, version, pinned, &Value::Null, wasm, None, seed)
}

/// A pinning release of `package@version` shipping `wasm` and, when given, `compute`.
fn release_parts(
    package: &str,
    version: &str,
    pinned: bool,
    uses: &Value,
    wasm: Vec<u8>,
    compute: Option<Vec<u8>>,
    seed: u8,
) -> Vec<u8> {
    use sha2::Digest;
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    let artifact = |path: &str, bytes: &[u8]| json!({ "path": path, "hash": hex::encode(sha2::Sha256::digest(bytes)), "size": bytes.len() });
    let mut manifest = json!({
        "version": "1.0",
        "package": package,
        "appVersion": version,
        "signerId": calimero_bundle::derive_signer_id_did_key(key.verifying_key().as_bytes()),
        "minRuntimeVersion": "0.1.0",
        "wasm": artifact("app.wasm", &wasm),
    });
    if let Some(c) = &compute {
        manifest["compute"] = artifact("compute.wasm", c);
    }
    if pinned {
        manifest["lineage"] = json!("pinned");
    }
    if !uses.is_null() {
        manifest["uses"] = uses.clone();
    }
    calimero_bundle::sign_manifest_json(&mut manifest, &key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let mut entries = vec![
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm),
    ];
    entries.extend(compute.map(|c| ("compute.wasm", c)));
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// The kv fixture with a custom section named `tag`: another module that runs the same.
fn tagged(tag: &str) -> Vec<u8> {
    with_section(kv_wasm(), tag)
}

/// `wasm` with a custom section named `tag`.
fn with_section(mut wasm: Vec<u8>, tag: &str) -> Vec<u8> {
    wasm.extend([
        0,
        u8::try_from(1 + tag.len()).unwrap(),
        u8::try_from(tag.len()).unwrap(),
    ]);
    wasm.extend_from_slice(tag.as_bytes());
    wasm
}

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

/// How many assertions the passkey has made.
fn assertions(pk: &SoftAuthenticator) -> u64 {
    serde_json::from_str::<Value>(&pk.to_json()).unwrap()["counter"]
        .as_u64()
        .unwrap()
}

/// The bundle `app`'s group runs on node 0.
fn group_bundle(c: &Cluster, app: &str) -> Option<String> {
    c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .hosted(app)
        .unwrap()
        .read_local(|m, _| m.state.bundle.clone())
}

async fn create(owner: &Client, version: &str, org: Option<&str>) -> String {
    let mut body = json!({ "name": "store", "package": SEALED, "version": version });
    if let Some(org) = org {
        body["org"] = json!(org);
    }
    s(&owner.apps().create(typed(body)).await.map(wire).unwrap()["appId"])
}

/// On an open cluster, where the organization's owner is a deployer: an instance of a pinning
/// release records its lineage, and each move off it (an older release, their own package, the
/// operator's catalog, a raw bundle) is refused before the passkey with the group's bundle
/// unchanged; a newer release of the package goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pinned_instance_moves_only_forward_on_its_own_package() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for (package, version, pinned) in [
        (SEALED, "1.0.0", true),
        (SEALED, "1.1.0", true),
        (SEALED, "1.2.0", true),
        (OTHER, "1.0.0", false),
    ] {
        let _ok = alice
            .packages()
            .upload(release(package, version, pinned), Some(&org))
            .await
            .unwrap_or_else(|e| panic!("{package}@{version}: {e}"));
    }
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    let _ok = ops
        .ops()
        .package_upload(release(CATALOG, "1.0.0", false))
        .await
        .unwrap();
    let raw = alice
        .packages()
        .bundle_put(tagged("raw"))
        .await
        .map(|b| b.hash)
        .unwrap();

    let app = create(&alice, "1.1.0", Some(&org)).await;

    let moves = [
        (
            "an older release",
            json!({ "version": "1.0.0" }),
            "LINEAGE_OLDER_RELEASE",
        ),
        (
            "their own package",
            json!({ "package": OTHER, "version": "1.0.0" }),
            "OUTSIDE_LINEAGE",
        ),
        (
            "the catalog",
            json!({ "package": CATALOG, "version": "1.0.0" }),
            "OUTSIDE_LINEAGE",
        ),
        ("a raw bundle", json!({ "bundle": raw }), "OUTSIDE_LINEAGE"),
    ];
    let mut moved = Vec::new();
    for (what, body, code) in moves {
        let before = (group_bundle(&c, &app), assertions(&pk));
        match alice.apps().upgrade(&app, typed(body), Some(&mut pk)).await {
            Ok(_) => moved.push(what),
            Err(e) => {
                assert_eq!(e.code(), Some(code), "{what}: {e}");
                assert_eq!(
                    (group_bundle(&c, &app), assertions(&pk)),
                    before,
                    "{what}: refused before the passkey, the group unmoved"
                );
            }
        }
    }
    assert!(moved.is_empty(), "moved off the lineage to {moved:?}");
    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["lineage"]["package"], json!(SEALED), "{record}");
    assert!(
        s(&record["lineage"]["signerId"]).starts_with("did:key:"),
        "{record}"
    );

    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.2.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
}

/// Where the operator upgrades apps, it is held to the lineage as anyone is: `run_upgrade`
/// refuses the move before the app's group runs it, so the group keeps its bundle.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_cannot_move_a_pinned_instance_off_its_lineage() {
    use calimero_node::system::{Authority, Governance};
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance = Governance {
            app_upgrades: Authority::Operator,
            ..Governance::default()
        };
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    for (package, version, pinned) in [
        (SEALED, "1.0.0", true),
        (SEALED, "1.1.0", true),
        (CATALOG, "1.0.0", false),
    ] {
        let _ok = ops
            .ops()
            .package_upload(release(package, version, pinned))
            .await
            .unwrap_or_else(|e| panic!("{package}@{version}: {e}"));
    }
    let app = create(&alice, "1.1.0", None).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let running = node.app(&app).await.unwrap().bundle;
    assert_eq!(group_bundle(&c, &app).as_ref(), Some(&running));

    let mut moved = Vec::new();
    for (what, body, code) in [
        (
            "an older release",
            json!({ "version": "1.0.0" }),
            "LINEAGE_OLDER_RELEASE",
        ),
        (
            "the catalog",
            json!({ "package": CATALOG, "version": "1.0.0" }),
            "OUTSIDE_LINEAGE",
        ),
    ] {
        match harness::ops_signed(&ops, &format!("ops/apps/{app}/upgrade"), body).await {
            Ok(_) => moved.push(what),
            Err(e) => assert_eq!(e.code(), Some(code), "{what}: {e}"),
        }
        assert_eq!(
            group_bundle(&c, &app).as_ref(),
            Some(&running),
            "{what}: the group still runs the release it ran"
        );
    }
    assert!(moved.is_empty(), "the operator moved it to {moved:?}");
    assert_eq!(node.app(&app).await.unwrap().bundle, running);
}

/// An upgrade judged against a bundle the app's group has since left is refused by the group
/// (`BundleMoved`), so a racing second upgrade never lands on code the record does not name:
/// here, the second of two upgrades judged on 1.1.0 arrives after the first moved it to 1.2.0.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_judged_on_a_bundle_the_group_left_is_refused() {
    use calimero_node::node::CallRequest;
    use calimero_node::types::Caller;
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for version in ["1.1.0", "1.2.0"] {
        let _ok = alice
            .packages()
            .upload(release(SEALED, version, true), Some(&org))
            .await
            .unwrap();
    }
    let app = create(&alice, "1.1.0", Some(&org)).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let judged = node.app(&app).await.unwrap().bundle;
    let _up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.2.0" })), Some(&mut pk))
        .await
        .unwrap();
    let moved = node.app(&app).await.unwrap().bundle;
    assert_ne!(judged, moved);

    let late = node
        .call(&CallRequest::host(
            app.clone(),
            "__upgrade",
            json!({ "bundle": judged, "from": { "bundle": judged, "computeBundle": null } }),
            Caller::System,
        ))
        .await
        .unwrap();
    assert_eq!(late.error["code"], "BundleMoved", "{:?}", late.error);
    assert_eq!(group_bundle(&c, &app), Some(moved.clone()));
    assert_eq!(node.app(&app).await.unwrap().bundle, moved);
}

/// Two upgrades of one app at once, as the operator may send them: whatever the order the
/// group and the log take them in, the group ends on the bundle the record names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_upgrades_leave_the_group_on_the_recorded_bundle() {
    use calimero_node::system::{Authority, Governance};
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance = Governance {
            app_upgrades: Authority::Operator,
            ..Governance::default()
        };
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let _ok = ops
            .ops()
            .package_upload(release(SEALED, version, true))
            .await
            .unwrap();
    }
    let node = &c.nodes[0].as_ref().unwrap().node;
    for round in 0..3 {
        let app = create(&alice, "1.0.0", None).await;
        let (a, b) = (c.client(1), c.client(2));
        a.use_api_key("ops-secret").await;
        b.use_api_key("ops-secret").await;
        let path = format!("ops/apps/{app}/upgrade");
        let (_x, _y) = tokio::join!(
            harness::ops_signed(&a, &path, json!({ "version": "1.2.0" })),
            harness::ops_signed(&b, &path, json!({ "version": "1.1.0" })),
        );
        let record = node.app(&app).await.unwrap().bundle;
        let mut group = None;
        for _ in 0..50 {
            group = group_bundle(&c, &app);
            if group.as_ref() == Some(&record) {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(group, Some(record), "round {round}");
    }
}

/// A unit's upgrade is refused before the passkey when it would move a pinned member to an
/// older release, so the instance never moves without its member.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_unit_never_moves_without_its_pinned_member() {
    const NOTES: &str = "com.test.notes";
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let uses = |kv: &str| json!({ "kv": { "package": SEALED, "range": "^1", "version": kv } });
    for (package, version, pinned, u) in [
        (SEALED, "1.0.0", true, Value::Null),
        (SEALED, "1.1.0", true, Value::Null),
        (NOTES, "1.0.0", false, uses("1.1.0")),
        (NOTES, "2.0.0", false, uses("1.0.0")),
    ] {
        let _ok = alice
            .packages()
            .upload(release_using(package, version, pinned, &u), Some(&org))
            .await
            .unwrap_or_else(|e| panic!("{package}@{version}: {e}"));
    }
    let made = alice
        .apps()
        .create(typed(
            json!({ "name": "notes", "package": NOTES, "version": "1.0.0", "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    let notes = s(&made["appId"]);
    let kv = s(&made["links"]["kv"]);
    let before = assertions(&pk);
    let e = alice
        .apps()
        .upgrade_unit(&notes, "2.0.0", None, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("LINEAGE_OLDER_RELEASE"), "{e}");
    assert_eq!(assertions(&pk), before, "refused before the passkey");
    for (app, version) in [(&notes, "1.0.0"), (&kv, "1.1.0")] {
        let record = alice.apps().get(app).await.map(wire).unwrap();
        assert_eq!(record["release"]["version"], json!(version), "{record}");
    }
}

/// An upgrade whose switch ran on the app's group but whose record never followed (a crash, a
/// refusal at apply) leaves the group ahead of the record. Upgrading to the release the group
/// already runs then succeeds without running anything, and the record catches up; later
/// upgrades go on as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_half_finished_upgrade_is_repaired_by_upgrading_to_what_the_group_runs() {
    use calimero_node::node::CallRequest;
    use calimero_node::types::Caller;
    let c = Cluster::start(3).await;
    // No upgrade records the switch, so the repair waits for that record in vain.
    for r in c.nodes.iter().flatten() {
        calimero_node::testing::record_wait(
            &r.node.config.data_dir,
            std::time::Duration::from_secs(1),
        );
    }
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for version in ["1.1.0", "1.2.0", "1.3.0"] {
        let _ok = alice
            .packages()
            .upload(release(SEALED, version, true), Some(&org))
            .await
            .unwrap();
    }
    let app = create(&alice, "1.1.0", Some(&org)).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let recorded = node.app(&app).await.unwrap().bundle;
    let ahead = node.sys(|s| s.packages.records[SEALED].versions["1.2.0"].services[""].clone());
    let switched = node
        .call(&CallRequest::host(
            app.clone(),
            "__upgrade",
            json!({ "bundle": ahead, "from": { "bundle": recorded, "computeBundle": null } }),
            Caller::System,
        ))
        .await
        .unwrap();
    assert!(switched.error.is_null(), "{:?}", switched.error);
    let in_group = || std::future::ready(group_bundle(&c, &app));
    let in_record = || async { node.app(&app).await.unwrap().bundle };
    settles(
        EVENTUALLY,
        "the group switched",
        Some(ahead.clone()),
        in_group,
    )
    .await;
    assert_eq!(in_record().await, recorded, "no record");

    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.2.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    settles(EVENTUALLY, "the record caught up", ahead.clone(), in_record).await;
    assert_eq!(group_bundle(&c, &app), Some(ahead.clone()));
    // Catching up ran nothing, so it left nothing to undo: an undo would claim to revert
    // code the group no longer ran before it.
    let e = alice
        .apps()
        .undo(&app, None, None, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NO_RESTORE_POINT"), "{e}");
    assert_eq!(group_bundle(&c, &app), Some(ahead));

    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.3.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    // 1.3.0's bundle, in the record and the group alike once node 0 has applied both.
    let to = node.sys(|s| s.packages.records[SEALED].versions["1.3.0"].services[""].clone());
    settles(
        EVENTUALLY,
        "the record moved to 1.3.0",
        to.clone(),
        in_record,
    )
    .await;
    settles(EVENTUALLY, "the group moved to 1.3.0", Some(to), in_group).await;
}

/// The code `app`'s group runs on node 0: its bundle and compute part.
fn group_code(c: &Cluster, app: &str) -> (Option<String>, Option<String>) {
    c.nodes[0]
        .as_ref()
        .unwrap()
        .node
        .hosted(app)
        .unwrap()
        .read_local(|m, _| {
            (
                m.state.bundle.clone(),
                m.state.component.head.compute_bundle.clone(),
            )
        })
}

/// Pinning releases 1.0.0 to 1.2.0 of the compute fixture: one app component, each its own
/// compute part. Answers the cluster (the operator holding upgrades) and the app's id.
async fn compute_lineage() -> (Cluster, String) {
    use calimero_node::system::{Authority, Governance};
    let c = Cluster::start_with(3, |cfg| {
        cfg.governance = Governance {
            app_upgrades: Authority::Operator,
            ..Governance::default()
        };
    })
    .await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let both = crate::common::components("fixture-compute");
    let compute = both.compute.clone().unwrap();
    let ops = c.client(1);
    ops.use_api_key("ops-secret").await;
    for version in ["1.0.0", "1.1.0", "1.2.0"] {
        let mpk = release_parts(
            SEALED,
            version,
            true,
            &Value::Null,
            both.app.clone(),
            Some(with_section(compute.clone(), version)),
            SIGNER,
        );
        let _ok = ops.ops().package_upload(mpk).await.unwrap();
    }
    let app = create(&alice, "1.0.0", None).await;
    (c, app)
}

/// An upgrade judged on code whose compute part the group has since left is refused, as one
/// whose bundle moved is: the group never goes back to older compute code.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_judged_on_compute_the_group_left_is_refused() {
    use calimero_node::node::CallRequest;
    use calimero_node::types::Caller;
    let (c, app) = compute_lineage().await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let parts = |version: &str| {
        node.sys(|s| {
            let v = &s.packages.records[SEALED].versions[version];
            (v.services[""].clone(), v.compute[""].clone())
        })
    };
    let (bundle, first) = parts("1.0.0");
    let (_, next) = parts("1.1.0");
    let judged = json!({ "bundle": bundle, "computeBundle": first });
    let switch = |compute: &str| {
        CallRequest::host(
            app.clone(),
            "__upgrade",
            json!({ "bundle": bundle, "computeBundle": compute, "from": judged }),
            Caller::System,
        )
    };
    let moved = node.call(&switch(&next)).await.unwrap();
    assert!(moved.error.is_null(), "{:?}", moved.error);
    let late = node.call(&switch(&first)).await.unwrap();
    assert_eq!(late.error["code"], "BundleMoved", "{:?}", late.error);
    assert_eq!(group_code(&c, &app), (Some(bundle.clone()), Some(next)));
}

/// Two operator upgrades at once to releases sharing the app component: the group ends on the
/// code, compute part included, the record names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_compute_upgrades_leave_the_group_on_the_recorded_code() {
    let (c, _first) = compute_lineage().await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let (bob, _pk) = signed_up(&c, 2, "bob").await;
    for round in 0..3 {
        let app = create(&bob, "1.0.0", None).await;
        let (a, b) = (c.client(1), c.client(2));
        a.use_api_key("ops-secret").await;
        b.use_api_key("ops-secret").await;
        let path = format!("ops/apps/{app}/upgrade");
        let (_x, _y) = tokio::join!(
            harness::ops_signed(&a, &path, json!({ "version": "1.2.0" })),
            harness::ops_signed(&b, &path, json!({ "version": "1.1.0" })),
        );
        let record = node.app(&app).await.unwrap();
        let recorded = (Some(record.bundle), record.compute_bundle);
        let mut group = (None, None);
        for _ in 0..50 {
            group = group_code(&c, &app);
            if group == recorded {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        }
        assert_eq!(group, recorded, "round {round}");
    }
}

/// An unpinned instance offered a pinning release of its package sees the update as red with
/// `pinsLineage`, and the words the consent page shows; once upgraded it records the lineage
/// and the release it left is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_into_a_pinning_release_pins_the_instance_and_says_so() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for (version, pinned) in [("0.9.0", false), ("1.0.0", true)] {
        let _ok = alice
            .packages()
            .upload(release(SEALED, version, pinned), Some(&org))
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
    }
    let app = create(&alice, "0.9.0", Some(&org)).await;
    let update = alice.apps().update(&app).await.map(wire).unwrap();
    let available = &update["available"];
    assert_eq!(available["class"], "red", "{update}");
    assert_eq!(
        available["reasons"][0],
        json!({ "code": "pinsLineage", "member": null, "package": SEALED }),
        "{update}"
    );
    assert!(s(&available["summary"]).contains("never back"), "{update}");

    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.0.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["lineage"]["package"], json!(SEALED), "{record}");
    let e = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "0.9.0" })), Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("LINEAGE_OLDER_RELEASE"), "{e}");
}

/// An instance pinned already, now on a later release that declares nothing, sees a pinning
/// release as no new pin: not red for `pinsLineage`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pinned_instance_is_not_shown_a_new_pin() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for (version, pinned) in [("1.0.0", true), ("1.1.0", false), ("1.2.0", true)] {
        let _ok = alice
            .packages()
            .upload(release(SEALED, version, pinned), Some(&org))
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
    }
    let app = create(&alice, "1.0.0", Some(&org)).await;
    let _up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.1.0" })), Some(&mut pk))
        .await
        .unwrap();
    let update = alice.apps().update(&app).await.map(wire).unwrap();
    let available = &update["available"];
    assert_eq!(available["version"], "1.2.0", "{update}");
    assert_eq!(available["class"], "green", "{update}");
    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.2.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
}

const MOVED: &str = "com.test.moved";

/// The `did:key` of the key `seed` names.
fn did(seed: u8) -> String {
    let key = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
    calimero_bundle::derive_signer_id_did_key(key.verifying_key().as_bytes())
}

/// The package's handover to the key `to`, signed by the key `by` names.
async fn hand_over(
    c: &Cluster,
    owner: &Client,
    (from, to, by): (u8, u8, u8),
) -> Result<Value, String> {
    use ed25519_dalek::Signer;
    let state = owner
        .packages()
        .handover_state(SEALED)
        .await
        .map(wire)
        .unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&[by; 32]);
    let taker = ed25519_dalek::SigningKey::from_bytes(&[to; 32]);
    let message = calimero_node::system::package_handover_message(
        &c.name,
        SEALED,
        &did(from),
        &did(to),
        state["generation"].as_u64().unwrap(),
    );
    owner
        .packages()
        .handover(
            SEALED,
            &did(to),
            &calimero_identity::b64url(&key.verifying_key().to_bytes()),
            &calimero_identity::b64url(&key.sign(&message).to_bytes()),
            &calimero_identity::b64url(&taker.verifying_key().to_bytes()),
            &calimero_identity::b64url(&taker.sign(&message).to_bytes()),
        )
        .await
        .map(wire)
        .map_err(|e| e.code().unwrap_or("?").to_owned())
}

/// A signed handover moves the package to the new key: its releases are accepted and the old
/// key's are not, and the pinned instance follows with no owner action. A statement the
/// current key did not sign, one that names the current key, and a replay are refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_signed_handover_moves_a_pinned_instance_to_the_new_key() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for version in ["1.0.0", "1.1.0"] {
        let _ok = alice
            .packages()
            .upload(release(SEALED, version, true), Some(&org))
            .await
            .unwrap();
    }
    let app = create(&alice, "1.0.0", Some(&org)).await;

    for (what, args) in [
        ("another key signs", (6, 8, 9)),
        ("the key names itself", (6, 6, 6)),
    ] {
        let refused = hand_over(&c, &alice, args).await;
        assert!(refused.is_err(), "{what}: {refused:?}");
    }
    let state = alice
        .packages()
        .handover_state(SEALED)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(state["signerId"], json!(did(SIGNER)), "{state}");

    let done = hand_over(&c, &alice, (6, 8, 6)).await.unwrap();
    assert_eq!(done["signerId"], json!(did(8)), "{done}");
    assert_eq!(done["generation"], json!(1), "{done}");

    let old = alice
        .packages()
        .upload(release_by(SEALED, "1.2.0", true, 6), Some(&org))
        .await;
    assert!(old.is_err(), "the old key still publishes");
    let _ok = alice
        .packages()
        .upload(release_by(SEALED, "1.3.0", true, 8), Some(&org))
        .await
        .unwrap();

    let up = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.3.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["lineage"]["signerId"], json!(did(8)), "{record}");

    let replay = hand_over(&c, &alice, (6, 8, 6)).await;
    assert!(replay.is_err(), "a replayed handover: {replay:?}");
}

/// The owner moves a pinned instance to a release of another package signed by another key,
/// with their passkey; without `moveLineage` the same upgrade stays `OUTSIDE_LINEAGE`, and
/// afterwards the instance is pinned to the new package and never goes back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_moves_a_pinned_instance_to_a_new_lineage_with_a_passkey() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for (package, version, seed) in [
        (SEALED, "1.0.0", 6),
        (MOVED, "1.0.0", 8),
        (MOVED, "0.5.0", 8),
    ] {
        let _ok = alice
            .packages()
            .upload(release_by(package, version, true, seed), Some(&org))
            .await
            .unwrap();
    }
    let app = create(&alice, "1.0.0", Some(&org)).await;
    let target = json!({ "package": MOVED, "version": "1.0.0" });

    let before = (group_bundle(&c, &app), assertions(&pk));
    let e = alice
        .apps()
        .upgrade(&app, typed(target.clone()), Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("OUTSIDE_LINEAGE"), "{e}");
    assert_eq!((group_bundle(&c, &app), assertions(&pk)), before);

    let mut body = target;
    body["moveLineage"] = json!(true);
    let up = alice
        .apps()
        .upgrade(&app, typed(body), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    assert!(assertions(&pk) > before.1, "the move asked for the passkey");
    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["lineage"]["package"], json!(MOVED), "{record}");
    assert_eq!(record["lineage"]["signerId"], json!(did(8)), "{record}");

    let older = alice
        .apps()
        .upgrade(
            &app,
            typed(json!({ "package": MOVED, "version": "0.5.0" })),
            Some(&mut pk),
        )
        .await
        .unwrap_err();
    assert_eq!(older.code(), Some("LINEAGE_OLDER_RELEASE"), "{older}");
}

/// Under a second-approver policy a move off a lineage waits for a first approval of its
/// target package and version: the first approver's own apply of it is refused, and the
/// instance stays on its lineage meanwhile.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_move_under_a_second_approver_policy_waits_for_its_first_approval() {
    let c = Cluster::start(3).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let org = s(&alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    for (package, version, pinned, seed) in [(SEALED, "1.0.0", true, 6), (MOVED, "1.0.0", true, 8)]
    {
        let _ok = alice
            .packages()
            .upload(release_by(package, version, pinned, seed), Some(&org))
            .await
            .unwrap();
    }
    let _set = alice
        .transport()
        .confirmed(
            calimero_client::Request::new(
                reqwest::Method::POST,
                format!("orgs/{org}/upgrade-policy"),
            )
            .json(json!({ "policy": { "secondApprover": true } })),
            &mut pk,
        )
        .await
        .unwrap();
    let app = create(&alice, "1.0.0", Some(&org)).await;
    let mv = json!({ "package": MOVED, "version": "1.0.0", "moveLineage": true });

    let waits = alice
        .apps()
        .upgrade(&app, typed(mv.clone()), Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(waits.code(), Some("SECOND_APPROVAL_REQUIRED"), "{waits}");

    let missing = alice
        .apps()
        .approve_upgrade(&app, "9.9.9", Some(MOVED), None, Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(missing.code(), Some("NOT_INSTALLED"), "{missing}");

    let first = alice
        .apps()
        .approve_upgrade(&app, "1.0.0", Some(MOVED), None, Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(first["approval"]["package"], json!(MOVED), "{first}");
    assert_eq!(
        first["approval"]["reasons"][0]["code"], "movesLineage",
        "{first}"
    );
    let again = alice
        .apps()
        .upgrade(&app, typed(mv), Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(
        again.code(),
        Some("SECOND_APPROVAL_REQUIRED"),
        "the first approver does not apply it: {again}"
    );
    let record = alice.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["lineage"]["package"], json!(SEALED), "{record}");
}
