//! Rooms, a `calimero:app` component, installed as a signed `.mpk` the way
//! the node installs packages: uploaded (`POST /packages`) and from the
//! operator's registry (`POST /packages/install`), then created from its release.
//! A package whose WASM is a component runs on the component executor like a raw
//! component upload does.

// Tests corrupt or drop a node's stored bytes directly, off any runtime path.
#![allow(clippy::disallowed_methods)]

use crate::common;
use crate::common::code;
use crate::harness::poll::{settles, until, EVENTUALLY};

use std::collections::BTreeMap;
use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::Client;
use calimero_identity::testing::SoftAuthenticator;
use calimero_log::testing::BuildPoint;
use calimero_node::types::{Components, Executor};
use common::{
    home_org, mpk_named_service, mpk_needing, mpk_parts, mpk_with, signed_up, typed, wire, Cluster,
    PUBLISHER,
};
use serde_json::{json, Value};

/// A signed single-service `.mpk`, the shape `meroctl app pack` signs.
/// An app's replicas sorted by id: these tests check which nodes hold an app,
/// not the order, which `placement::order_for_leader` rotates to spread the
/// initial leader across apps.
fn sorted(mut replicas: Vec<u64>) -> Vec<u64> {
    replicas.sort_unstable();
    replicas
}

fn mpk(package: &str, version: &str, wasm: &[u8], key: &ed25519_dalek::SigningKey) -> Vec<u8> {
    mpk_with(package, version, wasm, None, key)
}

