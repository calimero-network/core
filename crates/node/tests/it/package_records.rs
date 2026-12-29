//! A package's releases have a size limit, and root still serves their guides.

use serde_json::json;

use calimero_node::system::SystemCmd;

use crate::harness::{append_routed, home_org, signed_up, typed, Cluster};

/// A signed release of `package` whose manifest carries a guide of `guide` bytes and `outbound`.
fn release(package: &str, version: &str, guide: usize, outbound: &[String]) -> Vec<u8> {
    use sha2::Digest;
    let key = ed25519_dalek::SigningKey::from_bytes(&crate::common::PUBLISHER);
    let wasm = crate::common::rooms();
    let mut manifest = json!({
        "version": "1.0", "package": package, "appVersion": version, "minRuntimeVersion": "0.1.0",
        "signerId": calimero_bundle::derive_signer_id_did_key(key.verifying_key().as_bytes()),
        "metadata": { "name": "Rooms", "guide": "g".repeat(guide), "tags": [] },
        "outbound": outbound,
        "wasm": { "path": "app.wasm", "size": wasm.len(),
                  "hash": hex::encode(sha2::Sha256::digest(&wasm)) },
    });
    calimero_bundle::sign_manifest_json(&mut manifest, &key).unwrap();
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// An organization is renamed after each of a package's releases. Root still serves their guides,
/// and a release past the size limit is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn organizations_change_while_a_package_has_many_releases() {
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let (publisher, _pk) = signed_up(&c, 1, "publisher").await;
    let org = home_org(&alice).await;
    for n in 0..4 {
        let mpk = release("com.test.rooms", &format!("1.0.{n}"), 300_000, &[]);
        let _installed = publisher.packages().upload(mpk, None).await.unwrap();
        let named = alice
            .orgs()
            .rename(&org, &format!("n{n}"), Some(&mut pk))
            .await;
        let _named = named.unwrap();
    }
    let shown = publisher
        .packages()
        .get("com.test.rooms", None, None)
        .await
        .unwrap();
    let shown = serde_json::to_value(shown).unwrap().to_string();
    assert!(shown.contains(&"g".repeat(300_000)));

    let prefixes: Vec<String> = (0..460)
        .map(|n| format!("https://a.example/{n}/{}", "p".repeat(2000)))
        .collect();
    let mpk = release("com.test.rooms", "1.0.9", 0, &prefixes);
    let refused = publisher.packages().upload(mpk, None).await.unwrap_err();
    assert!(
        matches!(&refused, calimero_client::Error::Api { status: 429, message, .. }
            if message.contains("releases of this package: uninstall one")),
        "{refused:?}"
    );
}

/// Two installs admitted at once make a package's record larger than one log entry: organizations
/// go without the newest state of that package only, and get it once a release is uninstalled.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_package_too_large_for_one_entry_is_left_out_alone() {
    const ROOMS: &str = "com.test.rooms";
    let c = Cluster::start_with(3, |cfg| cfg.allow_unsigned_bundles = false).await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let (publisher, _pk) = signed_up(&c, 1, "publisher").await;
    let org = home_org(&alice).await;
    let prefixes: Vec<String> = (0..300)
        .map(|n| format!("https://a.example/{n}/{}", "p".repeat(2000)))
        .collect();
    let mpk = release(ROOMS, "1.0.0", 0, &prefixes);
    let _installed = publisher.packages().upload(mpk, None).await.unwrap();
    let create = |package: &str, version: &str| {
        let app = json!({ "name": "rooms", "package": package, "version": version });
        publisher.apps().create(typed(app))
    };
    let _app = create(ROOMS, "1.0.0").await.unwrap();

    // The second install, as a node that judged it before the first applied logs it.
    let node = &c.nodes[0].as_ref().unwrap().node;
    let (signer_id, mut second) = node.sys(|s| {
        let p = &s.packages.records[ROOMS];
        (p.signer_id.clone(), p.versions["1.0.0"].clone())
    });
    second.version = "1.0.1".into();
    let install = SystemCmd::InstallPackage {
        package: ROOMS.into(),
        signer_id,
        release: second,
    };
    let _installed = append_routed(&c, &serde_json::to_value(install).unwrap())
        .await
        .unwrap();

    let small = release("com.test.small", "1.0.0", 0, &[]);
    let _installed = publisher.packages().upload(small, None).await.unwrap();
    for name in ["n1", "n2"] {
        let renamed = alice.orgs().rename(&org, name, Some(&mut pk)).await;
        let _renamed = renamed.unwrap();
    }
    let _app = create("com.test.small", "1.0.0").await.unwrap();
    let _app = create(ROOMS, "1.0.0").await.unwrap();
    let refused = create(ROOMS, "1.0.1").await.unwrap_err();
    println!("without the newest release: {refused:?}");
    assert!(matches!(
        refused,
        calimero_client::Error::Api { status: 400, .. }
    ));

    let _gone = publisher
        .packages()
        .version_uninstall(ROOMS, "1.0.0")
        .await
        .unwrap();
    let _app = create(ROOMS, "1.0.1").await.unwrap();
}
