//! Bytes in xcalls: an app sends byte refs it holds to an app its release uses, which holds them
//! as its own once the delivery commits while the sender keeps its own. The receiver's method
//! opts in with `#[app::accepts_body]`, and a receiver that declares `bytes.egress` takes bytes
//! only from a sender that declares it too.

use super::*;

use crate::component_cluster::mpk_bound;
use crate::harness::poll::{found, until, EVENTUALLY};
use calimero_node::component::xcall::XcallFrom;
use calimero_node::component::CallBody;

const PEER_PACKAGE: &str = "com.test.xb-peer";
const SENDER_PACKAGE: &str = "com.test.xb-sender";
const LEN: usize = 100_000;

struct World {
    c: Cluster,
    alice: Client,
    sender: String,
    peer: String,
    /// In the sender's organization, which its release does not use.
    stranger: String,
    /// In another organization.
    outsider: String,
    /// A ref the sender holds.
    id: String,
    bytes: Vec<u8>,
}

fn declares(egress: bool) -> Option<calimero_bundle::BundleBytes> {
    egress.then_some(calimero_bundle::BundleBytes { egress: true })
}

fn id_of(v: &Value) -> String {
    v.as_str().expect("a ref").to_owned()
}

/// A sender whose release uses the peer, both from releases that declare `bytes.egress` as
/// asked, and an app of the sender's organization and one of another that it does not use.
async fn world(sender_declares: bool, peer_declares: bool) -> World {
    let c = Cluster::start_with(3, more_fuel).await;
    let (alice, _pk) = signed_up(&c, 0, "alice").await;
    let org = id_of(&wire(alice.orgs().create("alice org", None, None).await.unwrap())["orgId"]);
    let other = id_of(&wire(alice.orgs().create("other org", None, None).await.unwrap())["orgId"]);
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let uses = json!({
        "peer": { "package": PEER_PACKAGE, "range": "^0.1", "version": "0.1.0" },
    });
    for (package, uses, egress) in [
        (PEER_PACKAGE, Value::Null, peer_declares),
        (SENDER_PACKAGE, uses, sender_declares),
    ] {
        let mpk = mpk_bound(
            package,
            "0.1.0",
            &wasm,
            &key,
            &[],
            None,
            uses,
            declares(egress),
        );
        let _ok = alice.packages().upload(mpk, Some(&org)).await.unwrap();
    }
    let made = alice
        .apps()
        .create(typed(json!({
            "name": "sender", "org": org, "package": SENDER_PACKAGE, "version": "0.1.0",
        })))
        .await
        .map(wire)
        .unwrap();
    let raw = alice.packages().bundle_put(wasm).await.unwrap();
    let plain = |name: &str, org: &str| {
        let alice = &alice;
        let body = typed(json!({ "name": name, "org": org, "bundle": raw.hash }));
        async move { id_of(&alice.apps().create(body).await.map(wire).unwrap()["appId"]) }
    };
    let stranger = plain("stranger", &org).await;
    let outsider = plain("outsider", &other).await;
    let sender = id_of(&made["appId"]);
    let bytes = stream(LEN, 7);
    let put = alice
        .call_with_body(&sender, "putBody", &json!({}), None, bytes.clone())
        .await
        .unwrap();
    let w = World {
        c,
        alice,
        peer: id_of(&made["links"]["peer"]),
        sender,
        stranger,
        outsider,
        id: id_of(&put.result),
        bytes,
    };
    w.until_held(&w.sender, &w.id).await;
    w
}

impl World {
    fn node(&self, i: usize) -> &calimero_node::Node {
        &self.c.nodes[i].as_ref().unwrap().node
    }

    /// The record of file `id` that `app` holds on node `i`.
    fn record(&self, i: usize, app: &str, id: &str) -> Option<BlobRecord> {
        let raw = <[u8; 32]>::try_from(hex::decode(id).unwrap()).unwrap();
        let g = self.node(i).hosted(app)?;
        g.read_local(|m, _| m.state.component.blobs.records.get(&raw).cloned())
    }

    fn holds(&self, i: usize, app: &str, id: &str) -> bool {
        self.record(i, app, id).is_some_and(|r| r.file.is_some())
    }

    /// Waits until every node holds `id` as `app`'s.
    async fn until_held(&self, app: &str, id: &str) {
        until(EVENTUALLY, "the receiver holds the ref", || {
            (0..3).all(|i| self.holds(i, app, id))
        })
        .await;
    }

    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn send(
        &self,
        to: &str,
        method: &str,
        ids: &[String],
    ) -> Result<calimero_client::types::IntentResult, calimero_client::Error> {
        let args = json!({ "app": to, "method": method, "ids": ids });
        self.alice
            .apps()
            .call(&self.sender, "sendBytes", Some(args), None, None)
            .await
    }