/// A registry serving `{base}/artifacts/{package}/{version}/{file}`.
async fn serve_registry(files: BTreeMap<String, Vec<u8>>) -> String {
    use axum::extract::Path;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;
    let files = std::sync::Arc::new(files);
    let app = axum::Router::new().route(
        "/artifacts/{package}/{version}/{file}",
        axum::routing::get(
            move |Path((package, version, _file)): Path<(String, String, String)>| {
                let files = std::sync::Arc::clone(&files);
                async move {
                    match files.get(&format!("{package}@{version}")) {
                        Some(b) => (StatusCode::OK, b.clone()).into_response(),
                        None => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _serving = tokio::spawn(async move { axum::serve(listener, app).await });
    format!("http://{addr}/")
}

/// An org of `owner`'s, with Rooms created in it from `package@version`; Rooms then
/// takes a room (an admin's call), refuses the same room again, and answers a view.
async fn run_rooms_from(c: &Cluster, owner: &Client, package: &str, version: &str) {
    let org = owner
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "rooms", "package": package, "version": version, "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    let record = c.nodes[0].as_ref().unwrap().node.app(&app).await.unwrap();
    assert_eq!(record.executor, Executor::Component, "a component package");
    let added = owner
        .apps()
        .call(
            &app,
            "addRoom",
            Some(json!({ "id": "r1", "name": "Blue", "capacity": 4 })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(
        !added.receipt.signature.is_empty(),
        "the answer carries a receipt"
    );
    let e = owner
        .apps()
        .call(
            &app,
            "addRoom",
            Some(json!({ "id": "r1", "name": "Blue", "capacity": 4 })),
            None,
            None,
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert_eq!(e.details().unwrap()["code"], "Duplicate", "{e}");
    let mine = owner
        .apps()
        .view(
            &app,
            "myBookings",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(mine.result, Value::Array(Vec::new()));
    // Every replica runs it on its component executor.
    for i in 0..3 {
        let node = &c.nodes[i].as_ref().unwrap().node;
        let executor = crate::harness::poll::found(
            crate::harness::poll::EVENTUALLY,
            &format!("node {i} hosts the app"),
            || {
                node.hosted(&app)
                    .and_then(|g| g.read_local(|m, _| m.state.executor()))
            },
        )
        .await;
        assert_eq!(executor, Executor::Component, "node {i}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn rooms_installs_and_runs_as_an_uploaded_signed_package() {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (owner, _pk) = signed_up(&c, 0, "owner").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let rooms = common::rooms();
    // Production nodes take no raw WASM, component or not.
    let e = owner
        .packages()
        .bundle_put(rooms.clone())
        .await
        .map(|b| b.hash)
        .unwrap_err();
    assert!(e.to_string().starts_with("403"), "{e}");
    let installed = owner
        .packages()
        .upload(
            mpk("com.test.rooms", "1.0.0", &rooms, &publisher),
            Some(&home_org(&owner).await),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(installed["version"], json!("1.0.0"));
    run_rooms_from(&c, &owner, "com.test.rooms", "1.0.0").await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn rooms_installs_and_runs_from_the_registry() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let rooms = common::rooms();
    let url = serve_registry(BTreeMap::from([(
        "com.test.rooms@1.0.0".to_owned(),
        mpk("com.test.rooms", "1.0.0", &rooms, &publisher),
    )]))
    .await;
    let c = Cluster::start_with(3, |cfg| {
        cfg.registry = Some(url.clone());
        cfg.allow_unsigned_bundles = false;
    })
    .await;
    let (owner, _pk) = signed_up(&c, 0, "owner").await;
    let installed = owner
        .packages()
        .install("com.test.rooms", "1.0.0", None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(installed["version"], json!("1.0.0"));
    run_rooms_from(&c, &owner, "com.test.rooms", "1.0.0").await;
}

fn abi(component: &[u8]) -> Value {
    calimero_app_build::abi_of(component)
        .unwrap()
        .expect("an ABI")
}

/// `component` with its ABI changed by `edit`.
fn patched(component: &[u8], edit: impl FnOnce(&mut Value)) -> Vec<u8> {
    let mut abi = abi(component);
    edit(&mut abi);
    calimero_app_build::with_abi(component, &abi).unwrap()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}

async fn compute_cluster() -> (Cluster, Client, SoftAuthenticator) {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (owner, pk) = signed_up(&c, 0, "owner").await;
    (c, owner, pk)
}

async fn install(owner: &Client, version: &str, wasm: &[u8], compute: Option<&[u8]>) -> Value {
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    owner
        .packages()
        .upload(
            mpk_with("com.test.compute", version, wasm, compute, &key),
            Some(&home_org(owner).await),
        )
        .await
        .map(wire)
        .unwrap()
}

async fn refused(owner: &Client, wasm: &[u8], compute: &[u8]) -> calimero_client::Error {
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    owner
        .packages()
        .upload(
            mpk_with("com.test.compute", "1.0.0", wasm, Some(compute), &key),
            Some(&home_org(owner).await),
        )
        .await
        .unwrap_err()
}

async fn create(owner: &Client, version: &str) -> String {
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "compute", "package": "com.test.compute", "version": version }),
        ))
        .await
        .map(wire)
        .unwrap();
    created["appId"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_with_both_components_records_both_and_its_app_runs_calls() {
    let (c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().expect("a compute component");
    install(&owner, "1.0.0", &both.app, Some(&job)).await;

    let (main_hash, job_hash) = (sha256_hex(&both.app), sha256_hex(&job));
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.sys(|s| {
        let release = &s.packages.records["com.test.compute"].versions["1.0.0"];
        assert_eq!(release.services[""], main_hash);
        assert_eq!(release.compute[""], job_hash);
        let at = s.packages.bundles[&job_hash]
            .package
            .as_ref()
            .expect("a release");
        assert!(at.compute, "{at:?}");
        assert!(
            !s.packages.bundles[&main_hash]
                .package
                .as_ref()
                .unwrap()
                .compute
        );
    });
    assert!(node.engine.get_blob(&job_hash).unwrap().is_some());

    let app = create(&owner, "1.0.0").await;
    let record = node.app(&app).await.unwrap();
    assert_eq!(record.bundle, main_hash);
    assert_eq!(record.compute_bundle.as_deref(), Some(job_hash.as_str()));
    let done = owner
        .apps()
        .view(
            &app,
            "done",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(done.result, json!("0"));
}

/// Sets `path`'s modification time two hours back, past the component cache's sweep grace.
fn age(path: &std::path::Path) {
    let then = std::time::SystemTime::now() - Duration::from_secs(2 * 60 * 60);
    std::fs::File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(then)
        .unwrap();
}

/// A node's component cache keeps what its apps run and deletes the artifacts of components
/// no app uses any more, so an upgrade or a deleted app leaves no compiled code behind.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_component_cache_keeps_only_what_apps_run() {
    let (c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    install(&owner, "1.0.0", &both.app, None).await;
    let _app = create(&owner, "1.0.0").await;

    let node = &c.nodes[0].as_ref().unwrap().node;
    let dir = node.config.data_dir.join("components");
    let main_hash = sha256_hex(&both.app);
    let names = || -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    };
    let kept = names();
    assert_eq!(kept.len(), 2, "the app's artifact and its .mac: {kept:?}");
    assert!(kept.iter().all(|n| n.starts_with(&main_hash)), "{kept:?}");
    // A component no app runs any more, compiled by this wasmtime and config.
    let gone = "ab".repeat(32);
    for name in &kept {
        std::fs::write(dir.join(name.replace(&main_hash, &gone)), b"old").unwrap();
    }
    for name in names() {
        age(&dir.join(name));
    }

    let swept = node.sweep_component_cache();
    assert_eq!(swept.files, 2, "{swept:?}");
    assert_eq!(names(), kept);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_without_a_compute_artifact_installs_and_its_app_runs_calls() {
    let (c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    install(&owner, "1.0.0", &both.app, None).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    assert!(
        node.sys(|s| s.packages.records["com.test.compute"].versions["1.0.0"]
            .compute
            .is_empty())
    );

    let app = create(&owner, "1.0.0").await;
    assert_eq!(node.app(&app).await.unwrap().compute_bundle, None);
    let done = owner
        .apps()
        .view(
            &app,
            "done",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(done.result, json!("0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_abi_that_disagrees_with_the_main_abi_is_refused() {
    let (_c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let cheaper = patched(&job, |a| {
        a["methods"]["digest"]["compute"]["fuel"] = json!(1)
    });
    let e = refused(&owner, &both.app, &cheaper).await;
    assert_eq!(e.code(), Some("COMPUTE_ABI_MISMATCH"), "{e}");

    let extra = patched(&job, |a| {
        a["methods"]["other"] = a["methods"]["digest"].clone();
    });
    let e = refused(&owner, &both.app, &extra).await;
    assert_eq!(e.code(), Some("COMPUTE_ABI_MISMATCH"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_component_that_imports_state_is_refused() {
    let (_c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    // The app component imports `calimero:app/storage`, which no compute world has.
    let e = refused(&owner, &both.app, &both.app).await;
    assert_eq!(e.code(), Some("BAD_BUNDLE"), "{e}");
    assert!(e.to_string().contains("calimero:app/storage"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_component_must_carry_a_compute_world_abi() {
    let (_c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let app_abi = abi(&both.app);
    let wrong_world = calimero_app_build::with_abi(&job, &app_abi).unwrap();
    let e = refused(&owner, &both.app, &wrong_world).await;
    assert_eq!(e.code(), Some("BAD_BUNDLE"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_component_cannot_be_a_services_main_component() {
    let (_c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let e = owner
        .packages()
        .upload(
            mpk("com.test.compute", "1.0.0", &job, &key),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_BUNDLE"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_running_releases_compute_hash_follows_an_upgrade() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    let main2 = patched(&both.app, |a| a["build"] = json!(2));
    let job2 = patched(&job, |a| a["build"] = json!(2));
    install(&owner, "1.0.1", &main2, Some(&job2)).await;
    install(
        &owner,
        "1.0.2",
        &patched(&both.app, |a| a["build"] = json!(3)),
        None,
    )
    .await;

    let app = create(&owner, "1.0.0").await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let running = || async { node.app(&app).await.unwrap().compute_bundle };
    // What the app's group runs, which a run pins: set with the bundle by the same entry.
    let in_group = || {
        std::future::ready(
            node.hosted(&app)
                .unwrap()
                .read_local(|m, _| m.state.component.head.compute_bundle.clone()),
        )
    };
    settles(
        EVENTUALLY,
        "the record's compute",
        Some(sha256_hex(&job)),
        running,
    )
    .await;
    settles(
        EVENTUALLY,
        "the group's compute",
        Some(sha256_hex(&job)),
        in_group,
    )
    .await;
    for (version, expect) in [("1.0.1", Some(sha256_hex(&job2))), ("1.0.2", None)] {
        let up = owner
            .apps()
            .upgrade(&app, typed(json!({ "version": version })), Some(&mut pk))
            .await
            .map(wire)
            .unwrap();
        assert_eq!(up["status"], "ok", "{up}");
        assert_eq!(up["compute"], json!(expect.is_some()), "{up}");
        settles(EVENTUALLY, version, expect.clone(), running).await;
        settles(EVENTUALLY, version, expect, in_group).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_created_or_upgraded_by_bundle_hash_takes_that_releases_compute_component() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let main2 = patched(&both.app, |a| a["build"] = json!(2));
    let job2 = patched(&job, |a| a["build"] = json!(2));
    let main3 = patched(&both.app, |a| a["build"] = json!(3));
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    install(&owner, "1.0.1", &main2, Some(&job2)).await;
    install(&owner, "1.0.2", &main3, None).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    let by_hash = |wasm: &[u8]| json!({ "name": "compute", "bundle": sha256_hex(wasm) });

    let created = owner
        .apps()
        .create(typed(by_hash(&both.app)))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(created["compute"], json!(true), "{created}");
    let app = created["appId"].as_str().unwrap().to_owned();
    let running = || async { node.app(&app).await.unwrap().compute_bundle };
    settles(EVENTUALLY, "created", Some(sha256_hex(&job)), running).await;

    let up = owner
        .apps()
        .upgrade(
            &app,
            typed(json!({ "bundle": sha256_hex(&main2) })),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["compute"], json!(true), "{up}");
    settles(
        EVENTUALLY,
        "upgraded to 1.0.1",
        Some(sha256_hex(&job2)),
        running,
    )
    .await;

    let up = owner
        .apps()
        .upgrade(
            &app,
            typed(json!({ "bundle": sha256_hex(&main3) })),
            Some(&mut pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["compute"], json!(false), "{up}");
    settles(EVENTUALLY, "upgraded to 1.0.2", None, running).await;
    let plain = owner
        .apps()
        .create(typed(by_hash(&main3)))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(plain["compute"], json!(false), "{plain}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_bundle_hash_shared_by_releases_with_different_compute_is_ambiguous() {
    let (_c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let job2 = patched(&job, |a| a["build"] = json!(2));
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    install(&owner, "1.0.1", &both.app, Some(&job2)).await;
    let e = owner
        .apps()
        .create(typed(
            json!({ "name": "compute", "bundle": sha256_hex(&both.app) }),
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("AMBIGUOUS_COMPUTE"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_that_changes_only_compute_code_gives_its_app_its_own_compute_hash() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let job2 = patched(&job, |a| a["build"] = json!(2));
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    // The app component is byte-identical: only the compute component differs.
    install(&owner, "1.0.1", &both.app, Some(&job2)).await;
    let node = &c.nodes[0].as_ref().unwrap().node;

    let created = create(&owner, "1.0.1").await;
    assert_eq!(
        node.app(&created).await.unwrap().compute_bundle,
        Some(sha256_hex(&job2)),
        "created from the second release"
    );

    let app = create(&owner, "1.0.0").await;
    assert_eq!(
        node.app(&app).await.unwrap().compute_bundle,
        Some(sha256_hex(&job))
    );
    let up = owner
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.0.1" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    assert_eq!(
        node.app(&app).await.unwrap().compute_bundle,
        Some(sha256_hex(&job2)),
        "upgraded to the second release"
    );
}

async fn install_compute_only(
    owner: &Client,
    version: &str,
    compute: &[u8],
) -> Result<Value, Box<calimero_client::Error>> {
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    owner
        .packages()
        .upload(
            mpk_parts("com.test.job", version, None, Some(compute), "0.1.0", &key),
            Some(&home_org(owner).await),
        )
        .await
        .map(wire)
        .map_err(Box::new)
}

async fn create_compute_only(owner: &Client, version: &str) -> String {
    let org = home_org(owner).await;
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "job", "package": "com.test.job", "version": version, "org": org }),
        ))
        .await
        .map(wire)
        .unwrap();
    created["appId"].as_str().unwrap().to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_only_package_installs() {
    let (c, owner, _pk) = compute_cluster().await;
    let job = common::components("fixture-compute")
        .compute
        .clone()
        .unwrap();
    install_compute_only(&owner, "1.0.0", &job).await.unwrap();

    let job_hash = sha256_hex(&job);
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.sys(|s| {
        let release = &s.packages.records["com.test.job"].versions["1.0.0"];
        assert_eq!(release.components, Components::ComputeOnly);
        assert!(release.services.is_empty(), "{:?}", release.services);
        assert_eq!(release.compute[""], job_hash);
        assert!(
            s.packages.bundles[&job_hash]
                .package
                .as_ref()
                .unwrap()
                .compute
        );
    });

    let app = create_compute_only(&owner, "1.0.0").await;
    let record = node.app(&app).await.unwrap();
    assert_eq!(record.components, Components::ComputeOnly);
    assert_eq!(record.bundle, job_hash);
    assert_eq!(record.compute_bundle.as_deref(), Some(job_hash.as_str()));
    assert_eq!(node.bundle_wasm(&record.bundle).await.unwrap(), job);
}

#[allow(
    clippy::result_large_err,
    reason = "the client's own error, passed through for the test to read its code"
)]
async fn capabilities(
    owner: &Client,
    package: &str,
    query: &str,
) -> Result<Value, calimero_client::Error> {
    let path = format!("packages/{package}/1.0.0/capabilities{query}");
    owner
        .transport()
        .json(calimero_client::Request::new(reqwest::Method::GET, path))
        .await
}

/// A compute-only release's card carries the ABI of the component its app runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_only_releases_card_reports_its_compute_abi() {
    let (_c, owner, _pk) = compute_cluster().await;
    let job = common::components("fixture-compute")
        .compute
        .clone()
        .unwrap();
    install_compute_only(&owner, "1.0.0", &job).await.unwrap();

    let card = capabilities(&owner, "com.test.job", "").await.unwrap();
    assert_eq!(card["bundle"], sha256_hex(&job));
    assert_eq!(card["abi"], abi(&job));
}

/// A release's one service is the card's, named or not; `service` picks one
/// by name and an unknown name is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cards_service_is_the_sole_one_or_the_one_named() {
    let (_c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let _ = owner
        .packages()
        .upload(
            mpk_named_service("com.test.named", "1.0.0", &both.app, &job, &key),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap();

    let sole = capabilities(&owner, "com.test.named", "").await.unwrap();
    assert_eq!(sole["service"], "svc");
    assert_eq!(sole["bundle"], sha256_hex(&both.app));
    let named = capabilities(&owner, "com.test.named", "?service=svc")
        .await
        .unwrap();
    assert_eq!(named, sole);
    let e = capabilities(&owner, "com.test.named", "?service=nope")
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NO_SUCH_SERVICE"), "{e}");
    assert!(e.to_string().contains("has no service nope"), "{e}");
    let e = capabilities(
        &owner,
        "com.test.named",
        &format!("?service={}", "x".repeat(4096)),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("BAD_REQUEST"), "{e}");
    assert!(e.to_string().len() < 512, "the name is not echoed: {e}");
}

/// An older node would drop `components` and apply a compute-only release as an app's,
/// so such a release is installed only once every node runs this release.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_only_package_waits_until_every_node_runs_this_release() {
    let c = Cluster::start_with(3, |cfg| {
        cfg.allow_unsigned_bundles = false;
        cfg.release = if cfg.node_id == 3 { "0.9.0" } else { "1.0.0" }.into();
    })
    .await;
    let (owner, _pk) = signed_up(&c, 0, "owner").await;
    let job = common::components("fixture-compute")
        .compute
        .clone()
        .unwrap();
    let e = install_compute_only(&owner, "1.0.0", &job)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("CLUSTER_NOT_UPGRADED"), "{e}");
    let node = &c.nodes[0].as_ref().unwrap().node;
    assert!(node.sys(|s| !s.packages.records.contains_key("com.test.job")));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_only_package_with_no_compute_methods_is_refused() {
    let (_c, owner, _pk) = compute_cluster().await;
    let job = common::components("fixture-compute")
        .compute
        .clone()
        .unwrap();
    let none = patched(&job, |a| a["methods"] = json!({}));
    let e = install_compute_only(&owner, "1.0.0", &none)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NO_COMPUTE_METHODS"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_compute_only_app_answers_no_app_component_to_calls_and_views() {
    let (c, owner, _pk) = compute_cluster().await;
    let job = common::components("fixture-compute")
        .compute
        .clone()
        .unwrap();
    install_compute_only(&owner, "1.0.0", &job).await.unwrap();
    let app = create_compute_only(&owner, "1.0.0").await;
    // Creating answers once the group's empty init committed, so a pipeline can start at once.
    let initialized: Vec<_> = c
        .nodes
        .iter()
        .flatten()
        .filter_map(|r| r.node.hosted(&app))
        .filter(|g| g.read_local(|m, _| m.state.initialized))
        .collect();
    let group = initialized.first().expect("a replica applied the init");
    group.read_local(|m, _| {
        assert_eq!(
            m.state.component.head.compute_bundle,
            Some(sha256_hex(&job))
        );
        assert!(m.state.init_error.is_none());
    });

    let e = owner
        .apps()
        .call(&app, "digest", Some(json!({})), None, None, None)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NO_APP_COMPONENT"), "{e}");
    let e = owner
        .apps()
        .view(
            &app,
            "done",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("NO_APP_COMPONENT"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_package_installs_exactly_as_before() {
    let (c, owner, _pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    install(&owner, "1.0.0", &both.app, both.compute.as_deref()).await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    node.sys(|s| {
        let release = &s.packages.records["com.test.compute"].versions["1.0.0"];
        assert_eq!(release.components, Components::App);
        assert_eq!(release.services[""], sha256_hex(&both.app));
        // A record of an app release reads and writes as before: no new field.
        let stored = serde_json::to_value(release).unwrap();
        assert!(stored.get("components").is_none());
        assert!(stored.get("pipelines").is_none());
    });
    let app = create(&owner, "1.0.0").await;
    let record = node.app(&app).await.unwrap();
    assert_eq!(record.components, Components::App);
    assert!(serde_json::to_value(&record)
        .unwrap()
        .get("components")
        .is_none());
    let done = owner
        .apps()
        .view(
            &app,
            "done",
            Some(json!({})),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(done.result, json!("0"));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn switching_components_on_upgrade_is_refused() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let job2 = patched(&job, |a| a["build"] = json!(2));
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let org = home_org(&owner).await;
    let publish = |version: &str, wasm: Option<&[u8]>, compute: &[u8]| {
        owner.packages().upload(
            mpk_parts("com.test.job", version, wasm, Some(compute), "0.1.0", &key),
            Some(&org),
        )
    };
    let _ = publish("1.0.0", None, &job).await.unwrap();
    let _ = publish("1.1.0", None, &job2).await.unwrap();
    let _ = publish("2.0.0", Some(&both.app), &job).await.unwrap();
    let node = &c.nodes[0].as_ref().unwrap().node;

    // Compute-only to compute-only moves the directory record.
    let app = create_compute_only(&owner, "1.0.0").await;
    let up = owner
        .apps()
        .upgrade(&app, typed(json!({ "version": "1.1.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let record = node.app(&app).await.unwrap();
    assert_eq!(record.bundle, sha256_hex(&job2));
    assert_eq!(record.compute_bundle, Some(sha256_hex(&job2)));

    // Compute-only to a release with an app component is refused.
    let e = owner
        .apps()
        .upgrade(&app, typed(json!({ "version": "2.0.0" })), Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("COMPONENTS_CHANGED"), "{e}");
    assert_eq!(node.app(&app).await.unwrap().bundle, sha256_hex(&job2));

    // And the other way.
    let with_app = owner
        .apps()
        .create(typed(
            json!({ "name": "both", "package": "com.test.job", "version": "2.0.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let e = owner
        .apps()
        .upgrade(
            &with_app,
            typed(json!({ "version": "1.0.0" })),
            Some(&mut pk),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("COMPONENTS_CHANGED"), "{e}");
}

/// A run to a release that changes only the compute component of an app with both moves the app's
/// group too, so the next upgrade is judged on the code it runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_to_a_release_that_changes_only_compute_code_switches_the_apps_group() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let job2 = patched(&job, |a| a["build"] = json!(2));
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    install(&owner, "1.0.1", &both.app, Some(&job2)).await;
    let main3 = patched(&both.app, |a| a["build"] = json!(3));
    install(&owner, "1.0.2", &main3, Some(&job2)).await;
    let app = create(&owner, "1.0.0").await;
    let org = home_org(&owner).await;
    let to = typed(json!({ "package": "com.test.compute", "version": "1.0.1" }));
    let run = owner.orgs().upgrade(&org, to, Some(&mut pk)).await;
    let run = run.map(wire).unwrap();
    let run = common::finished_run(&owner, &org, run["runId"].as_str().unwrap()).await;
    assert!(common::run_apps(&run, "failed").is_empty(), "{run}");
    let node = &c.nodes[0].as_ref().unwrap().node;
    let recorded = node.app(&app).await.unwrap().compute_bundle;
    assert_eq!(recorded, Some(sha256_hex(&job2)));
    let to = typed(json!({ "version": "1.0.2" }));
    let up = owner.apps().upgrade(&app, to, Some(&mut pk)).await;
    assert_eq!(up.map(wire).unwrap()["status"], "ok");
}

/// The compute component of `app` as its record names it and as its group runs it, on node 0.
async fn compute_of(c: &Cluster, app: &str) -> (Option<String>, Option<String>) {
    let node = &c.nodes[0].as_ref().unwrap().node;
    let group = node.hosted(app).unwrap();
    let runs = group.read_local(|m, _| m.state.component.head.compute_bundle.clone());
    (node.app(app).await.unwrap().compute_bundle, runs)
}

/// The restore points of `app` the nodes hold.
fn restore_points(c: &Cluster, app: &str) -> std::collections::BTreeSet<std::path::PathBuf> {
    let nodes = c.nodes.iter().flatten();
    let dirs = nodes.map(|r| r.node.config.data_dir.join("restore-points").join(app));
    let files = dirs.filter_map(|d| std::fs::read_dir(d).ok()).flatten();
    files.map(|f| f.unwrap().path()).collect()
}

/// Undoes the upgrade of `app` to a release that changed only its compute component: the app's
/// record and its group are back on `was`.
async fn undone_to(c: &Cluster, owner: &Client, pk: &mut SoftAuthenticator, app: &str, was: &[u8]) {
    let undone = owner.apps().undo(app, None, None, Some(pk)).await;
    let undone = undone.map(wire).unwrap();
    assert_eq!(undone["restored"], true, "{undone}");
    let was = Some(sha256_hex(was));
    let both = || compute_of(c, app);
    settles(EVENTUALLY, "back on its code", (was.clone(), was), both).await;
}

/// An upgrade that changes only the compute component is undone on the app's group as in its
/// record, so the next release is judged on the code it runs. Sent again, it takes no other
/// restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_that_changes_only_compute_code_is_undone_on_the_apps_group_too() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let job2 = patched(&job, |a| a["build"] = json!(2));
    let main3 = patched(&both.app, |a| a["build"] = json!(3));
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    install(&owner, "1.0.1", &both.app, Some(&job2)).await;
    install(&owner, "1.0.2", &main3, Some(&job)).await;
    let app = create(&owner, "1.0.0").await;
    let to = |version: &str| typed(json!({ "version": version }));
    let _up = (owner.apps().upgrade(&app, to("1.0.1"), Some(&mut pk)).await).unwrap();
    let taken = restore_points(&c, &app);
    let _again = (owner.apps().upgrade(&app, to("1.0.1"), Some(&mut pk)).await).unwrap();
    assert_eq!(restore_points(&c, &app), taken, "sent again");
    undone_to(&c, &owner, &mut pk, &app, &job).await;
    let up = owner.apps().upgrade(&app, to("1.0.2"), Some(&mut pk)).await;
    assert_eq!(up.map(wire).unwrap()["status"], "ok");
}

/// ... and so is one that applied on its own.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_update_on_its_own_that_changes_only_compute_code_is_undone_on_the_apps_group_too() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let job2 = patched(&job, |a| a["build"] = json!(2));
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    let app = create(&owner, "1.0.0").await;
    let policy = typed(json!({ "autoApply": "noDestinations", "holdHours": 24 }));
    let set = owner
        .apps()
        .policy_set(&app, Some(Some(policy)), Some(&mut pk));
    let _set = set.await.unwrap();
    install(&owner, "1.0.1", &both.app, Some(&job2)).await;
    for r in c.nodes.iter().flatten() {
        r.node.advance_clock(25 * 3600 * 1000);
    }
    let new = Some(sha256_hex(&job2));
    let both = || compute_of(&c, &app);
    let wait = Duration::from_secs(60);
    settles(wait, "updated on its own", (new.clone(), new), both).await;
    let record = owner.apps().get(&app).await.map(wire).unwrap();
    assert_eq!(record["lastUpgrade"]["auto"], true, "{record}");
    undone_to(&c, &owner, &mut pk, &app, &job).await;
}

/// An upgrade that changed the compute component and kept no restore point file has no undo; one to
/// the same code, and one of a compute-only app, are undone without a file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_of_the_compute_component_without_a_restore_point_file_has_no_undo() {
    let (c, owner, mut pk) = compute_cluster().await;
    let both = common::components("fixture-compute");
    let job = both.compute.clone().unwrap();
    let job2 = patched(&job, |a| a["build"] = json!(2));
    install(&owner, "1.0.0", &both.app, Some(&job)).await;
    install(&owner, "1.0.1", &both.app, Some(&job)).await;
    install(&owner, "1.0.2", &both.app, Some(&job2)).await;
    install_compute_only(&owner, "1.0.0", &job).await.unwrap();
    install_compute_only(&owner, "1.0.1", &job2).await.unwrap();
    let app = create(&owner, "1.0.0").await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    for id in [&app, &create_compute_only(&owner, "1.0.0").await] {
        let to = typed(json!({ "version": "1.0.1" }));
        let _up = (owner.apps().upgrade(id, to, Some(&mut pk)).await).unwrap();
        let undone = owner.apps().undo(id, None, None, Some(&mut pk)).await;
        assert_eq!(undone.map(wire).unwrap()["restored"], true, "{id}");
        let compute = node.app(id).await.unwrap().compute_bundle;
        assert_eq!(compute, Some(sha256_hex(&job)), "{id}");
    }

    let recorded = common::upgrade_only_recorded(node, &app, "1.0.2", &mut pk);
    let _ok = node.sys_write(&recorded).await.unwrap();
    let view = owner.apps().undo_view(&app).await.map(wire).unwrap();
    assert_eq!(view["available"], false, "{view}");
    let code = "RESTORE_POINT_UNAVAILABLE";
    assert_eq!(view["reason"]["code"], code, "{view}");
    let e = owner.apps().undo(&app, None, None, Some(&mut pk)).await;
    let e = e.unwrap_err();
    assert_eq!(e.code(), Some(code), "{e}");
    assert!(e.to_string().contains("upgraded to another release"), "{e}");
    let compute = node.app(&app).await.unwrap().compute_bundle;
    assert_eq!(compute, Some(sha256_hex(&job2)), "nothing moved");
}

/// A release whose component imports a function the world no longer has is refused at upload
/// as a bad bundle that names the import.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_importing_a_removed_function_is_refused_at_upload_naming_it() {
    let (_c, owner, _pk) = compute_cluster().await;
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let wasm = common::guest("crates/app-engine-wasmtime/tests/guests/removed_publish");
    let e = owner
        .packages()
        .upload(
            mpk_parts(
                "com.test.removed",
                "1.0.0",
                Some(&wasm),
                None,
                "0.1.0",
                &key,
            ),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap_err();
    assert_eq!(code(&e), (400, "BAD_BUNDLE".to_owned()), "{e}");
    assert!(e.to_string().contains("calimero:app/runs@1.0.0"), "{e}");
}

/// The compute fixture's package shipping `recipes` (file name, YAML source), declared in the
/// signed manifest as `recipes`; `tamper` replaces the bytes of the first recipe after signing.
fn mpk_with_recipes(
    version: &str,
    recipes: &[(&str, &[u8])],
    tamper: Option<&str>,
    with_compute: bool,
) -> Vec<u8> {
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let job = common::components("fixture-compute")
        .compute
        .clone()
        .unwrap();
    let artifact = |path: &str, bytes: &[u8]| json!({ "path": path, "hash": sha256_hex(bytes), "size": bytes.len() });
    let mut manifest = json!({
        "version": "1.0",
        "package": "com.test.recipes",
        "appVersion": version,
        "signerId": calimero_bundle::derive_signer_id_did_key(key.verifying_key().as_bytes()),
        "minRuntimeVersion": "0.1.0",
        "recipes": recipes.iter().map(|(n, y)| artifact(n, y)).collect::<Vec<_>>(),
    });
    if with_compute {
        manifest["compute"] = artifact("compute.wasm", &job);
    }
    calimero_bundle::sign_manifest_json(&mut manifest, &key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    let mut entries = vec![("manifest.json", serde_json::to_vec(&manifest).unwrap())];
    if with_compute {
        entries.push(("compute.wasm", job));
    }
    for (i, (name, yaml)) in recipes.iter().enumerate() {
        let bytes = match (i, tamper) {
            (0, Some(other)) => other.as_bytes().to_vec(),
            _ => yaml.to_vec(),
        };
        entries.push((*name, bytes));
    }
    for (name, bytes) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

const RECIPE: &str = "name: digest-docs
steps:
  first: { module: com.test.not-installed@1.0.0, method: digest }
";

async fn release_recipes(owner: &Client, version: &str) -> (u16, Value) {
    let req = calimero_client::Request::new(
        reqwest::Method::GET,
        format!("packages/com.test.recipes/{version}/recipes"),
    );
    let resp = owner.transport().send(req).await.unwrap();
    let status = resp.status().as_u16();
    (status, resp.json().await.unwrap_or(Value::Null))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_with_recipes_installs_though_a_recipe_names_an_uninstalled_module() {
    let (_c, owner, _pk) = compute_cluster().await;
    let _installed = owner
        .packages()
        .upload(
            mpk_with_recipes(
                "1.0.0",
                &[("recipes/digest-docs.yaml", RECIPE.as_bytes())],
                None,
                true,
            ),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap();

    let (status, listed) = release_recipes(&owner, "1.0.0").await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["digest-docs"]["source"], RECIPE);
    assert_eq!(listed["digest-docs"]["hash"], sha256_hex(RECIPE.as_bytes()));
    let (status, _) = release_recipes(&owner, "9.9.9").await;
    assert_eq!(status, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_whose_recipe_differs_from_its_signed_hash_is_refused() {
    let (_c, owner, _pk) = compute_cluster().await;
    let e = owner
        .packages()
        .upload(
            mpk_with_recipes(
                "1.0.0",
                &[("recipes/digest-docs.yaml", RECIPE.as_bytes())],
                Some("name: swapped\n"),
                true,
            ),
            Some(&home_org(&owner).await),
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_PACKAGE"), "{e}");
    assert_eq!(release_recipes(&owner, "1.0.0").await.0, 404);
}

async fn upload_recipes(
    owner: &Client,
    recipes: &[(&str, &[u8])],
    with_compute: bool,
) -> Result<Value, Box<calimero_client::Error>> {
    owner
        .packages()
        .upload(
            mpk_with_recipes("1.0.0", recipes, None, with_compute),
            Some(&home_org(owner).await),
        )
        .await
        .map(wire)
        .map_err(Box::new)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_with_a_recipe_that_is_not_text_is_refused() {
    let (_c, owner, _pk) = compute_cluster().await;
    let e = upload_recipes(
        &owner,
        &[("recipes/bin.yaml", &[0xff, 0xfe, 0x00][..])],
        true,
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("BAD_PACKAGE"), "{e}");
    assert_eq!(release_recipes(&owner, "1.0.0").await.0, 404);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_of_only_recipes_is_refused() {
    let (_c, owner, _pk) = compute_cluster().await;
    let e = upload_recipes(&owner, &[("recipes/a.yaml", RECIPE.as_bytes())], false)
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("BAD_PACKAGE"), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_account_outside_the_releases_organization_does_not_see_its_recipes() {
    let (c, owner, _pk) = compute_cluster().await;
    let _installed = upload_recipes(&owner, &[("recipes/a.yaml", RECIPE.as_bytes())], true)
        .await
        .unwrap();
    assert_eq!(release_recipes(&owner, "1.0.0").await.0, 200);
    let (stranger, _spk) = signed_up(&c, 1, "stranger").await;
    let (status, _) = release_recipes(&stranger, "1.0.0").await;
    assert_eq!(status, 404);
}

/// The listing is written once, at install: a node that has lost the `.mpk` everywhere still
/// answers it, and a request does not fetch or verify the package again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn recipes_are_read_from_what_install_kept_not_from_the_package() {
    let (c, owner, _pk) = compute_cluster().await;
    let _installed = upload_recipes(&owner, &[("recipes/a.yaml", RECIPE.as_bytes())], true)
        .await
        .unwrap();
    let mpk = {
        let node = &c.nodes[0].as_ref().unwrap().node;
        node.sys(|s| {
            s.packages.records["com.test.recipes"].versions["1.0.0"]
                .mpk
                .clone()
        })
    };
    for n in c.nodes.iter().flatten() {
        let _ = n.node.engine.delete_blob(&mpk);
    }
    let (status, listed) = release_recipes(&owner, "1.0.0").await;
    assert_eq!(status, 200, "{listed}");
    assert_eq!(listed["a"]["source"], RECIPE);
}

/// The runtime (`Config::release`) of every node but node 4.
const NEW_RUNTIME: &str = "1.0.0";
/// Node 4's runtime: older than [`NEEDS_RUNTIME`].
const OLD_RUNTIME: &str = "0.9.0";
/// What release 1.1.0 of `com.test.runtime` declares as its `minRuntimeVersion`.
const NEEDS_RUNTIME: &str = "0.10.0";

/// Four nodes, node 4 on an older runtime than the rest. All four attest the
/// same mero-tee release, so release approvals let any of them hold an app:
/// only the runtime tells them apart. `com.test.runtime` 1.0.0 needs any
/// runtime, 1.1.0 needs [`NEEDS_RUNTIME`]; `owner` has two apps of 1.0.0, the
/// first on nodes 1-3 and the second on nodes 1, 2 and 4. Placement puts both
/// on the owner's organization's voters, so the operator moves each to its set
/// (`POST /ops/apps/{app}/replicas`).
async fn mixed_runtimes() -> (Cluster, Client, SoftAuthenticator, String, String) {
    let c = Cluster::start_with(4, |cfg| {
        cfg.allow_unsigned_bundles = false;
        cfg.tee_release = Some("1.0.0".into());
        cfg.release = if cfg.node_id == 4 {
            OLD_RUNTIME
        } else {
            NEW_RUNTIME
        }
        .into();
    })
    .await;
    let (owner, pk) = signed_up(&c, 0, "owner").await;
    let key = ed25519_dalek::SigningKey::from_bytes(&PUBLISHER);
    let kv = common::component("fixture-kv");
    for (version, wasm, needs) in [
        ("1.0.0", kv.clone(), "0.1.0"),
        (
            "1.1.0",
            patched(&kv, |a| a["build"] = json!(2)),
            NEEDS_RUNTIME,
        ),
    ] {
        let _installed = owner
            .packages()
            .upload(
                mpk_needing("com.test.runtime", version, &wasm, None, needs, &key),
                Some(&home_org(&owner).await),
            )
            .await
            .unwrap();
    }
    let node = &c.nodes[0].as_ref().unwrap().node;
    let mut apps = Vec::new();
    for name in ["on-new-nodes", "on-node-4"] {
        let created = owner
            .apps()
            .create(typed(
                json!({ "name": name, "package": "com.test.runtime", "version": "1.0.0" }),
            ))
            .await
            .map(wire)
            .unwrap();
        apps.push(created["appId"].as_str().unwrap().to_owned());
    }
    for (app, want) in apps.iter().zip([vec![1, 2, 3], vec![1, 2, 4]]) {
        // Sorted: these check which nodes hold each app, not the order, which
        // `placement::order_for_leader` rotates to spread the initial leader.
        if sorted(node.app(app).await.unwrap().replicas) != want {
            // A move is the app group's leader's to make.
            let leader = crate::harness::poll::found(EVENTUALLY, "the app has a leader", || {
                c.app_leader(app)
            })
            .await;
            let ops = c.client(leader);
            ops.use_api_key("ops-secret").await;
            let _moved = common::ops_signed(
                &ops,
                &format!("ops/apps/{app}/replicas"),
                json!({ "replicas": want }),
            )
            .await
            .unwrap();
        }
        // The move is answered by the app's leader; node 1 applies its last write after.
        settles(EVENTUALLY, "node 1 sees the move", want, || async {
            sorted(node.app(app).await.unwrap().replicas)
        })
        .await;
    }
    let second = apps.pop().unwrap();
    let first = apps.pop().unwrap();
    (c, owner, pk, first, second)
}

/// `app`'s entry in its owner's report: its organization's (`GET
/// /orgs/{org}/apps`; made without naming one, it is in the owner's personal
/// organization), else the account's own (`GET /auth/apps`).
async fn reported(owner: &Client, app: &str) -> Value {
    let report = owner
        .auth()
        .account_apps(None, None)
        .await
        .map(wire)
        .unwrap();
    report["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["app"] == json!(app))
        .cloned()
        .unwrap_or_else(|| panic!("{app} not reported: {report}"))
}

/// A release whose `minRuntimeVersion` a replica's node falls short of is not
/// one its app can move to: the upgrade is refused `409 RUNTIME_TOO_OLD`
/// naming the node, before anything runs, and the report says so ahead of it:
/// the newest release the app can reach, and why the latest is not it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_upgrade_needing_a_newer_runtime_than_a_replica_has_is_refused_and_reported() {
    let (c, owner, mut pk, on_new, on_old) = mixed_runtimes().await;
    let node = &c.nodes[0].as_ref().unwrap().node;

    let a = reported(&owner, &on_old).await;
    assert_eq!(a["availableVersions"], json!(["1.1.0"]), "{a}");
    assert_eq!(a["latestReachable"], Value::Null, "{a}");
    assert_eq!(a["latestBlocked"]["version"], json!("1.1.0"), "{a}");
    assert_eq!(a["latestBlocked"]["reason"], json!("runtime"), "{a}");
    assert_eq!(
        a["latestBlocked"]["minRuntimeVersion"],
        json!(NEEDS_RUNTIME),
        "{a}"
    );
    assert_eq!(
        a["latestBlocked"]["nodes"],
        json!([{ "node": 4, "runtime": OLD_RUNTIME }]),
        "{a}"
    );
    let a = reported(&owner, &on_new).await;
    assert_eq!(a["latestReachable"], json!("1.1.0"), "{a}");
    assert!(a.get("latestBlocked").is_none(), "{a}");

    let before = node.app(&on_old).await.unwrap().bundle;
    let e = owner
        .apps()
        .upgrade(&on_old, typed(json!({ "version": "1.1.0" })), Some(&mut pk))
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("RUNTIME_TOO_OLD"), "{e}");
    assert!(
        matches!(e, calimero_client::Error::Api { status: 409, .. }),
        "{e}"
    );
    let details = e.details().unwrap();
    assert_eq!(details["minRuntimeVersion"], json!(NEEDS_RUNTIME), "{e:?}");
    assert_eq!(
        details["nodes"],
        json!([{ "node": 4, "runtime": OLD_RUNTIME }]),
        "{e:?}"
    );
    assert_eq!(node.app(&on_old).await.unwrap().bundle, before);

    // The app whose replicas all run a new enough runtime upgrades.
    let up = owner
        .apps()
        .upgrade(&on_new, typed(json!({ "version": "1.1.0" })), Some(&mut pk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
}

/// ... also where the app gets such a replica while the upgrade waits for its restore point.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_moved_to_an_older_runtime_meanwhile_is_not_upgraded() {
    let (c, owner, mut pk, app, _on_old) = mixed_runtimes().await;
    let node = |i: usize| &c.nodes[i].as_ref().unwrap().node;
    let group = node(0).sys(|s| s.apps.records[&app].group);
    let before = node(0).app(&app).await.unwrap().bundle;
    let args = json!({ "key": "k", "value": "v" });
    let written = (owner.apps()).call(&app, "set", Some(args), None, None, None);
    let _written = written.await.unwrap();
    let dirs: Vec<_> = (0..4).map(|i| node(i).config.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_log::testing::hold_build(dir, group, BuildPoint::Read);
    }
    let body = typed(json!({ "version": "1.1.0" }));
    let apps = owner.apps();
    let moved = async {
        until(EVENTUALLY, "a snapshot build waits", || {
            (dirs.iter()).any(|dir| calimero_log::testing::build_waiting(dir, group))
        })
        .await;
        let ops = c.client(c.app_leader(&app).unwrap());
        ops.use_api_key("ops-secret").await;
        let path = format!("ops/apps/{app}/replicas");
        let _moved = common::ops_signed(&ops, &path, json!({ "replicas": [1, 2, 4] }))
            .await
            .unwrap();
        for dir in &dirs {
            calimero_log::testing::release_build(dir, group);
        }
    };
    let (up, ()) = tokio::join!(apps.upgrade(&app, body, Some(&mut pk)), moved);
    let e = up.unwrap_err();
    assert_eq!(e.code(), Some("RUNTIME_TOO_OLD"), "{e}");
    assert_eq!(node(0).app(&app).await.unwrap().bundle, before);
}

/// Placement never puts an app on a node whose runtime is below its release's
/// `minRuntimeVersion`, however lightly loaded, and the operator cannot move
/// one there either.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn placement_and_moves_keep_an_app_off_nodes_below_its_runtime() {
    let (c, owner, _pk, _on_new, _on_old) = mixed_runtimes().await;
    let node = &c.nodes[0].as_ref().unwrap().node;
    // Loads are now 2, 2, 1, 1: by load alone the next app would take node 4, and node 4 may be
    // one of the organization's voters, which placement prefers.
    let created = owner
        .apps()
        .create(typed(
            json!({ "name": "needs-new", "package": "com.test.runtime", "version": "1.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap();
    let app = created["appId"].as_str().unwrap().to_owned();
    assert_eq!(
        sorted(node.app(&app).await.unwrap().replicas),
        vec![1, 2, 3]
    );

    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let e = common::ops_signed(
        &ops,
        &format!("ops/apps/{app}/replicas"),
        json!({ "replicas": [1, 2, 4] }),
    )
    .await
    .unwrap_err();
    assert_eq!(e.code(), Some("RUNTIME_TOO_OLD"), "{e}");
    assert_eq!(
        e.details().unwrap()["nodes"],
        json!([{ "node": 4, "runtime": OLD_RUNTIME }]),
        "{e:?}"
    );
    assert_eq!(
        sorted(node.app(&app).await.unwrap().replicas),
        vec![1, 2, 3]
    );
}
