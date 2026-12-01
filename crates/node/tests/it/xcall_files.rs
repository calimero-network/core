//! Files in xcalls ([Files in xcalls](https://calimero-network.github.io/core/protocol/xcall/#files-in-xcalls)):
//! an app sends one of its files to an app its release names in `uses`, and the target holds
//! it as its own once the delivery commits, on every replica, while the sender keeps its own.
//! An app its release does not name cannot be sent one.
//!
//! Builds the kv fixture `apps/fixture-kv` from this checkout.

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::Client;
use serde_json::{json, Value};

use crate::common;
use crate::component_cluster::{mpk_using, mpk_using_files};
use common::UploadBytes as _;
use common::{signed_up, typed, wire, Cluster};

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

/// `app`'s file named `name` as node `i`'s client reads it, strongly: `null` until it holds it.
async fn file(cl: &Client, app: &str, name: &str) -> Value {
    cl.apps()
        .view(
            app,
            "file",
            Some(json!({ "name": name })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result
}

/// A release that names the kv fixture under `peer` (created with each instance) sends it a
/// file: the peer holds it under the same name, with the same id, size and bytes, read on every
/// node, and the sender still holds its own. An app of the same organization that the release
/// does not name is refused at the send, and nothing reaches it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_sends_a_file_to_an_app_its_release_uses_and_no_other() {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let c = Cluster::start(3).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let wasm = common::component("fixture-kv");
    let uses = json!({
        "peer": { "package": "com.test.xf-peer", "range": "^0.1", "version": "0.1.0" },
    });
    for (package, u) in [
        ("com.test.xf-peer", Value::Null),
        ("com.test.xf-sender", uses),
    ] {
        let _ok = alice
            .packages()
            .upload(mpk_using(package, "0.1.0", &wasm, &publisher, &[], u), None)
            .await
            .unwrap();
    }
    let made = alice
        .apps()
        .create(typed(json!({
            "name": "sender", "package": "com.test.xf-sender", "version": "0.1.0",
        })))
        .await
        .map(wire)
        .unwrap();
    let sender = s(&made["appId"]);
    let peer = s(&made["links"]["peer"]);
    let raw = alice.packages().bundle_put(wasm).await.unwrap();
    let stranger = s(&alice
        .apps()
        .create(typed(json!({ "name": "stranger", "bundle": raw.hash })))
        .await
        .map(wire)
        .unwrap()["appId"]);

    let report = b"the quarterly report, sent along".repeat(1_000);
    let up = alice.upload_bytes(&sender, report.clone()).await.unwrap();
    let id = s(&up["id"]);
    let call = |app: String, method: &'static str, args: Value| {
        let alice = &alice;
        async move {
            alice
                .apps()
                .call(&app, method, Some(args), None, None)
                .await
        }
    };
    let _ok = call(
        sender.clone(),
        "attach",
        json!({ "name": "doc", "blob": id }),
    )
    .await
    .unwrap();

    // Not named by the release: refused at the send, and the stranger never holds it.
    let e = call(
        sender.clone(),
        "sendFile",
        json!({ "app": stranger, "name": "doc" }),
    )
    .await
    .unwrap_err();
    let refused = format!("{:?}", e.details());
    assert!(
        refused.contains(calimero_app_host::XCALL_FILES_REFUSED),
        "{refused}"
    );

    let _ok = call(
        sender.clone(),
        "sendFile",
        json!({ "app": peer, "name": "doc" }),
    )
    .await
    .unwrap();
    let mut held = Value::Null;
    for _ in 0..200 {
        held = file(&alice, &peer, "doc").await;
        if !held.is_null() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(held["id"], json!(id), "the peer holds the file: {held}");
    assert_eq!(held["size"], json!(report.len().to_string()));
    // Every replica records it as the peer's, and a majority store its bytes.
    let raw = <[u8; 32]>::try_from(hex::decode(&id).unwrap()).unwrap();
    let mut stored = 0;
    for i in 0..3 {
        let node = &c.nodes[i].as_ref().unwrap().node;
        let mut record = None;
        for _ in 0..100 {
            record = node.hosted(&peer).and_then(|g| {
                g.read_local(|m, _| m.state.component.blobs.records.get(&raw).cloned())
            });
            if record.is_some() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        let record = record.unwrap_or_else(|| panic!("node {i} records the peer's file"));
        if (record.file.segments.iter()).all(|h| node.engine.get_segment(h).unwrap().is_some()) {
            stored += 1;
        }
    }
    assert!(stored >= 2, "a majority store its bytes: {stored}");
    assert_eq!(alice.export_file(&peer, &id).await.unwrap(), report);
    assert_eq!(
        file(&alice, &sender, "doc").await["id"],
        json!(id),
        "the sender keeps its own"
    );
    assert!(file(&alice, &stranger, "doc").await.is_null());
}

/// Alice's cluster, with the peer package (declaring `peer_grants`) and the sender package
/// (naming the peer under `peer` in `uses` as `uses_peer` says, declaring no file grants)
/// installed, an instance of each, and a file of the sender's attached under `doc`.
struct Pair {
    _c: Cluster,
    alice: Client,
    pk: calimero_identity::testing::SoftAuthenticator,
    sender: String,
    peer: String,
    id: String,
}

async fn pair(tag: &str, peer_grants: &[calimero_bundle::FileGrants], uses_peer: Value) -> Pair {
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[23; 32]);
    let c = Cluster::start(3).await;
    let (alice, pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("alice org", None, None).await.unwrap();
    let wasm = common::component("fixture-kv");
    let peer_package = format!("com.test.{tag}-peer");
    let sender_package = format!("com.test.{tag}-sender");
    let mut peer_ref = uses_peer;
    peer_ref["package"] = json!(peer_package);
    for (package, grants, uses) in [
        (&peer_package, peer_grants, Value::Null),
        (
            &sender_package,
            &[][..],
            json!({ "peer": peer_ref.clone() }),
        ),
    ] {
        let mpk = mpk_using_files(package, "0.1.0", &wasm, &publisher, uses, grants);
        let _ok = alice.packages().upload(mpk, None).await.unwrap();
    }
    let create = |name: &str, package: &str| {
        typed(json!({ "name": name, "package": package, "version": "0.1.0" }))
    };
    let made = alice
        .apps()
        .create(create("sender", &sender_package))
        .await
        .map(wire)
        .unwrap();
    let sender = s(&made["appId"]);
    let peer = match made["links"]["peer"].as_str() {
        Some(linked) => linked.to_owned(),
        None => s(&alice
            .apps()
            .create(create("peer", &peer_package))
            .await
            .map(wire)
            .unwrap()["appId"]),
    };
    let up = alice
        .upload_bytes(&sender, b"sent along".repeat(500))
        .await
        .unwrap();
    let id = s(&up["id"]);
    let _ok = alice
        .apps()
        .call(
            &sender,
            "attach",
            Some(json!({ "name": "doc", "blob": id })),
            None,
            None,
        )
        .await
        .unwrap();
    Pair {
        _c: c,
        alice,
        pk,
        sender,
        peer,
        id,
    }
}

impl Pair {
    async fn send(&self) -> Result<(), String> {
        self.alice
            .apps()
            .call(
                &self.sender,
                "sendFile",
                Some(json!({ "app": self.peer, "name": "doc" })),
                None,
                None,
            )
            .await
            .map(|_| ())
            .map_err(|e| format!("{:?}", e.details()))
    }
}

/// A target whose release lets files out in a way the sender's does not (here, export grants
/// the sender never declared) is refused at the send: a file never gains a way out by moving.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_file_is_not_sent_to_an_app_that_lets_more_out_than_the_sender() {
    let p = pair(
        "xf-wider",
        &[calimero_bundle::FileGrants::Export],
        json!({ "range": "^0.1", "version": "0.1.0" }),
    )
    .await;
    let refused = p.send().await.unwrap_err();
    assert!(
        refused.contains(calimero_app_host::XCALL_FILES_REFUSED)
            && refused.contains("lets files out in a way the sender's does not"),
        "{refused}"
    );
    assert!(file(&p.alice, &p.peer, "doc").await.is_null());
    let _ = &p.id;
}

/// The rules are judged again at each delivery attempt, on the system as it stands then: a
/// target the owner detaches after the send never receives the file, and the message is
/// dead-lettered with the reason.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_target_detached_after_the_send_is_judged_again_at_delivery() {
    let mut p = pair(
        "xf-detach",
        &[],
        json!({ "range": "^0.1", "mode": "attach" }),
    )
    .await;
    let body: calimero_client::types::AppLinkRequest =
        serde_json::from_value(json!({ "app": p.peer })).unwrap();
    let _linked = p
        .alice
        .apps()
        .link(&p.sender, "peer", body, Some(&mut p.pk))
        .await
        .unwrap();

    calimero_node::testing::hold_xcalls(&p.sender, true);
    p.send().await.expect("attached: the send is admitted");
    let _gone = p
        .alice
        .apps()
        .unlink(&p.sender, "peer", Some(&mut p.pk))
        .await
        .unwrap();
    calimero_node::testing::hold_xcalls(&p.sender, false);

    let mut report = Value::Null;
    for _ in 0..400 {
        report = p.alice.apps().xcalls(&p.sender).await.map(wire).unwrap();
        if report["deadLetters"]
            .as_array()
            .is_some_and(|d| !d.is_empty())
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let dead = &report["deadLetters"][0];
    assert!(
        dead["reason"]
            .as_str()
            .is_some_and(|r| r.contains("does not name the target")),
        "{report}"
    );
    assert!(file(&p.alice, &p.peer, "doc").await.is_null());
    let _ = &p.id;
}