    /// The reason the sender's outbox dead-lettered its first message.
    async fn dead_reason(&self) -> String {
        let node = self.node(self.c.app_leader(&self.sender).unwrap());
        let letters = found(EVENTUALLY, "a dead letter", || {
            let g = node.hosted(&self.sender)?;
            let dead = g.read_local(|m, _| m.dead_letters());
            (!dead.is_empty()).then_some(dead)
        })
        .await;
        letters[0].reason.clone()
    }

    /// The bytes of `app`'s view `streamParts` of `id`, as the owner reads them.
    async fn streamed(&self, app: &str, id: &str) -> Vec<u8> {
        let mut out = Vec::new();
        let _done = self
            .alice
            .view_stream_to(
                app,
                "streamParts",
                &json!({ "parts": [{ "id": id }] }),
                None,
                &mut out,
            )
            .await
            .unwrap();
        out
    }

    /// The file bytes the sender's organization is charged.
    async fn charged(&self) -> u64 {
        let org = id_of(&wire(self.alice.apps().get(&self.sender).await.unwrap())["org"]);
        used(&self.alice.auth().usage().await.map(wire).unwrap(), &org)
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_sends_a_ref_to_an_app_it_uses_and_the_receiver_holds_it_as_its_own() {
    let w = world(false, false).await;
    let before = w.charged().await;
    assert_eq!(before, LEN as u64, "only the sender holds the bytes");
    let sent = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    assert!(sent.result.is_null(), "{}", sent.result);
    w.until_held(&w.peer, &w.id).await;

    // The receiver names the sending app, and every node stores the bytes once.
    let record = w.record(0, &w.peer, &w.id).unwrap();
    assert_eq!(
        record.file.unwrap().uploader,
        Some(format!("app:{}", w.sender))
    );
    // Each holder is counted: the receiver is charged its own copy once.
    assert_eq!(w.charged().await, 2 * LEN as u64);

    // It streams to a member, and the sender dropping its own ref does not remove the receiver's.
    assert_eq!(w.streamed(&w.peer, &w.id).await, w.bytes);
    let forgot = json!({ "id": w.id });
    let _ok = w
        .alice
        .apps()
        .call(&w.sender, "forgetFile", Some(forgot), None, None)
        .await
        .unwrap();
    assert_eq!(w.streamed(&w.peer, &w.id).await, w.bytes);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_send_to_an_app_the_release_does_not_use_or_of_another_organization_is_refused() {
    let w = world(false, false).await;
    for (to, why) in [
        (
            &w.stranger,
            "the sending release's uses does not name the target",
        ),
        (&w.outsider, "the apps are not in the same organization"),
    ] {
        let e = w
            .send(to, "takeBytes", std::slice::from_ref(&w.id))
            .await
            .unwrap_err();
        let refused = format!("{:?}", e.details());
        assert!(
            refused.contains(calimero_app_host::XCALL_BYTES_REFUSED),
            "{refused}"
        );
        assert!(refused.contains(why), "{refused}");
        assert!(!w.holds(0, to, &w.id));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_ref_the_sender_does_not_hold_or_too_many_refs_cannot_be_sent() {
    let w = world(false, false).await;
    let nothing = vec!["ab".repeat(32)];
    let e = w.send(&w.peer, "takeBytes", &nothing).await.unwrap_err();
    assert!(format!("{:?}", e.details()).contains(calimero_app_host::NO_SUCH_FILE));
    let many: Vec<String> = (0..=calimero_app_host::MAX_XCALL_REFS)
        .map(|_| w.id.clone())
        .collect();
    let e = w.send(&w.peer, "takeBytes", &many).await.unwrap_err();
    assert!(format!("{:?}", e.details()).contains(calimero_app_host::XCALL_TOO_MANY_REFS));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_method_that_does_not_take_refs_refuses_the_delivery_and_the_receiver_holds_nothing() {
    let w = world(false, false).await;
    let _sent = w
        .send(&w.peer, "takePlain", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    let reason = w.dead_reason().await;
    assert!(reason.contains("NO_BODY_EXPECTED"), "{reason}");
    assert!(!w.holds(0, &w.peer, &w.id));
    assert_eq!(w.charged().await, LEN as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_method_that_fails_leaves_the_receiver_holding_nothing() {
    let w = world(false, false).await;
    let _sent = w
        .send(&w.peer, "takeAndFail", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    // The failed call is logged and answered, so the message is done and nothing is held.
    until(EVENTUALLY, "the delivery ran", || {
        w.c.applied_on(0, &w.peer) > 0
    })
    .await;
    assert!(!w.holds(0, &w.peer, &w.id));
    assert_eq!(w.charged().await, LEN as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_receiver_that_declares_egress_takes_bytes_only_from_a_sender_that_declares_it() {
    let w = world(false, true).await;
    let e = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap_err();
    let refused = format!("{:?}", e.details());
    assert!(refused.contains("bytes.egress"), "{refused}");
    assert!(!w.holds(0, &w.peer, &w.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn when_both_declare_egress_the_bytes_move_and_the_receivers_own_switch_governs_its_streams()
{
    let w = world(true, true).await;
    let _sent = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    w.until_held(&w.peer, &w.id).await;
    assert_eq!(w.streamed(&w.peer, &w.id).await, w.bytes);
    // The owner's switch is per app: the sender's is not the receiver's, and it starts off.
    let state = w
        .alice
        .apps()
        .bytes_egress_read(&w.peer)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(state["declared"], json!(true), "{state}");
    assert!(state["switch"].is_null(), "off by default: {state}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sender_that_declares_egress_may_send_to_a_receiver_that_does_not() {
    let w = world(true, false).await;
    let _sent = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    w.until_held(&w.peer, &w.id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_redelivered_send_is_counted_once_and_a_ref_the_receiver_holds_costs_nothing() {
    let w = world(false, false).await;
    let raw = <[u8; 32]>::try_from(hex::decode(&w.id).unwrap()).unwrap();
    let mark = w.record(0, &w.sender, &w.id).unwrap().mark(&raw).unwrap();
    let delivery = |seq| CallRequest {
        idempotency_key: Some(format!("node:xcall-{}-{seq}", w.sender)),
        xcall: Some(XcallFrom {
            source: w.sender.clone(),
            seq,
            budget: None,
        }),
        refs: vec![CallBody {
            mark: mark.clone(),
            uploader: format!("app:{}", w.sender),
        }],
        ..CallRequest::new(
            w.peer.clone(),
            "takeBytes".to_owned(),
            json!({}),
            Caller::App {
                app: w.sender.clone(),
            },
        )
    };
    let first = w.node(0).call_component(&delivery(1)).await.unwrap();
    w.until_held(&w.peer, &w.id).await;
    assert_eq!(w.charged().await, 2 * LEN as u64);
    // The same message again answers what was recorded and changes nothing.
    let again = w.node(0).call_component(&delivery(1)).await.unwrap();
    assert_eq!(again.index, first.index);
    assert_eq!(w.charged().await, 2 * LEN as u64);
    // Another message naming a ref the receiver holds already is delivered and costs nothing.
    let other = w.node(0).call_component(&delivery(2)).await.unwrap();
    assert!(other.index > first.index);
    assert_eq!(w.charged().await, 2 * LEN as u64);
    assert!(w.holds(0, &w.peer, &w.id));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_organization_at_its_quota_refuses_the_delivery_and_the_receiver_holds_nothing() {
    let w = world(false, false).await;
    let ops = w.c.client(1);
    ops.use_api_key("ops-secret").await;
    let quota = typed(json!({ "maxFileBytesPerOrg": LEN }));
    let _ok = ops
        .ops()
        .quotas_set(quota, Some(&common::operator_sign))
        .await
        .unwrap();
    let _sent = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    let reason = w.dead_reason().await;
    assert!(reason.to_lowercase().contains("quota"), "{reason}");
    assert!(!w.holds(0, &w.peer, &w.id));
    assert_eq!(w.charged().await, LEN as u64);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_delivery_whose_ref_names_another_uploader_or_comes_from_no_source_is_refused() {
    let w = world(false, false).await;
    let raw = <[u8; 32]>::try_from(hex::decode(&w.id).unwrap()).unwrap();
    let mark = w.record(0, &w.sender, &w.id).unwrap().mark(&raw).unwrap();
    let delivery = |uploader: &str, from: Option<XcallFrom>| CallRequest {
        xcall: from,
        refs: vec![CallBody {
            mark: mark.clone(),
            uploader: uploader.to_owned(),
        }],
        ..CallRequest::new(
            w.peer.clone(),
            "takeBytes".to_owned(),
            json!({}),
            Caller::App {
                app: w.sender.clone(),
            },
        )
    };
    let from = XcallFrom {
        source: w.sender.clone(),
        seq: 1,
        budget: None,
    };
    for req in [
        delivery("account:mallory", Some(from)),
        delivery(&format!("app:{}", w.sender), None),
    ] {
        let e = w.node(0).call_component(&req).await.unwrap_err();
        assert_eq!(e.code, "BAD_BODY", "{e}");
    }
    assert!(!w.holds(0, &w.peer, &w.id));
}
