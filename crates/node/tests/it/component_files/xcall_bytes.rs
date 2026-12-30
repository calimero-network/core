//! Bytes in xcalls: an app sends byte refs it holds to an app its release uses, which holds them
//! as its own once the delivery commits while the sender keeps its own. The receiver's method
//! opts in with `#[app::accepts_body]`, and a receiver that declares `bytes.egress` takes bytes
//! only from a sender that declares it too.

use super::*;

use crate::common::egress::{
    self, hold_mirrors, join, on_page_of, post, Lag, LaggingMove, BIG_LEN, BIG_PARTS,
};
use crate::component_cluster::{mpk_bound, mpk_bound_for};
use crate::harness::poll::{eventually, found, until, EVENTUALLY};
use calimero_client::transport::Request;
use calimero_client::types::TeamJoin;
use calimero_node::component::xcall::{XcallFrom, UNRESOLVED_REF};
use calimero_node::component::CallBody;
use reqwest::Method;

use std::collections::BTreeSet;

const PEER_PACKAGE: &str = "com.test.xb-peer";
const THIRD_PACKAGE: &str = "com.test.xb-third";
const SENDER_PACKAGE: &str = "com.test.xb-sender";
const LEN: usize = 100_000;
const JOB_NODE: u64 = 4;
/// The bytes the peer's `onMake` result method writes.
const MADE: &[u8] = b"made by the result method";

struct World {
    c: Cluster,
    alice: Client,
    alice_pk: tokio::sync::Mutex<SoftAuthenticator>,
    org: String,
    /// Another organization of alice's.
    other: String,
    /// A member of the organization, and an account outside it.
    bob: Client,
    carol: Client,
    sender: String,
    peer: String,
    /// Named by the peer's release.
    third: String,
    /// In the sender's organization, which its release does not use.
    stranger: String,
    /// In another organization.
    outsider: String,
    /// A ref the sender holds.
    id: String,
    bytes: Vec<u8>,
    /// The job node that serves the peer's runs, in a compute world.
    job: Option<common::JobNode>,
}

fn declares(egress: bool) -> Option<calimero_bundle::BundleBytes> {
    egress.then_some(calimero_bundle::BundleBytes { egress: true })
}

fn id_of(v: &Value) -> String {
    v.as_str().expect("a ref").to_owned()
}

/// The package `package` at `version` with the `uses` the sender and the peer name, from a
/// release that declares `bytes.egress` when asked.
fn release(package: &str, version: &str, uses: Value, egress: bool) -> Vec<u8> {
    let wasm = if egress {
        common::component("fixture-files")
    } else {
        common::component_without_public_views("fixture-files")
    };
    release_of(package, version, (&wasm, None), uses, egress)
}

/// [`release`] of the app `wasm`, with a compute component when it has one.
fn release_of(
    package: &str,
    version: &str,
    wasm: (&[u8], Option<&[u8]>),
    uses: Value,
    egress: bool,
) -> Vec<u8> {
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    mpk_bound(
        package,
        version,
        wasm,
        &key,
        &[],
        None,
        uses,
        (declares(egress), None),
    )
}

fn uses(package: &str) -> Value {
    json!({
        "peer": { "package": package, "range": "^0.1", "version": "0.1.0" },
        "solo": { "package": package, "range": "^0.1", "version": "0.1.0", "mode": "attach" },
    })
}

/// [`uses`] whose `peer` lists `takeBytes` to call as the person it serves.
fn uses_listing(package: &str) -> Value {
    let mut u = uses(package);
    u["peer"]["methods"] = json!(["takeBytes"]);
    u
}

/// A sender whose release uses the peer, whose release uses a third app, each from a release
/// that declares `bytes.egress` as asked (the third as the peer), and an app of the sender's
/// organization and one of another that it does not use. Every app is open to any account.
async fn world(sender_declares: bool, peer_declares: bool) -> World {
    world_with(sender_declares, peer_declares, more_fuel).await
}

async fn world_with(
    sender_declares: bool,
    peer_declares: bool,
    configure: impl Fn(&mut calimero_node::Config),
) -> World {
    build(sender_declares, peer_declares, false, false, configure).await
}

/// [`world`] whose sender's release lists `takeBytes` of the peer to call as the person.
async fn listing_world() -> World {
    build(false, false, false, true, more_fuel).await
}

/// [`world`] whose peer is the compute fixture, with a job node that serves its runs.
async fn compute_world() -> World {
    let mut w = build(true, true, true, false, more_fuel).await;
    let limits = calimero_node::node::ComputeLimits {
        poll: std::time::Duration::from_millis(200),
        ..calimero_node::node::ComputeLimits::default()
    };
    for n in w.c.nodes.iter().flatten() {
        n.node.set_compute_limits(limits);
    }
    let job = w.c.start_job_node(JOB_NODE, |_| {}).await;
    w.c.register_job_node(JOB_NODE, &job.url).await;
    w.job = Some(job);
    w
}

async fn build(
    sender_declares: bool,
    peer_declares: bool,
    compute_peer: bool,
    listing: bool,
    configure: impl Fn(&mut calimero_node::Config),
) -> World {
    let c = Cluster::start_with(3, configure).await;
    for cfg in &c.configs {
        calimero_node::testing::grants_inside(&cfg.data_dir, false);
    }
    let (alice, mut alice_pk) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let (carol, _carol_pk) = signed_up(&c, 2, "carol").await;
    let org = id_of(&wire(alice.orgs().create("alice org", None, None).await.unwrap())["orgId"]);
    let other = id_of(&wire(alice.orgs().create("other org", None, None).await.unwrap())["orgId"]);
    join(&alice, &mut alice_pk, &org, "member", &bob).await;
    let _s = bob.sign_in(&mut bob_pk).await;
    let third_uses = json!({
        "third": { "package": THIRD_PACKAGE, "range": "^0.1", "version": "0.1.0" },
    });
    for (package, uses, egress) in [
        (THIRD_PACKAGE, Value::Null, peer_declares),
        (PEER_PACKAGE, third_uses, peer_declares),
        (
            SENDER_PACKAGE,
            if listing {
                uses_listing(PEER_PACKAGE)
            } else {
                uses(PEER_PACKAGE)
            },
            sender_declares,
        ),
    ] {
        let mpk = if compute_peer && package == PEER_PACKAGE {
            let both = common::components("fixture-compute");
            let wasm = (&both.app[..], both.compute.as_deref());
            release_of(package, "0.1.0", wasm, uses, egress)
        } else {
            release(package, "0.1.0", uses, egress)
        };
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
    let wasm = common::component("fixture-files");
    let raw = alice.packages().bundle_put(wasm).await.unwrap();
    let plain = |name: &str, org: &str| {
        let alice = &alice;
        let body = typed(json!({ "name": name, "org": org, "bundle": raw.hash }));
        async move { id_of(&alice.apps().create(body).await.map(wire).unwrap()["appId"]) }
    };
    let stranger = plain("stranger", &org).await;
    let outsider = plain("outsider", &other).await;
    let sender = id_of(&made["appId"]);
    let peer = id_of(&made["links"]["peer"]);
    let peer_record = alice.apps().get(&peer).await.map(wire).unwrap();
    let third = id_of(&peer_record["links"]["third"]);
    for app in [&sender, &peer, &third] {
        let open = typed(json!([{ "kind": "anyone" }]));
        let _ok = alice.apps().access(app, open).await.unwrap();
    }
    let bytes = stream(LEN, 7);
    let put = alice
        .call_with_body(&sender, "putBody", &json!({}), None, bytes.clone())
        .await
        .unwrap();
    let w = World {
        c,
        alice,
        alice_pk: tokio::sync::Mutex::new(alice_pk),
        org,
        other,
        bob,
        carol,
        peer,
        third,
        sender,
        stranger,
        outsider,
        id: id_of(&put.result),
        bytes,
        job: None,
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
        self.record(i, app, id).is_some()
    }

    /// Delivers `id` to the peer as the sender's, naming `sources`, as message `seq` of the sender.
    async fn deliver_naming(&self, id: &str, sources: Vec<String>, seq: u64) {
        let _ok = self.try_deliver(id, sources, seq).await.unwrap();
    }

    async fn try_deliver(
        &self,
        id: &str,
        sources: Vec<String>,
        seq: u64,
    ) -> Result<calimero_node::component::Applied, calimero_node::error::ApiError> {
        let req = self.delivery(id, sources, seq);
        self.node(0).call_component(&req).await
    }

    fn delivery(&self, id: &str, sources: Vec<String>, seq: u64) -> CallRequest {
        let raw = <[u8; 32]>::try_from(hex::decode(id).unwrap()).unwrap();
        let mark = self
            .record(0, &self.sender, id)
            .unwrap()
            .mark(&raw)
            .unwrap();
        CallRequest {
            xcall: Some(XcallFrom {
                source: self.sender.clone(),
                seq,
                budget: None,
            }),
            refs: vec![CallBody {
                mark,
                uploader: format!("app:{}", self.sender),
                visitor: None,
                sources,
                known: false,
            }],
            ..CallRequest::new(
                self.peer.clone(),
                "takeBytes".to_owned(),
                json!({}),
                Caller::App {
                    app: self.sender.clone(),
                },
            )
        }
    }

    /// Waits until every replica of `app` holds `id` as its.
    async fn until_held(&self, app: &str, id: &str) {
        let replicas = (self.node(0)).sys(|s| s.apps.records[app].replicas.clone());
        until(EVENTUALLY, "the receiver holds the ref", || {
            (replicas.iter()).all(|r| self.holds(*r as usize - 1, app, id))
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
        self.send_from(&self.sender, to, method, ids).await
    }

    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn send_from(
        &self,
        from: &str,
        to: &str,
        method: &str,
        ids: &[String],
    ) -> Result<calimero_client::types::IntentResult, calimero_client::Error> {
        let args = json!({ "app": to, "method": method, "ids": ids });
        self.alice
            .apps()
            .call(from, "sendBytes", Some(args), None, None, None)
            .await
    }

    /// The sender sends `id` to `to` and every node holds it there.
    async fn hand_over(&self, to: &str, id: &str) {
        let _sent = self
            .send(to, "takeBytes", std::slice::from_ref(&id.to_owned()))
            .await
            .unwrap();
        self.until_held(to, id).await;
    }

    /// Why the sender's first undelivered xcall can never be delivered.
    async fn dead_letter(&self) -> String {
        let dead = eventually(EVENTUALLY, "the dead letter", || async {
            let x = self.alice.apps().xcalls(&self.sender, None, None).await;
            let x = x.map(wire).unwrap();
            x["items"][0]["reason"]
                .as_str()
                .map(ToOwned::to_owned)
                .ok_or(x)
        });
        dead.await
    }

    /// Turns the bytes egress switch of `app` on or off, as its owner.
    async fn egress(&self, app: &str, on: bool) {
        let mut pk = self.alice_pk.lock().await;
        let _logged = (self.alice.apps())
            .bytes_egress_set(app, on, Some(&mut *pk))
            .await
            .unwrap();
    }

    /// Moves `app` to `version` of `package`, a release that declares `bytes.egress`.
    async fn upgrade_declaring(&self, app: &str, package: &str, version: &str, uses: Value) {
        let mpk = release(package, version, uses, true);
        self.upgrade_to(app, version, mpk).await;
    }

    /// Moves `app` to `version`, the release `mpk` of its package.
    async fn upgrade_to(&self, app: &str, version: &str, mpk: Vec<u8>) {
        let org = id_of(&wire(self.alice.apps().get(app).await.unwrap())["org"]);
        let _ok = self.alice.packages().upload(mpk, Some(&org)).await.unwrap();
        let body = typed(json!({ "version": version }));
        let mut pk = self.alice_pk.lock().await;
        let up = (self.alice.apps())
            .upgrade(app, body, Some(&mut *pk))
            .await
            .map(wire)
            .unwrap();
        assert_eq!(up["status"], "ok", "{up}");
    }

    /// What `who` receives streaming `id` of `app` whole: a non-member's stream for carol.
    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn stream_by(
        &self,
        who: &Client,
        app: &str,
        id: &str,
    ) -> Result<Vec<u8>, calimero_client::Error> {
        let mut out = Vec::new();
        (who.view_stream_to(
            app,
            "streamParts",
            &json!({ "parts": [{ "id": id }] }),
            None,
            &mut out,
        ))
        .await
        .map(|_done| out)
    }

    /// Asserts the non-member's stream of `id` of `app` is refused as no such stream.
    async fn assert_carol_refused(&self, app: &str, id: &str) {
        let got = self.stream_by(&self.carol, app, id).await;
        let e = got.expect_err("a non-member's stream of bytes whose origin is closed");
        assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    }

    /// What anyone gets from the public view `publicParts` of `id` of `app`: status and body.
    async fn public_parts(&self, app: &str, id: &str) -> (u16, Vec<u8>) {
        let args = json!({ "parts": [{ "id": id }] }).to_string();
        let base = format!("{}apps/{app}/public/publicParts", self.c.urls[2]);
        let url = reqwest::Url::parse_with_params(&base, [("args", args)]).unwrap();
        let r = reqwest::Client::new().get(url).send().await.unwrap();
        (r.status().as_u16(), r.bytes().await.unwrap().to_vec())
    }

    /// What the view `readFile` of `app` answers for `id`, read as the owner.
    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn read(&self, app: &str, id: &str) -> Result<Value, calimero_client::Error> {
        let got = (self.alice.apps())
            .view(
                app,
                "readFile",
                Some(json!({ "id": id })),
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await;
        got.map(|v| v.result)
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
    assert_eq!(record.file.uploader, Some(format!("app:{}", w.sender)));
    // Each holder is counted: the receiver is charged its own copy once.
    assert_eq!(w.charged().await, 2 * LEN as u64);

    // It streams to a member, and the sender dropping its own ref does not remove the receiver's.
    assert_eq!(w.streamed(&w.peer, &w.id).await, w.bytes);
    let forgot = json!({ "id": w.id });
    let _ok = w
        .alice
        .apps()
        .call(&w.sender, "forgetFile", Some(forgot), None, None, None)
        .await
        .unwrap();
    assert_eq!(w.streamed(&w.peer, &w.id).await, w.bytes);
}

/// A send-with-bytes of a method the sender's release lists, without the person's grant, is refused at its
/// delivery: the receiver holds nothing on any node. Granted, it lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_send_the_person_has_not_granted_is_refused_and_lands_once_granted() {
    let w = listing_world().await;
    let _sent = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    let reason = w.dead_letter().await;
    assert!(reason.starts_with("DELEGATION_REQUIRED"), "{reason}");
    assert!((0..3).all(|i| !w.holds(i, &w.peer, &w.id)));

    let _granted = {
        let mut pk = w.alice_pk.lock().await;
        w.alice
            .apps()
            .delegate(&w.sender, &w.peer, Some(&mut *pk))
            .await
            .unwrap()
    };
    let _sent = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    w.until_held(&w.peer, &w.id).await;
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
            visitor: None,
            sources: vec![w.sender.clone()],
            known: false,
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

/// The delivery of the sender's file to the peer, as message `seq`, its bytes said to be on
/// `refs_on`.
fn delivery_on(w: &World, seq: u64, refs_on: Option<Vec<BTreeSet<u64>>>) -> CallRequest {
    let raw = <[u8; 32]>::try_from(hex::decode(&w.id).unwrap()).unwrap();
    let sent = (0..3).find_map(|i| w.record(i, &w.sender, &w.id));
    let mark = sent.unwrap().mark(&raw).unwrap();
    CallRequest {
        idempotency_key: Some(format!("node:xcall-{}-{seq}", w.sender)),
        xcall: Some(XcallFrom {
            source: w.sender.clone(),
            seq,
            budget: None,
        }),
        refs: vec![CallBody {
            mark,
            uploader: format!("app:{}", w.sender),
            visitor: None,
            sources: vec![w.sender.clone()],
            known: false,
        }],
        refs_on,
        ..CallRequest::new(
            w.peer.clone(),
            "takeBytes".to_owned(),
            json!({}),
            Caller::App {
                app: w.sender.clone(),
            },
        )
    }
}

/// The receiver's leader sends a delivered file to its replicas again unless the sender says that
/// the voters it has now took it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_delivered_file_needs_a_majority_of_the_receivers_voters() {
    let w = world(false, false).await;
    for i in 0..3 {
        w.node(i).set_peer_blobs(PeerBlobs::Refuse);
    }
    let voters = |of: &[u64]| Some(vec![of.iter().copied().collect::<BTreeSet<u64>>()]);
    for refs_on in [None, voters(&[1, 2]), voters(&[]), Some(Vec::new())] {
        let sent = delivery_on(&w, 1, refs_on.clone());
        let e = w.node(0).call_component(&sent).await.unwrap_err();
        assert_eq!(e.code, "FILES_UNAVAILABLE", "{refs_on:?}: {e}");
    }
    let sent = delivery_on(&w, 1, voters(&[1, 2, 3]));
    let taken = w.node(0).call_component(&sent).await.unwrap();
    assert_eq!(taken.result, json!("1"));
}

/// The receiver's voters change while its leader stores a delivered file for those of then.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_raise_while_a_delivered_file_is_stored_needs_a_majority_of_the_new_voters() {
    let w = world_with(false, false, alone).await;
    let at = found(EVENTUALLY, "the receiver has a leader", || {
        w.c.app_leader(&w.peer)
    })
    .await;
    let ops = w.c.client(at);
    ops.use_api_key("ops-secret").await;
    let peer = &w.peer;
    let place = |nodes: Vec<u64>| {
        let ops = ops.ops();
        async move {
            let _moved = ops
                .set_replicas(peer, nodes, Some(&common::operator_sign))
                .await
                .unwrap();
        }
    };
    let (reached, release) = w.node(at).hold_next_file_push();
    let sent = delivery_on(&w, 1, None);
    let runs = w.node(at).logged_runs();
    let raised = async {
        reached.notified().await;
        place(vec![1, 2, 3]).await;
        for i in (0..3).filter(|i| *i != at) {
            w.node(i).set_peer_blobs(PeerBlobs::Refuse);
        }
        release.notify_one();
    };
    let (called, ()) = tokio::join!(w.node(at).call_component(&sent), raised);
    assert_eq!(called.unwrap_err().code, "FILES_UNAVAILABLE");
    assert!(w.record(at, &w.peer, &w.id).is_none(), "it was logged");
    assert_eq!(w.node(at).logged_runs(), runs, "the app ran");
}

/// A delivery names the voters that took its files, so its receiver sends them to none again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_delivered_file_is_sent_to_each_replica_once() {
    let w = world(false, false).await;
    let raw = <[u8; 32]>::try_from(hex::decode(&w.id).unwrap()).unwrap();
    let segments = (w.record(0, &w.sender, &w.id).unwrap().mark(&raw).unwrap()).segments;
    let puts = || (0..3).map(|i| w.node(i).blob_puts_seen()).sum::<u64>();
    let before = puts();
    let _sent = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap();
    w.until_held(&w.peer, &w.id).await;
    assert_eq!(puts() - before, 2 * segments.len() as u64);
}

/// One push for all files of a delivery: a slow replica costs them one wait, not one each.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_files_of_a_delivery_are_sent_again_in_one_push() {
    let w = world(false, false).await;
    let put = (w.alice)
        .call_with_body(&w.sender, "putBody", &json!({}), None, stream(LEN, 8))
        .await
        .unwrap();
    let second = id_of(&put.result);
    w.until_held(&w.sender, &second).await;
    let mut sent = delivery_on(&w, 1, None);
    sent.refs
        .extend(w.delivery(&second, vec![w.sender.clone()], 1).refs);
    let pushes = || (0..3).map(|i| w.node(i).file_pushes()).sum::<u64>();
    let before = pushes();
    let _taken = w.node(0).call_component(&sent).await.unwrap();
    assert_eq!(pushes() - before, 1);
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
    let ok = (format!("app:{}", w.sender), vec![w.sender.clone()], false);
    let delivery = |(uploader, sources, known): (String, Vec<String>, bool), from| CallRequest {
        xcall: from,
        refs: vec![CallBody {
            mark: mark.clone(),
            uploader,
            visitor: None,
            sources,
            known,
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
    let other = vec![w.peer.clone()];
    let twice = vec![w.sender.clone(), w.sender.clone()];
    let unsorted = vec![
        w.sender.clone().max(w.peer.clone()),
        w.sender.clone().min(w.peer.clone()),
    ];
    let mut crowd: Vec<String> = (0..=calimero_node::component::blobs::MAX_REF_SOURCES)
        .map(|n| format!("app{n:03}"))
        .collect();
    crowd.push(w.sender.clone());
    crowd.sort();
    for req in [
        delivery((ok.0.clone(), crowd, false), Some(from.clone())),
        delivery(
            ("account:mallory".into(), ok.1.clone(), false),
            Some(from.clone()),
        ),
        delivery(ok.clone(), None),
        delivery((ok.0.clone(), Vec::new(), false), Some(from.clone())),
        delivery((ok.0.clone(), other, false), Some(from.clone())),
        delivery((ok.0.clone(), twice, false), Some(from.clone())),
        delivery((ok.0.clone(), unsorted, false), Some(from.clone())),
        delivery((ok.0.clone(), ok.1.clone(), true), Some(from)),
    ] {
        let e = w.node(0).call_component(&req).await.unwrap_err();
        assert_eq!(e.code, "BAD_BODY", "{e}");
    }
    assert!(!w.holds(0, &w.peer, &w.id));
}

/// A delivery whose bytes no replica holds, as one that reached the app after it moved from the
/// nodes the sender put them on, is `503` for the sender to put them again, not a file nobody has;
/// one another replica holds is fetched from it. Sent again once the app has the file, it needs no bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_delivery_commits_only_where_its_bytes_are() {
    let w = world(false, false).await;
    let leader = w.c.app_leader(&w.peer).unwrap();
    let raw = <[u8; 32]>::try_from(hex::decode(&w.id).unwrap()).unwrap();
    let mark = w.record(0, &w.sender, &w.id).unwrap().mark(&raw).unwrap();
    let hash = &mark.segments[0];
    let held = (0..3).find_map(|i| w.node(i).engine.get_segment(hash).unwrap());
    let bytes = held.expect("a node that holds the segment");
    let drop_everywhere = || w.c.forget_segments(std::slice::from_ref(hash));
    let deliver = || w.try_deliver(&w.id, vec![w.sender.clone()], 1);
    drop_everywhere();
    let e = deliver().await.unwrap_err();
    assert_eq!(
        (e.status, e.code.as_str()),
        (503, "FILES_UNAVAILABLE"),
        "{e}"
    );
    assert!((0..3).all(|i| !w.holds(i, &w.peer, &w.id)));

    w.c.keep_segments();
    let other = w.node((leader + 1) % 3);
    other.engine.put_segment(hash, &bytes).unwrap();
    let _ok = deliver().await.unwrap();
    assert!(w.holds(leader, &w.peer, &w.id));
    assert!(w.node(leader).engine.has_segment(hash).unwrap());

    drop_everywhere();
    let _again = deliver().await.unwrap();
}

/// A delivery refused for what it names copies none of its bytes to the leader.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_delivery_brings_no_bytes() {
    let w = world(false, false).await;
    let leader = w.c.app_leader(&w.peer).unwrap();
    let ok = w.delivery(&w.id, vec![w.sender.clone()], 1);
    let hash = ok.refs[0].mark.segments[0].clone();
    let mut misnamed = ok.clone();
    misnamed.refs[0].uploader = "account:mallory".into();

    // A late push of the upload and the fetch its entry starts may each bring the segment once.
    let mut brought = 0;
    for _ in 0..3 {
        w.node(leader).engine.delete_segment(&hash).unwrap();
        let e = w.node(0).call_component(&misnamed).await.unwrap_err();
        assert_eq!(e.code, "BAD_BODY", "{e}");
        if !w.node(leader).engine.has_segment(&hash).unwrap() {
            break;
        }
        brought += 1;
    }
    assert!(brought < 3, "each refused delivery brought the bytes");

    let _ok = w.node(0).call_component(&ok).await.unwrap();
    assert!(w.node(leader).engine.has_segment(&hash).unwrap());
}

/// A non-member streams a received ref only while egress is open for the app that sent it as
/// well as for the holder, on a stream and on a public view.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_received_ref_leaves_to_a_non_member_only_while_its_origin_has_egress_open_too() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    w.assert_carol_refused(&peer, &id).await;
    assert_eq!(w.public_parts(&peer, &id).await.0, 404);

    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);
    assert_eq!(w.public_parts(&peer, &id).await, (200, w.bytes.clone()));

    w.egress(&sender, false).await;
    w.assert_carol_refused(&peer, &id).await;
    assert_eq!(w.public_parts(&peer, &id).await.0, 404);
}

/// A non-member the grants admit is inside: it streams a received ref with no switch on the
/// holder, only while the app it came from has egress open; a member streams it whatever.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_inside_non_member_streams_a_received_ref_only_while_its_origin_has_egress_open() {
    let w = world(true, true).await;
    for cfg in &w.c.configs {
        calimero_node::testing::grants_inside(&cfg.data_dir, true);
    }
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.assert_carol_refused(&peer, &id).await;
    assert_eq!(
        w.stream_by(&w.bob, &peer, &id).await.unwrap(),
        w.bytes,
        "a member"
    );

    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);

    w.egress(&sender, false).await;
    w.assert_carol_refused(&peer, &id).await;
    assert_eq!(
        w.stream_by(&w.bob, &peer, &id).await.unwrap(),
        w.bytes,
        "a member"
    );
}

/// A non-member's call that read a received ref is not answered when the app it came from
/// closes after the run, though the holder stays open.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_call_of_a_received_ref_is_withheld_when_its_origin_closes_after_its_run() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    w.egress(&sender, true).await;
    let hold = |on| {
        for cfg in &w.c.configs {
            calimero_node::testing::hold_call_answers(&cfg.data_dir, on);
        }
    };
    hold(true);
    let args = Some(json!({ "id": id }));
    let call = w
        .carol
        .apps()
        .call(&peer, "touchFile", args, None, None, None);
    let close_after_the_run = async {
        let parked = || {
            (w.c.configs.iter())
                .any(|c| calimero_node::testing::parked_call_answers(&c.data_dir) > 0)
        };
        until(EVENTUALLY, "the call's answer is parked", parked).await;
        w.egress(&sender, false).await;
        hold(false);
    };
    let (got, ()) = tokio::join!(call, close_after_the_run);
    let e = got.expect_err("the origin closed after the run");
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
}

/// Turning the origin's switch off cuts a non-member's running stream of a received ref.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn turning_the_origin_off_cuts_a_running_non_member_stream_of_a_received_ref() {
    let w = world(true, true).await;
    let (sender, peer) = (w.sender.clone(), w.peer.clone());
    let body: Vec<u8> = (0..BIG_LEN).map(|n| (n % 253) as u8).collect();
    let put = w
        .alice
        .call_with_body(&sender, "putBody", &json!({}), None, body)
        .await
        .unwrap();
    let big = id_of(&put.result);
    w.until_held(&sender, &big).await;
    w.hand_over(&peer, &big).await;
    w.egress(&peer, true).await;
    w.egress(&sender, true).await;

    let parts = vec![json!({ "id": big }); BIG_PARTS];
    let req = calimero_client::Request::new(reqwest::Method::POST, format!("apps/{peer}/views"))
        .json(json!({ "method": "streamParts", "args": { "parts": parts } }));
    let mut open = w.carol.transport().send(req).await.unwrap();
    let first = open.chunk().await.unwrap().unwrap();
    w.egress(&sender, false).await;
    let (mut rest, mut whole) = (0, false);
    loop {
        match open.chunk().await {
            Ok(Some(chunk)) => rest += chunk.len(),
            Ok(None) => {
                whole = true;
                break;
            }
            Err(_) => break,
        }
    }
    assert!(!whole, "the stream ended whole");
    assert!(
        first.len() + rest < BIG_PARTS * BIG_LEN,
        "{}",
        first.len() + rest
    );
}

/// A receiver that declared nothing when it received the refs, then upgrades to a release that
/// declares egress and has its owner switch it on, still lets the refs leave only once the
/// sender declares and switches on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn refs_a_receiver_held_before_it_declared_egress_do_not_leave_until_their_origin_does() {
    let w = world(false, false).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    let third_uses = json!({
        "third": { "package": THIRD_PACKAGE, "range": "^0.1", "version": "0.1.0" },
    });
    w.upgrade_declaring(&peer, PEER_PACKAGE, "0.1.1", third_uses)
        .await;
    w.egress(&peer, true).await;
    w.assert_carol_refused(&peer, &id).await;

    w.upgrade_declaring(&sender, SENDER_PACKAGE, "0.1.1", uses(PEER_PACKAGE))
        .await;
    w.assert_carol_refused(&peer, &id).await;
    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);
}

/// A member on the receiver's own page, or with a key held to its package, streams the
/// receiver's own files with no declaration check, but a received ref still needs egress open, switch included, at the app it came from;
/// off the page a member skips origins.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_on_the_receivers_own_page_streams_a_received_ref_only_once_its_origin_is_open() {
    let w = world_with(true, true, |cfg| {
        more_fuel(cfg);
        cfg.apps_domain = Some("localhost".into());
    })
    .await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    let own_bytes = stream(LEN, 9);
    let own = w.own(own_bytes.clone()).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(
        &w.alice,
        &mut *w.alice_pk.lock().await,
        &w.org,
        "member",
        &dave,
    )
    .await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let scope = json!({ "package": PEER_PACKAGE });
    let key = common::with_key(w.c.client(0), &dave, &mut dave_pk, scope).await;
    let page = on_page_of(&w.c, 0, &dave_pk, PEER_PACKAGE).await;
    for held in [&page, &key] {
        assert_eq!(
            w.stream_by(held, &peer, &own).await.unwrap(),
            own_bytes,
            "the receiver's own file, every switch off"
        );
        let e = w.stream_by(held, &peer, &id).await.unwrap_err();
        assert_eq!(e.code(), Some("NOT_FOUND"), "the origin's switch off: {e}");
    }
    assert_eq!(
        w.stream_by(&dave, &peer, &id).await.unwrap(),
        w.bytes,
        "off the page"
    );
    w.egress(&sender, true).await;
    for held in [&page, &key] {
        assert_eq!(w.stream_by(held, &peer, &id).await.unwrap(), w.bytes);
    }
}

/// An action a member on the receiver's own page starts is bound by the origins of a received
/// ref as the page is: its nested call is withheld when the origin closes after the run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_action_a_member_on_the_receivers_page_starts_is_withheld_when_a_received_refs_origin_closes(
) {
    let w = world_with(true, true, |cfg| {
        more_fuel(cfg);
        cfg.apps_domain = Some("localhost".into());
    })
    .await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    w.egress(&sender, true).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 0, "dave").await;
    join(
        &w.alice,
        &mut *w.alice_pk.lock().await,
        &w.org,
        "member",
        &dave,
    )
    .await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let page = on_page_of(&w.c, 0, &dave_pk, PEER_PACKAGE).await;
    let noted = || async {
        let strong = Some(ViewsRequestConsistency::Strong);
        let got = (w.alice.apps())
            .view(&peer, "lastNoted", None, strong, None)
            .await
            .unwrap();
        got.result.as_str().map(str::to_owned)
    };
    let start = |id: String| {
        let (page, peer) = (&page, &peer);
        async move {
            let args = json!({ "id": id, "method": "call" });
            let _ok = (page.apps())
                .call(peer, "startReadNoted", Some(args), None, None, None)
                .await
                .unwrap();
        }
    };
    let own_bytes = stream(LEN, 9);
    let own = w.own(own_bytes.clone()).await;
    start(own).await;
    let digest = sha256_hex(&own_bytes);
    let seen = eventually(EVENTUALLY, "the action runs", || async {
        noted().await.ok_or("not yet")
    })
    .await;
    assert_eq!(seen, digest, "the receiver's own file");

    let hold = |on| {
        for cfg in &w.c.configs {
            calimero_node::testing::hold_call_answers(&cfg.data_dir, on);
        }
    };
    hold(true);
    let parked = || {
        let n =
            |c: &calimero_node::Config| calimero_node::testing::parked_call_answers(&c.data_dir);
        w.c.configs.iter().map(n).sum::<u32>()
    };
    let close_after_the_run = async {
        // The starting call's answer and the nested call's.
        until(EVENTUALLY, "both answers are parked", || parked() >= 2).await;
        w.egress(&sender, false).await;
        hold(false);
    };
    tokio::join!(start(id), close_after_the_run);
    tokio::time::sleep(std::time::Duration::from_secs(5)).await;
    assert_eq!(
        noted().await,
        Some(digest),
        "the origin closed after the run"
    );
}

/// A guest taken off a unit parent's list is outside the child at once, before root's mirror of
/// the parent has it: the child's guest list is the parent's, read from the tenant.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_guest_removed_from_a_units_parent_is_outside_its_child_before_the_mirror_lands() {
    let w = world(true, true).await;
    for cfg in &w.c.configs {
        calimero_node::testing::grants_inside(&cfg.data_dir, true);
    }
    let (sender, peer) = (w.sender.clone(), w.peer.clone());
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let args = (
        SENDER_PACKAGE,
        "0.1.1",
        (&wasm[..], None),
        &key,
        &[][..],
        None,
        uses(PEER_PACKAGE),
        (declares(true), None),
    );
    let mpk = mpk_bound_for(args, Some(calimero_bundle::GuestPolicy::Allowed));
    w.upgrade_to(&sender, "0.1.1", mpk).await;
    let _ok = (w.alice.orgs())
        .settings(
            &w.org,
            Some(true),
            None,
            None,
            Some(&mut *w.alice_pk.lock().await),
        )
        .await
        .unwrap();
    let (gus, _pk) = signed_up(&w.c, 1, "gus").await;
    let gus_id = id_of(&wire(gus.auth().me().await.unwrap())["accountId"]);
    let listed = typed(json!([{ "kind": "account", "account": gus_id }]));
    let _ok = w.alice.apps().access(&sender, listed).await.unwrap();
    let _ok = w
        .alice
        .apps()
        .access(&peer, typed(json!([])))
        .await
        .unwrap();
    let own = w.own(stream(LEN, 9)).await;
    assert!(
        w.stream_by(&gus, &peer, &own).await.is_ok(),
        "listed on the parent"
    );

    hold_mirrors(&w.c, true);
    let _ok = w
        .alice
        .apps()
        .access(&sender, typed(json!([])))
        .await
        .unwrap();
    let got = w.stream_by(&gus, &peer, &own).await;
    hold_mirrors(&w.c, false);
    let e = got.expect_err("taken off the parent's list, mirror behind");
    assert!(e.to_string().contains("no such app"), "{e}");
}

/// Turning the origin's switch off ends an inside non-member's running stream of a received
/// ref, as it ends an outside caller's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn turning_the_origin_off_cuts_a_running_inside_stream_of_a_received_ref() {
    let w = world_with(true, true, |cfg| {
        more_fuel(cfg);
        calimero_node::testing::egress_starts_per_minute(&cfg.data_dir, 1);
    })
    .await;
    for cfg in &w.c.configs {
        calimero_node::testing::grants_inside(&cfg.data_dir, true);
    }
    let (sender, peer) = (w.sender.clone(), w.peer.clone());
    let body: Vec<u8> = (0..BIG_LEN).map(|n| (n % 253) as u8).collect();
    let put = (w.alice)
        .call_with_body(&sender, "putBody", &json!({}), None, body)
        .await
        .unwrap();
    let big = id_of(&put.result);
    w.until_held(&sender, &big).await;
    w.hand_over(&peer, &big).await;
    w.egress(&sender, true).await;
    for _ in 0..3 {
        assert!(w.stream_by(&w.carol, &peer, &big).await.is_ok(), "inside");
    }
    let rows = w
        .alice
        .apps()
        .bytes_egress_log(&peer, None, None)
        .await
        .unwrap()
        .items;
    assert!(rows.is_empty(), "an inside caller is not logged: {rows:?}");

    let parts = vec![json!({ "id": big }); BIG_PARTS];
    let req = calimero_client::Request::new(reqwest::Method::POST, format!("apps/{peer}/views"))
        .json(json!({ "method": "streamParts", "args": { "parts": parts } }));
    let mut open = w.carol.transport().send(req).await.unwrap();
    let first = open.chunk().await.unwrap().unwrap();
    w.egress(&sender, false).await;
    let (mut rest, mut whole) = (0, false);
    loop {
        match open.chunk().await {
            Ok(Some(chunk)) => rest += chunk.len(),
            Ok(None) => {
                whole = true;
                break;
            }
            Err(_) => break,
        }
    }
    assert!(!whole, "the stream ended whole");
    assert!(first.len() + rest < BIG_PARTS * BIG_LEN);
}

/// `bytes.open` of a received ref in a view follows the sender's switch as well as the holder's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_open_of_a_received_ref_follows_its_origin_s_switch() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    let off = |got: Result<Value, calimero_client::Error>| {
        let e = got.expect_err("the origin's egress is off");
        assert!(
            format!("{:?}", e.details()).contains(calimero_app_host::EGRESS_OFF),
            "{e}"
        );
    };
    off(w.read(&peer, &id).await);

    w.egress(&sender, true).await;
    let read = w.read(&peer, &id).await.unwrap();
    assert_eq!(read["sha256"], json!(sha256_hex(&w.bytes)), "{read}");

    w.egress(&sender, false).await;
    off(w.read(&peer, &id).await);
}

/// A ref forwarded from the receiver to a third app keeps following the app it came from first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_forwarded_ref_keeps_following_every_app_it_passed_through() {
    let w = world(true, true).await;
    let (sender, peer, third, id) = (
        w.sender.clone(),
        w.peer.clone(),
        w.third.clone(),
        w.id.clone(),
    );
    w.hand_over(&peer, &id).await;
    let ids = std::slice::from_ref(&id);
    let _fwd = w.send_from(&peer, &third, "takeBytes", ids).await.unwrap();
    w.until_held(&third, &id).await;
    w.egress(&third, true).await;
    w.egress(&peer, true).await;
    w.assert_carol_refused(&third, &id).await;

    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &third, &id).await.unwrap(), w.bytes);
    w.egress(&peer, false).await;
    w.assert_carol_refused(&third, &id).await;
    w.egress(&peer, true).await;
    w.egress(&sender, false).await;
    w.assert_carol_refused(&third, &id).await;
}

/// Members stream and export a received file whatever the switches say: that is not egress.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn members_stream_and_export_a_received_file_with_every_switch_off() {
    let w = world(true, true).await;
    let (peer, id) = (w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    assert_eq!(w.stream_by(&w.bob, &peer, &id).await.unwrap(), w.bytes);
    for who in [&w.alice, &w.bob] {
        let mut out = Vec::new();
        who.export_ref(&peer, &id, &mut out).await.unwrap();
        assert!(out == w.bytes, "a per-ref export");
    }
    let dir = tempfile::tempdir().unwrap();
    let mut pk = w.alice_pk.lock().await;
    let manifest = w
        .alice
        .export_app(
            &peer,
            dir.path(),
            Some(&mut *pk as &mut dyn calimero_client::Passkey),
        )
        .await
        .unwrap();
    assert!(manifest.refs.iter().any(|r| r.id == id), "{manifest:?}");
}

/// A deleted origin counts as off: the copy of an app attached to the sender (one that does not
/// go with it) never leaves to a non-member.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_received_ref_whose_origin_was_deleted_never_leaves_to_a_non_member() {
    let w = world(true, true).await;
    let (sender, id) = (w.sender.clone(), w.id.clone());
    let made = typed(json!({
        "name": "solo", "org": w.org, "package": PEER_PACKAGE, "version": "0.1.0",
    }));
    let solo = id_of(&wire(w.alice.apps().create(made).await.unwrap())["appId"]);
    let open = typed(json!([{ "kind": "anyone" }]));
    let _ok = w.alice.apps().access(&solo, open).await.unwrap();
    let body = typed(json!({ "app": solo }));
    let mut pk = w.alice_pk.lock().await;
    let _linked = (w.alice.apps())
        .link(&sender, "solo", body, Some(&mut *pk))
        .await
        .unwrap();
    drop(pk);
    w.hand_over(&solo, &id).await;
    w.egress(&solo, true).await;
    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &solo, &id).await.unwrap(), w.bytes);
    let _gone = w.alice.apps().delete(&sender).await.unwrap();
    assert_eq!(w.stream_by(&w.bob, &solo, &id).await.unwrap(), w.bytes);
    w.assert_carol_refused(&solo, &id).await;
}

/// Bytes the receiver made itself are its own whichever came first; bytes it only received are not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn identical_bytes_the_receiver_made_itself_are_its_own_in_either_order() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.egress(&peer, true).await;
    let upload = |bytes: Vec<u8>| async {
        let put = w
            .alice
            .call_with_body(&peer, "putBody", &json!({}), None, bytes)
            .await
            .unwrap();
        id_of(&put.result)
    };

    // Its own upload first, then the same bytes arrive: still its own.
    assert_eq!(upload(w.bytes.clone()).await, id);
    w.hand_over(&peer, &id).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);

    // Received first: held back while the origin's switch is off; its own upload frees it.
    let other = stream(LEN, 9);
    let put = (w.alice)
        .call_with_body(&sender, "putBody", &json!({}), None, other.clone())
        .await
        .unwrap();
    let second = id_of(&put.result);
    w.until_held(&sender, &second).await;
    w.hand_over(&peer, &second).await;
    w.assert_carol_refused(&peer, &second).await;
    assert_eq!(upload(other.clone()).await, second);
    assert_eq!(w.stream_by(&w.carol, &peer, &second).await.unwrap(), other);
}

/// A send accepted while the target's release declared nothing is refused at delivery once the
/// target's release declares egress and the sender's does not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_change_between_the_send_and_the_delivery_stops_the_delivery() {
    let w = world(false, false).await;
    let (peer, id) = (w.peer.clone(), w.id.clone());
    let group = w.node(0).hosted(&w.sender).unwrap().id();
    let dirs: Vec<_> = w.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_log::testing::hold_apply(dir, group);
    }
    let ids = std::slice::from_ref(&id);
    let sending = w.send(&peer, "takeBytes", ids);
    let steps = async {
        until(EVENTUALLY, "the send waits to be applied", || {
            dirs.iter()
                .any(|d| calimero_log::testing::apply_waiting(d, group))
        })
        .await;
        let third_uses = json!({
            "third": { "package": THIRD_PACKAGE, "range": "^0.1", "version": "0.1.0" },
        });
        w.upgrade_declaring(&peer, PEER_PACKAGE, "0.1.1", third_uses)
            .await;
        for dir in &dirs {
            calimero_log::testing::release_apply(dir, group);
        }
    };
    let (sent, ()) = tokio::join!(sending, steps);
    sent.unwrap();
    let reason = w.dead_reason().await;
    assert!(reason.contains("bytes.egress"), "{reason}");
    assert!(!w.holds(0, &peer, &id));
}

/// The sender dropping its file while the delivery waits does not stop the delivery.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sender_that_drops_its_file_before_the_delivery_does_not_stop_it() {
    let w = world(false, false).await;
    let (peer, id) = (w.peer.clone(), w.id.clone());
    let group = w.node(0).hosted(&peer).unwrap().id();
    let dirs: Vec<_> = w.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_log::testing::hold_apply(dir, group);
    }
    let _sent = w
        .send(&peer, "takeBytes", std::slice::from_ref(&id))
        .await
        .unwrap();
    let forgot = json!({ "id": id });
    let _ok = (w.alice.apps())
        .call(&w.sender, "forgetFile", Some(forgot), None, None, None)
        .await
        .unwrap();
    for dir in &dirs {
        calimero_log::testing::release_apply(dir, group);
    }
    w.until_held(&peer, &id).await;
    assert_eq!(w.stream_by(&w.alice, &peer, &id).await.unwrap(), w.bytes);
}

/// A file the sender no longer holds when the delivery runs is not sent: the message is
/// dead-lettered as unresolved and the receiver holds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_send_whose_file_is_gone_by_the_delivery_moves_no_bytes() {
    let w = world(false, false).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    let dirs: Vec<_> = w.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, true);
    }
    let _sent = w
        .send(&peer, "takeBytes", std::slice::from_ref(&id))
        .await
        .unwrap();
    let forgot = json!({ "id": id });
    let _ok = (w.alice.apps())
        .call(&sender, "forgetFile", Some(forgot), None, None, None)
        .await
        .unwrap();
    w.c.advance_all(PAST_HOUR_MS);
    let unkept = json!({ "len": "8", "seed": "123" });
    let _ok = (w.alice.apps())
        .call(&sender, "putUnkept", Some(unkept), None, None, None)
        .await
        .unwrap();
    until(EVENTUALLY, "the sender's file is collected", || {
        (0..3).all(|i| !w.holds(i, &sender, &id))
    })
    .await;
    for dir in &dirs {
        calimero_node::testing::pause_xcalls(dir, false);
    }
    assert_eq!(w.dead_reason().await, UNRESOLVED_REF);
    assert!((0..3).all(|i| !w.holds(i, &peer, &id)));
}

/// A ref named twice in one send is refused before anything is queued.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_ref_named_twice_in_one_send_is_refused() {
    let w = world(false, false).await;
    let twice = vec![w.id.clone(), w.id.clone()];
    let e = w.send(&w.peer, "takeBytes", &twice).await.unwrap_err();
    let why = format!("{:?}", e.details());
    assert!(
        why.contains(calimero_app_host::XCALL_DUPLICATE_REF),
        "{why}"
    );
    assert!(!w.holds(0, &w.peer, &w.id));
}

fn limited(blobs: usize, backlog: usize) -> impl Fn(&mut calimero_node::Config) {
    move |cfg| {
        more_fuel(cfg);
        calimero_node::testing::received_limits(&cfg.data_dir, blobs, backlog);
    }
}

/// A receiver holding as many blobs as it may refuses the next delivery that would add one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_receiver_at_its_blob_limit_refuses_the_next_delivery() {
    let w = world_with(false, false, limited(1, 100)).await;
    let (peer, id) = (w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    let put = (w.alice)
        .call_with_body(&w.sender, "putBody", &json!({}), None, stream(LEN, 9))
        .await
        .unwrap();
    let second = id_of(&put.result);
    w.until_held(&w.sender, &second).await;
    let _sent = w
        .send(&peer, "takeBytes", std::slice::from_ref(&second))
        .await
        .unwrap();
    let reason = w.dead_reason().await;
    assert!(reason.contains("QUOTA_EXCEEDED"), "{reason}");
    assert!(!w.holds(0, &peer, &second));
}

/// A sending app may leave only so many refs unreferenced in the receiver: the next delivery
/// from it is refused until the receiver references or collects them, and the receiver's own
/// uploads are not counted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_sender_cannot_fill_the_receiver_with_refs_it_never_references() {
    let w = world_with(false, false, limited(100, 1)).await;
    let (peer, id) = (w.peer.clone(), w.id.clone());
    let _sent = w
        .send(&peer, "dropBytes", std::slice::from_ref(&id))
        .await
        .unwrap();
    w.until_held(&peer, &id).await;
    let put = (w.alice)
        .call_with_body(&w.sender, "putBody", &json!({}), None, stream(LEN, 9))
        .await
        .unwrap();
    let second = id_of(&put.result);
    w.until_held(&w.sender, &second).await;

    let ids = std::slice::from_ref(&second);
    let _sent = w.send(&peer, "dropBytes", ids).await.unwrap();
    let reason = w.dead_reason().await;
    assert!(reason.contains("QUOTA_EXCEEDED"), "{reason}");
    assert!(!w.holds(0, &peer, &second));

    // The receiver's own uploads are untouched, and referencing the first ref frees the room.
    let own = (w.alice)
        .call_with_body(&peer, "putBody", &json!({}), None, stream(LEN, 11))
        .await;
    assert!(own.is_ok());
    let kept = json!({ "id": id });
    let _ok = (w.alice.apps())
        .call(&peer, "keepFile", Some(kept), None, None, None)
        .await
        .unwrap();
    let _sent = w.send(&peer, "dropBytes", ids).await.unwrap();
    w.until_held(&peer, &second).await;
}

/// One hour and a little of app time: past the idle time of a blob.
const PAST_HOUR_MS: i64 = 3_700_000;

/// The sender forgetting its file and the node collecting it keeps the segments the receiver
/// lists, on the nodes that host both apps; a file nobody else lists goes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn collecting_the_senders_file_keeps_the_segments_the_receiver_holds() {
    let w = world(false, false).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    let other = stream(LEN, 9);
    let put = (w.alice)
        .call_with_body(&sender, "putBody", &json!({}), None, other)
        .await
        .unwrap();
    let alone = id_of(&put.result);
    w.until_held(&sender, &alone).await;
    let segments = |file: &str| w.record(0, &sender, file).unwrap().file.segments;
    let (shared, own) = (segments(&id), segments(&alone));
    for file in [&id, &alone] {
        let forgot = json!({ "id": file });
        let _ok = (w.alice.apps())
            .call(&sender, "forgetFile", Some(forgot), None, None, None)
            .await
            .unwrap();
    }
    w.c.advance_all(PAST_HOUR_MS);
    let unkept = json!({ "len": "8", "seed": "123" });
    let _ok = (w.alice.apps())
        .call(&sender, "putUnkept", Some(unkept), None, None, None)
        .await
        .unwrap();
    let held = |hashes: &[String]| {
        (0..3).any(|i| (hashes.iter()).any(|h| w.node(i).engine.get_segment(h).unwrap().is_some()))
    };
    until(
        EVENTUALLY,
        "the sender's unshared file is collected",
        || {
            let now = std::time::Instant::now();
            for i in 0..3 {
                w.node(i).sweep_segments_at(now);
                let past =
                    now + calimero_node::node::SEGMENT_GRACE + std::time::Duration::from_secs(1);
                w.node(i).sweep_segments_at(past);
            }
            !held(&own)
        },
    )
    .await;
    assert!(!w.holds(0, &sender, &id), "the sender forgot it");
    assert!((0..3).all(|i| shared.iter().all(|h| w
        .node(i)
        .engine
        .get_segment(h)
        .unwrap()
        .is_some())));
    assert_eq!(w.stream_by(&w.alice, &peer, &id).await.unwrap(), w.bytes);
}

const RUN_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// What a compute world's peer does with files.
impl World {
    /// Runs the peer's `method` over `ids` and answers what its result method recorded.
    async fn run(&self, method: &str, ids: &[String]) -> Value {
        let args = json!({ "inputs": ids });
        let run = (self.alice.apps())
            .call(&self.peer, method, Some(args), None, None, None)
            .await
            .unwrap();
        let run = run.result.as_str().expect("a run id").to_owned();
        let text = crate::harness::poll::eventually(RUN_WAIT, "the run ends", || async {
            let got = (self.alice.apps())
                .view(
                    &self.peer,
                    "outcome",
                    Some(json!({ "run": run })),
                    Some(ViewsRequestConsistency::Strong),
                    None,
                )
                .await
                .unwrap();
            got.result.as_str().map(str::to_owned).ok_or(got.result)
        })
        .await;
        serde_json::from_str(&text).unwrap()
    }

    /// The apps the peer's file `id` was received from, on the app's leader.
    fn origins(&self, app: &str, id: &str) -> Vec<String> {
        let leader = self.c.app_leader(app).unwrap();
        self.record(leader, app, id).unwrap().file.sources
    }

    /// What `who` receives streaming the whole of `id` of `app` through `streamOne`.
    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn stream_one_by(
        &self,
        who: &Client,
        app: &str,
        id: &str,
    ) -> Result<Vec<u8>, calimero_client::Error> {
        let mut out = Vec::new();
        let args = json!({ "id": id });
        (who.view_stream_to(app, "streamOne", &args, None, &mut out))
            .await
            .map(|_done| out)
    }

    async fn assert_carol_refused_one(&self, app: &str, id: &str) {
        let got = self.stream_one_by(&self.carol, app, id).await;
        let e = got.expect_err("a non-member's stream of bytes whose origin is closed");
        assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    }

    /// A file the peer makes of `bytes` itself: a client's call body.
    async fn own(&self, bytes: Vec<u8>) -> String {
        let put = (self.alice)
            .call_with_body(&self.peer, "putBody", &json!({}), None, bytes)
            .await
            .unwrap();
        let id = id_of(&put.result);
        self.until_held(&self.peer, &id).await;
        id
    }

    /// Asserts `bytes.open` of `id` in the peer is closed, or serves its hash.
    async fn assert_read(&self, id: &str, open: Option<&[u8]>) {
        let got = self.read(&self.peer, id).await;
        match open {
            Some(bytes) => assert_eq!(got.unwrap(), json!(sha256_hex(bytes))),
            None => {
                let e = got.expect_err("the origin's egress is off");
                let seen = format!("{:?}", e.details());
                assert!(seen.contains(calimero_app_host::EGRESS_OFF), "{e}");
            }
        }
    }
}

/// A compute run in the receiver that copies a received file to an identical output adds no
/// file and clears no origin, and its result is withheld while the origin's egress is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_that_copies_a_received_file_keeps_its_origins_and_its_result_closed() {
    let w = compute_world().await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;

    let out = w.run("startCheck", std::slice::from_ref(&id)).await;
    assert_eq!(out["status"], "done", "{out}");
    assert_eq!(out["output"], json!(id), "identical bytes are one file");
    assert_eq!(out["reason"], "origins-closed", "{out}");
    assert!(out["result"].is_null(), "{out}");
    assert_eq!(w.origins(&peer, &id), std::slice::from_ref(&sender));
    w.assert_carol_refused_one(&peer, &id).await;
    w.assert_read(&id, None).await;

    w.egress(&sender, true).await;
    assert_eq!(
        w.stream_one_by(&w.carol, &peer, &id).await.unwrap(),
        w.bytes
    );
    let again = w.run("startCheck", std::slice::from_ref(&id)).await;
    assert!(again["reason"].is_null(), "{again}");
    assert!(again["result"].is_string(), "{again}");
}

/// A result method that makes a file whose record already names the most origins a file may,
/// with one more from the run, is denied: the run still ends, nothing it did is recorded.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_result_method_whose_file_would_pass_the_origin_cap_is_denied_and_the_run_ends() {
    let w = compute_world().await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    let put = (w.alice)
        .call_with_body(&sender, "putBody", &json!({}), None, MADE.to_vec())
        .await
        .unwrap();
    let made = id_of(&put.result);
    w.until_held(&sender, &made).await;
    w.hand_over(&peer, &made).await;
    w.hand_over(&peer, &id).await;
    let cap = calimero_node::component::blobs::MAX_REF_SOURCES;
    let mut crowd: Vec<String> = (1..cap).map(|n| format!("app{n:03}")).collect();
    crowd.push(sender.clone());
    crowd.sort();
    w.deliver_naming(&made, crowd, 100).await;
    w.deliver_naming(&id, vec![sender.clone(), "~extra".to_owned()], 101)
        .await;
    until(EVENTUALLY, "the records name their origins", || {
        w.origins(&peer, &made).len() == cap && w.origins(&peer, &id).len() == 2
    })
    .await;

    let dirs: Vec<_> = w.c.configs.iter().map(|c| c.data_dir.clone()).collect();
    let args = json!({ "inputs": [id] });
    let started = (w.alice.apps())
        .call(&peer, "startMake", Some(args), None, None, None)
        .await
        .unwrap();
    // After the start, which needs to see the input; the run takes longer than this to end.
    for dir in &dirs {
        calimero_node::testing::hide_files(dir, true);
    }
    let run = started.result.as_str().expect("a run id").to_owned();
    let group = w
        .node(w.c.app_leader(&peer).unwrap())
        .hosted(&peer)
        .unwrap();
    until(RUN_WAIT, "the run ends", || {
        let record = group.read_local(|m, _| m.run_record(&run));
        record.is_some_and(|r| !r.state.is_active())
    })
    .await;
    for dir in &dirs {
        calimero_node::testing::hide_files(dir, false);
    }

    let strong = Some(ViewsRequestConsistency::Strong);
    let view = |name: &str, args: Option<Value>| {
        let apps = w.alice.apps();
        let (peer, name, strong) = (peer.clone(), name.to_owned(), strong.clone());
        async move {
            apps.view(&peer, &name, args, strong, None)
                .await
                .unwrap()
                .result
        }
    };
    assert_eq!(
        view("done", None).await,
        json!("0"),
        "the result method ran"
    );
    let outcome = view("outcome", Some(json!({ "run": run }))).await;
    assert!(outcome.is_null(), "{outcome}");
    assert_eq!(w.origins(&peer, &made).len(), cap, "no origin was added");
}

/// A run that writes other bytes from a received file makes a file that carries the origins:
/// no stream to a non-member and no `bytes.open` until the origin's egress is on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_that_writes_other_bytes_from_a_received_file_makes_a_file_with_its_origins() {
    let w = compute_world().await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;

    let out = w.run("startAppend", std::slice::from_ref(&id)).await;
    let made = id_of(&out["output"]);
    let derived = [&w.bytes[..], b"!"].concat();
    assert_eq!(out["sha256"], json!(sha256_hex(&derived)), "{out}");
    assert_eq!(w.origins(&peer, &made), std::slice::from_ref(&sender));
    w.assert_carol_refused_one(&peer, &made).await;
    w.assert_read(&made, None).await;

    w.egress(&sender, true).await;
    assert_eq!(
        w.stream_one_by(&w.carol, &peer, &made).await.unwrap(),
        derived
    );
    w.assert_read(&made, Some(&derived)).await;
}

/// A run that opens one own file and one received file makes a file with the received origins;
/// a run that opens only own files makes one with none.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_run_over_an_own_file_and_a_received_one_inherits_only_the_received_origins() {
    let w = compute_world().await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    let mine = stream(LEN, 9);
    let own = w.own(mine.clone()).await;

    let both = w.run("startCheck", &[own.clone(), id.clone()]).await;
    let joined = id_of(&both["output"]);
    assert_eq!(w.origins(&peer, &joined), std::slice::from_ref(&sender));
    w.assert_carol_refused_one(&peer, &joined).await;

    let alone = w.run("startAppend", std::slice::from_ref(&own)).await;
    assert!(alone["reason"].is_null(), "{alone}");
    let made = id_of(&alone["output"]);
    assert!(w.origins(&peer, &made).is_empty());
    let derived = [&mine[..], b"!"].concat();
    assert_eq!(
        w.stream_one_by(&w.carol, &peer, &made).await.unwrap(),
        derived
    );
}

/// A stream whose parts mix the receiver's own file and a received one is refused to a
/// non-member while the origin is off, and a member gets it whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_mixing_an_own_file_and_a_received_one_follows_the_received_origin() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    let mine = stream(LEN, 5);
    let put = (w.alice)
        .call_with_body(&peer, "putBody", &json!({}), None, mine.clone())
        .await
        .unwrap();
    let own = id_of(&put.result);
    w.until_held(&peer, &own).await;
    let parts = json!({ "parts": [{ "id": own }, { "id": id }] });
    let e = w
        .stream_parts_by(&w.carol, &peer, &parts)
        .await
        .expect_err("one part's origin is closed");
    assert_eq!(e.code(), Some("NOT_FOUND"), "{e}");
    let whole = [&mine[..], &w.bytes[..]].concat();
    assert_eq!(
        w.stream_parts_by(&w.bob, &peer, &parts).await.unwrap(),
        whole,
        "a member is not egress"
    );

    w.egress(&sender, true).await;
    assert_eq!(
        w.stream_parts_by(&w.carol, &peer, &parts).await.unwrap(),
        whole
    );
}

/// `HEAD` of a public view of a received file answers no size while the origin's egress is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_head_of_a_public_view_of_a_received_file_follows_its_origin_s_switch() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    let head = |app: &str| {
        let args = json!({ "parts": [{ "id": id }] }).to_string();
        let base = format!("{}apps/{app}/public/publicParts", w.c.urls[2]);
        let url = reqwest::Url::parse_with_params(&base, [("args", args)]).unwrap();
        async move { reqwest::Client::new().head(url).send().await.unwrap() }
    };
    assert_eq!(head(&peer).await.status().as_u16(), 404);

    w.egress(&sender, true).await;
    let open = head(&peer).await;
    assert_eq!(open.status().as_u16(), 200);
    assert_eq!(
        open.headers()["content-length"].to_str().unwrap(),
        LEN.to_string()
    );
    w.egress(&sender, false).await;
    assert_eq!(head(&peer).await.status().as_u16(), 404);
}

/// The receiver moving to another organization keeps the origins gating its received files.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_receiver_that_moves_organization_still_follows_the_origins_of_what_it_holds() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);

    w.move_to_other_org(&peer).await;
    w.egress(&peer, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);
    w.egress(&sender, false).await;
    w.assert_carol_refused(&peer, &id).await;
    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);
}

/// A source that moved to another organization is closed until its owner switches it on again:
/// a switch set under the old organization no longer holds, whoever reads it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_source_that_moved_organization_is_closed_until_its_own_switch_is_set_again() {
    let w = world(true, true).await;
    let (sender, peer, id) = (w.sender.clone(), w.peer.clone(), w.id.clone());
    w.hand_over(&peer, &id).await;
    w.egress(&peer, true).await;
    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);

    w.move_to_other_org(&sender).await;
    w.assert_carol_refused(&peer, &id).await;
    w.egress(&sender, true).await;
    assert_eq!(w.stream_by(&w.carol, &peer, &id).await.unwrap(), w.bytes);
}

impl World {
    /// What `who` receives streaming `args` of `app`'s `streamParts`.
    #[allow(clippy::result_large_err, reason = "the client's own error type")]
    async fn stream_parts_by(
        &self,
        who: &Client,
        app: &str,
        args: &Value,
    ) -> Result<Vec<u8>, calimero_client::Error> {
        let mut out = Vec::new();
        (who.view_stream_to(app, "streamParts", args, None, &mut out))
            .await
            .map(|_done| out)
    }

    /// Moves `app` to the other organization, which alice owns as well.
    async fn move_to_other_org(&self, app: &str) {
        let mut pk = self.alice_pk.lock().await;
        let moved = (self.alice.apps())
            .app_move(app, &self.other, Some(false), Some(&mut *pk))
            .await
            .map(wire);
        assert!(moved.is_ok(), "{moved:?}");
    }
}

/// An app whose egress is off hands nothing to an app that may still send it out: an xcall
/// to a peer whose release declares egress and whose own switch is on is refused, so the
/// switch is not bypassed through another app of the organization. Once the peer's egress is
/// off too, the send goes through.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_app_whose_egress_is_off_sends_nothing_to_an_app_that_may_send_it_out() {
    let w = world(true, true).await;
    let off = |app: String| {
        let w = &w;
        async move {
            let mut pk = w.alice_pk.lock().await;
            let _set = (w.alice.apps())
                .set_egress(&app, false, Some(&mut *pk))
                .await
                .unwrap();
        }
    };
    off(w.sender.clone()).await;
    let e = w
        .send(&w.peer, "takeBytes", std::slice::from_ref(&w.id))
        .await
        .unwrap_err();
    let refused = format!("{e} {:?}", e.details());
    assert!(refused.contains("egress is off"), "{refused}");
    assert!(!w.holds(0, &w.peer, &w.id));
    off(w.peer.clone()).await;
    w.hand_over(&w.peer, &w.id).await;
}

impl World {
    /// Turns the sender's egress off with root's mirror of it held back on every node.
    async fn off_before_the_mirror(&self) {
        hold_mirrors(&self.c, true);
        let off = {
            let mut pk = self.alice_pk.lock().await;
            let set = (self.alice.apps()).set_egress(&self.sender, false, Some(&mut *pk));
            set.await.map(wire).unwrap()
        };
        assert_eq!(off["egress"], false, "{off}");
        let is_off =
            |s: &calimero_node::system::SystemState| s.apps.records[&self.sender].egress_off;
        until(EVENTUALLY, "every node applied the switch", || {
            (0..3).all(|i| self.node(i).sys_org(&self.org, is_off))
        })
        .await;
        assert!((0..3).all(|i| !self.node(i).sys(is_off)));
    }

    fn pause_xcalls(&self, on: bool) {
        for config in &self.c.configs {
            calimero_node::testing::pause_xcalls(&config.data_dir, on);
        }
    }

    /// The message ends undelivered: its two apps are in different organizations now.
    async fn refused_across_organizations(&self) {
        let reason = self.dead_reason().await;
        assert!(reason.contains("not in the same organization"), "{reason}");
        assert!((0..3).all(|i| !self.holds(i, &self.peer, &self.id)));
    }

    /// Moves `app` to the other organization as far as `lag` says, through a node other than `not`.
    async fn moves(&self, not: usize, app: &str, lag: Lag) -> LaggingMove {
        let mut pk = self.alice_pk.lock().await;
        let by = self.c.client((not + 1) % 3);
        egress::moves(&self.c.nodes, by, &mut pk, (app, &self.other), lag).await
    }
}

/// The sender's switch stops its xcall where the organization's own group has it, though root's
/// mirror has not: one that is queued, and a send of bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_xcall_is_judged_on_the_senders_switch_before_roots_mirror_has_it() {
    let w = world(true, true).await;
    w.pause_xcalls(true);
    let ids = std::slice::from_ref(&w.id);
    let _sent = w.send(&w.peer, "takeBytes", ids).await.unwrap();
    w.off_before_the_mirror().await;
    let e = w.send(&w.peer, "takeBytes", ids).await.unwrap_err();
    let refused = format!("{e} {:?}", e.details());
    assert!(refused.contains("egress is off"), "{refused}");

    w.pause_xcalls(false);
    let reason = w.dead_letter().await;
    assert!(reason.contains("egress is off"), "{reason}");
    assert!((0..3).all(|i| !w.holds(i, &w.peer, &w.id)));
    hold_mirrors(&w.c, false);
}

/// The sender's switch is asked again once the target stored the bytes, before its method runs.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_switch_turned_off_while_a_delivered_file_is_stored_stops_the_delivery() {
    let w = world(true, true).await;
    let target = w.node(w.c.app_leader(&w.peer).unwrap());
    let (reached, release) = target.hold_next_file_push();
    let sent = delivery_on(&w, 1, None);
    let runs = target.logged_runs();
    let switched = async {
        reached.notified().await;
        w.off_before_the_mirror().await;
        release.notify_one();
    };
    let (called, ()) = tokio::join!(target.call_component(&sent), switched);
    let e = called.unwrap_err();
    assert!(e.message.contains("egress is off"), "{e}");
    assert_eq!(target.logged_runs(), runs, "the app ran");
    hold_mirrors(&w.c, false);
}

/// An organization of alice's whose group node `i` does not lead.
async fn led_by_another(w: &World, i: usize) -> String {
    let node = w.node(i);
    let mut target = w.other.clone();
    for i in 0..12 {
        if !node.leads_org(&target) {
            break;
        }
        let made = (w.alice.orgs())
            .create(&format!("target {i}"), None, None)
            .await;
        target = id_of(&wire(made.unwrap())["orgId"]);
        until(EVENTUALLY, "every node holds the target", || {
            (0..3).all(|i| w.node(i).org_of(&target).is_some())
        })
        .await;
    }
    assert!(!node.leads_org(&target));
    target
}

/// A message of an app that moved waits while its node cannot see where to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_message_waits_while_its_node_cannot_see_where_the_sender_moved() {
    let w = world(true, true).await;
    let leads = w.c.app_leader(&w.sender).unwrap();
    let node = w.node(leads);
    w.pause_xcalls(true);
    let ids = std::slice::from_ref(&w.id);
    let _sent = w.send(&w.peer, "takeBytes", ids).await.unwrap();
    let moving = w.moves(leads, &w.sender, Lag::LetGo).await;
    let left = |s: &calimero_node::system::SystemState| !s.apps.records.contains_key(&w.sender);
    until(EVENTUALLY, "the sender's node sees it leave", || {
        node.sys_org(&w.org, left)
    })
    .await;

    w.pause_xcalls(false);
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    let g = node.hosted(&w.sender).unwrap();
    let dead = g.read_local(|m, _| m.dead_letters());
    assert!(dead.is_empty(), "it waits");
    assert!((0..3).all(|i| !w.holds(i, &w.peer, &w.id)));

    moving.ends().await;
    w.refused_across_organizations().await;
}

/// A message whose sender and target both moved to one organization is delivered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_message_whose_apps_both_moved_is_delivered() {
    let w = world(true, true).await;
    w.pause_xcalls(true);
    let ids = std::slice::from_ref(&w.id);
    let _sent = w.send(&w.peer, "takeBytes", ids).await.unwrap();
    for app in [&w.sender, &w.peer] {
        w.moves(0, app, Lag::LetGo).await.ends().await;
    }
    w.pause_xcalls(false);
    w.until_held(&w.peer, &w.id).await;
    let node = w.node(w.c.app_leader(&w.sender).unwrap());
    let g = node.hosted(&w.sender).unwrap();
    until(EVENTUALLY, "nothing is left to send", || {
        g.read_local(|m, _| m.xcalls_report()["pending"] == 0)
    })
    .await;
    assert!(g.read_local(|m, _| m.dead_letters()).is_empty());
}

/// A target that moves while its caller's standing is waited for is judged where it is now.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_target_that_moves_while_its_caller_is_judged_is_judged_again() {
    let patient = |cfg: &mut calimero_node::Config| {
        more_fuel(cfg);
        cfg.read_wait = std::time::Duration::from_secs(10);
    };
    let (w, leads) = loop {
        let w = build(false, false, false, true, patient).await;
        let leads = w.c.app_leader(&w.sender).unwrap();
        if !w.node(leads).leads_org(&w.org) {
            break (w, leads);
        }
    };
    {
        let mut pk = w.alice_pk.lock().await;
        let granted = (w.alice.apps()).delegate(&w.sender, &w.peer, Some(&mut *pk));
        let _granted = granted.await.unwrap();
    }
    w.pause_xcalls(true);
    let ids = std::slice::from_ref(&w.id);
    let _sent = w.send(&w.peer, "takeBytes", ids).await.unwrap();

    // The sender's node goes on naming the organization the target leaves, as root does.
    let dir = &w.c.configs[leads].data_dir;
    let group = w.node(leads).sys(|s| s.tenant_groups[&w.org]);
    calimero_log::testing::hold_apply(dir, group);
    let moving = w.moves(leads, &w.peer, Lag::LetGo).await;
    w.pause_xcalls(false);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    moving.ends().await;
    until(EVENTUALLY, "the target is in its new organization", || {
        let there = |s: &calimero_node::system::SystemState| s.apps.records.contains_key(&w.peer);
        w.node(leads).sys_org(&w.other, there)
    })
    .await;
    calimero_log::testing::release_apply(dir, group);
    w.refused_across_organizations().await;
}

/// A target moves once its caller's grant was read: the message waits, and is judged by the
/// organization the target is in now. Its node sees no more of the move than that it left.
async fn judged_by_the_organization_it_moved_to(lag: Lag) {
    let configure = |cfg: &mut calimero_node::Config| {
        more_fuel(cfg);
        lag.configure(cfg);
    };
    let mut w = build(false, false, false, true, configure).await;
    let leads = w.c.app_leader(&w.sender).unwrap();
    w.other = led_by_another(&w, leads).await;
    let node = w.node(leads);
    {
        let mut pk = w.alice_pk.lock().await;
        let granted = (w.alice.apps()).delegate(&w.sender, &w.peer, Some(&mut *pk));
        let _granted = granted.await.unwrap();
    }
    w.pause_xcalls(true);
    let ids = std::slice::from_ref(&w.id);
    let _sent = w.send(&w.peer, "takeBytes", ids).await.unwrap();
    // Set now: the send is judged too.
    let (reached, release) = node.hold_next_caller();
    w.pause_xcalls(false);
    reached.notified().await;
    let dir = &w.c.configs[leads].data_dir;
    let group = node.sys(|s| s.tenant_groups[&w.other]);
    calimero_log::testing::hold_apply(dir, group);
    let moving = w.moves(leads, &w.peer, lag).await;
    let left = |s: &calimero_node::system::SystemState| !s.apps.records.contains_key(&w.peer);
    until(
        EVENTUALLY,
        "the sender's node sees the target leave",
        || node.sys_org(&w.org, left),
    )
    .await;
    let (again, release_again) = node.hold_next_caller();
    release.notify_one();
    let judged = tokio::time::timeout(EVENTUALLY, again.notified()).await;
    judged.expect("it waits, and is judged again");
    calimero_log::testing::release_apply(dir, group);
    moving.ends().await;
    release_again.notify_one();
    w.refused_across_organizations().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_target_that_moved_once_the_grant_was_read_is_judged_again() {
    judged_by_the_organization_it_moved_to(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_message_waits_while_its_node_cannot_see_where_the_target_moved() {
    judged_by_the_organization_it_moved_to(Lag::LetGo).await;
}

/// A call whose app leaves its organization once the node that runs it caught up is not judged
/// there: a client is told to send it again, a queued message is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_call_whose_app_left_before_its_caller_was_judged_is_not_refused_for_good() {
    let w = listing_world().await;
    {
        let mut pk = w.alice_pk.lock().await;
        let granted = (w.alice.apps()).delegate(&w.sender, &w.peer, Some(&mut *pk));
        let _granted = granted.await.unwrap();
    }
    w.pause_xcalls(true);
    let ids = std::slice::from_ref(&w.id);
    let _sent = w.send(&w.peer, "takeBytes", ids).await.unwrap();
    let account = id_of(&wire(w.alice.auth().me().await.unwrap())["accountId"]);
    let runs = w.c.app_leader(&w.peer).unwrap();
    let node = w.node(runs);
    let call = CallRequest {
        sys_index: Some(node.system.applied()),
        ..CallRequest::new(
            w.peer.clone(),
            "takeBytes".to_owned(),
            json!({}),
            Caller::Account { account },
        )
    };

    let (asked, judge_call) = node.hold_next_judgment();
    let called = async {
        let refused = node.call_component(&call).await.map(|ran| ran.error);
        let refused = refused.unwrap_err();
        assert_eq!((refused.status, &refused.code[..]), (503, "NOT_CAUGHT_UP"));
    };
    let leaves = async {
        asked.notified().await;
        let (delivered, judge_message) = node.hold_next_judgment();
        w.pause_xcalls(false);
        delivered.notified().await;
        let moving = w.moves(runs, &w.peer, Lag::LetGo).await;
        let left = |s: &calimero_node::system::SystemState| !s.apps.records.contains_key(&w.peer);
        until(EVENTUALLY, "the node that runs it sees it leave", || {
            node.sys_org(&w.org, left)
        })
        .await;
        judge_call.notify_one();
        judge_message.notify_one();
        moving
    };
    let ((), moving) = tokio::join!(called, leaves);
    moving.ends().await;
    let _undelivered = w.dead_reason().await;
    assert!((0..3).all(|i| !w.holds(i, &w.peer, &w.id)));

    let _gone = w.alice.apps().delete(&w.stranger).await.unwrap();
    let call = w.alice.apps();
    let call = call.call(&w.stranger, "takePlain", None, None, None, None);
    assert_eq!(call.await.unwrap_err().code(), Some("NOT_FOUND"));
}

/// Two companies that share an organization hosted by a third account cannot export each other's
/// files while each uploads to an instance only its team reaches and hands them to a room neither
/// reaches ([Exports](https://calimero-network.github.io/core/protocol/blobs/#exports)). The host
/// exports the room whole, and a room both reach protects neither.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn companies_export_only_what_their_own_team_reaches_and_the_host_the_whole_room() {
    let w = world(false, false).await;
    let (dave, mut dave_pk) = signed_up(&w.c, 2, "dave").await;
    let mut alice_pk = w.alice_pk.lock().await;
    join(&w.alice, &mut alice_pk, &w.org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let make = |name: &'static str, package: &'static str| {
        let body = typed(json!({
            "name": name, "org": w.org, "package": package, "version": "0.1.0",
        }));
        async { id_of(&wire(w.alice.apps().create(body).await.unwrap())["appId"]) }
    };
    let host = &w.alice;
    let grant = |app: String, grants: Value| async move {
        let _ok = host.apps().access(&app, typed(grants)).await.unwrap();
    };
    let room = make("room", PEER_PACKAGE).await;
    grant(room.clone(), json!([])).await;

    // Company A is dave and company B is bob, each a plain member in a team of their own.
    let mut held = Vec::new();
    for (name, who, seed) in [("company-a", &dave, 21), ("company-b", &w.bob, 22)] {
        let account = id_of(&wire(who.auth().me().await.unwrap())["accountId"]);
        let team = (w.alice.orgs())
            .team_create(&w.org, name, TeamJoin::Invite, None)
            .await
            .unwrap();
        let team = id_of(&wire(team)["teamId"]);
        let member = typed(json!({ "account": account }));
        let _ok = (w.alice.orgs())
            .team_set_member(&w.org, &team, member, Some(&mut *alice_pk))
            .await
            .unwrap();
        let own = make(name, SENDER_PACKAGE).await;
        let to_room = typed(json!({ "app": room }));
        let _linked = (w.alice.apps())
            .link(&own, "solo", to_room, Some(&mut *alice_pk))
            .await
            .unwrap();
        grant(own.clone(), json!([{ "kind": "team", "team": team }])).await;

        let put = who
            .call_with_body(&own, "putBody", &json!({}), None, stream(LEN, seed))
            .await
            .unwrap();
        let id = id_of(&put.result);
        w.until_held(&own, &id).await;
        let args = json!({ "app": room, "method": "takeBytes", "ids": [id] });
        let _sent = (who.apps())
            .call(&own, "sendBytes", Some(args), None, None, None)
            .await
            .unwrap();
        w.until_held(&room, &id).await;
        held.push((own, id));
    }
    let [(a, a_file), (b, b_file)] = &held[..] else {
        unreachable!("two companies")
    };

    for (what, who, app, id) in [
        ("A its own file", &dave, a, a_file),
        ("B its own file", &w.bob, b, b_file),
    ] {
        let mut out = Vec::new();
        who.export_ref(app, id, &mut out).await.expect(what);
        assert_eq!(out.len(), LEN, "{what}");
    }
    for (what, who, app, id) in [
        ("A, B's file from B's instance", &dave, b, b_file),
        ("A, B's file from the room", &dave, &room, b_file),
        ("B, A's file from A's instance", &w.bob, a, a_file),
        ("B, A's file from the room", &w.bob, &room, a_file),
    ] {
        let e = who.export_ref(app, id, &mut Vec::new()).await;
        assert_eq!(e.expect_err(what).code(), Some("NOT_FOUND"), "{what}");
    }
    for (what, app) in [("B's instance", b), ("the room", &room)] {
        let dir = tempfile::tempdir().unwrap();
        let pk = &mut dave_pk as &mut dyn calimero_client::Passkey;
        let e = dave.export_app(app, dir.path(), Some(pk)).await;
        assert!(e.is_err(), "A exported {what} whole");
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{what}");
    }
    let opened = typed(json!([{ "kind": "org" }]));
    let e = dave.apps().access(&room, opened).await;
    assert!(e.is_err(), "a plain member opened the room");

    let dir = tempfile::tempdir().unwrap();
    let pk = &mut *alice_pk as &mut dyn calimero_client::Passkey;
    let whole = (w.alice.export_app(&room, dir.path(), Some(pk)).await).unwrap();
    for id in [a_file, b_file] {
        assert!(whole.refs.iter().any(|r| r.id == *id), "{whole:?}");
    }

    grant(room.clone(), json!([{ "kind": "org" }])).await;
    let mut out = Vec::new();
    w.bob.export_ref(&room, a_file, &mut out).await.unwrap();
    assert_eq!(out.len(), LEN, "a room both reach gives B A's file");
}

/// What a clean room's joint account exports leaves only to the member every approval names, and
/// once: each company approves with its own passkey, and neither takes a file or the room out alone
/// ([Exporting](https://calimero-network.github.io/core/protocol/identities/#joint-exports)).
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_joint_account_exports_once_to_the_member_its_members_name() {
    let w = world(false, false).await;
    let mut host_pk = w.alice_pk.lock().await;
    let (dave, mut dave_pk) = signed_up(&w.c, 2, "dave").await;
    join(&w.alice, &mut host_pk, &w.org, "member", &dave).await;
    let _s = dave.sign_in(&mut dave_pk).await;
    let (stranger, _pk) = signed_up(&w.c, 1, "erin").await;
    let host_id = id_of(&wire(w.alice.auth().me().await.unwrap())["accountId"]);
    let dave_id = id_of(&wire(dave.auth().me().await.unwrap())["accountId"]);
    let made = typed(json!({
        "name": "room", "org": w.org, "package": THIRD_PACKAGE, "version": "0.1.0",
    }));
    let room = id_of(&wire(w.alice.apps().create(made).await.unwrap())["appId"]);
    let put = dave
        .call_with_body(&room, "putBody", &json!({}), None, stream(LEN, 31))
        .await
        .unwrap();
    let file = id_of(&put.result);
    w.until_held(&room, &file).await;
    let put = dave
        .call_with_body(&room, "putBody", &json!({}), None, stream(LEN, 32))
        .await
        .unwrap();
    let other_file = id_of(&put.result);
    w.until_held(&room, &other_file).await;

    let ops = w.c.client(0);
    ops.use_api_key("ops-secret").await;
    let sign = Some(&crate::common::operator_sign as &calimero_client::OperatorSigner);
    let _ok = ops.ops().joint_accounts_set(true, sign).await.unwrap();
    let both = json!({ "name": "A & B", "members": [host_id, dave_id] });
    let joint = post(&w.alice, &mut host_pk, "joint-accounts", both).await;
    let joint = id_of(&joint.unwrap()["accountId"]);
    let accept = format!("joint-accounts/{joint}/accept");
    let unapproved = async |path: &str, body: Value| {
        let req = Request::new(Method::POST, path.to_owned()).json(body);
        dave.transport().json(req).await.unwrap_err()
    };
    let e = unapproved(&accept, json!({})).await;
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let listed = wire(dave.auth().joint_list().await.unwrap());
    assert_eq!(listed["items"].as_array().unwrap().len(), 1, "{listed}");
    let accepted: Vec<_> = (listed["items"][0]["members"].as_array().unwrap().iter())
        .filter(|m| m["accepted"] == json!(true))
        .map(|m| &m["accountId"])
        .collect();
    assert_eq!(accepted, [&json!(host_id)], "accepted with no passkey");
    let _ok = (post(&dave, &mut dave_pk, &accept, json!({})).await).unwrap();
    let members = format!("orgs/{}/members", w.org);
    let owns = json!({ "account": joint, "role": "owner" });
    let _ok = (post(&w.alice, &mut host_pk, &members, owns).await).unwrap();
    let transfer = format!("apps/{room}/transfer");
    let to_joint = json!({ "to": joint });
    let _ok = (post(&w.alice, &mut host_pk, &transfer, to_joint).await).unwrap();

    // Alone, neither a file nor the room.
    for (who, code) in [
        (&w.alice, "FORBIDDEN"),
        (&dave, "FORBIDDEN"),
        (&w.bob, "FORBIDDEN"),
        (&stranger, "NOT_FOUND"),
    ] {
        let mut out = Vec::new();
        let e = who.export_ref(&room, &file, &mut out).await.unwrap_err();
        assert_eq!((e.code(), out.len()), (Some(code), 0), "{e}");
    }

    let whole = format!("apps/{room}/export");
    let to_dave = json!({ "jointAccount": joint, "to": dave_id });
    let e = post(&w.alice, &mut host_pk, &whole, to_dave.clone()).await;
    let e = e.unwrap_err();
    assert_eq!(e.code(), Some("JOINT_APPROVALS_NEEDED"), "{e}");
    let listed = wire(dave.auth().joint_list().await.unwrap());
    let action = &listed["items"][0]["actions"][0];
    assert_eq!(action["method"], json!("__export"), "{listed}");
    assert_eq!(action["args"], json!({ "to": dave_id }), "{listed}");
    let id = id_of(&action["id"]);
    let approve = format!("joint-accounts/{joint}/approve");
    let e = unapproved(&approve, json!({ "action": id })).await;
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let after = wire(dave.auth().joint_list().await.unwrap());
    assert_eq!(after, listed, "approved with no passkey");
    let approved = dave.auth().joint_approve(&joint, &id, Some(&mut dave_pk));
    assert_eq!(approved.await.unwrap().needed, 0);
    // Approved, but it is dave's to receive.
    let e = post(&w.alice, &mut host_pk, &whole, to_dave.clone()).await;
    let e = e.unwrap_err();
    assert_eq!(e.code(), Some("JOINT_APPROVALS_NEEDED"), "{e}");
    assert_eq!(e.details().unwrap()["needed"], json!(0), "{e}");

    let export = calimero_client::JointExport {
        account: &joint,
        to: None,
    };
    let dir = tempfile::tempdir().unwrap();
    let done = dave.export_app_jointly(&room, dir.path(), export, Some(&mut dave_pk));
    let done = done.await.unwrap();
    let calimero_client::Joint::Done(manifest) = done else {
        panic!("still waiting: {done:?}")
    };
    assert!(manifest.refs.iter().any(|r| r.id == file), "{manifest:?}");
    // Those approvals are used: the next one starts over.
    let dir = tempfile::tempdir().unwrap();
    let again = dave.export_app_jointly(&room, dir.path(), export, Some(&mut dave_pk));
    let calimero_client::Joint::Waiting(w1) = again.await.unwrap() else {
        panic!("exported twice on one approval")
    };
    assert_eq!((w1.approved_by.len(), w1.needed), (1, 1));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    // One file, the same way, to the host.
    let to_host = json!({ "jointAccount": joint, "to": host_id });
    let one = format!("{whole}/{file}");
    let e = post(&w.alice, &mut host_pk, &one, to_host).await;
    assert_eq!(e.unwrap_err().code(), Some("JOINT_APPROVALS_NEEDED"));
    // The host's approval counts for that file and that receiver only.
    let another = format!("{whole}/{other_file}");
    for (path, to) in [(&one, &dave_id), (&another, &host_id)] {
        let body = json!({ "jointAccount": joint, "to": to });
        let e = post(&dave, &mut dave_pk, path, body).await.unwrap_err();
        let details = e.details().unwrap();
        assert_eq!(details["approvedBy"], json!([dave_id]), "{e}");
        assert_eq!(details["needed"], json!(1), "{e}");
    }
    let export = calimero_client::JointExport {
        account: &joint,
        to: Some(&host_id),
    };
    let mut out = Vec::new();
    let sent = dave.export_ref_jointly(&room, &file, &mut out, export, Some(&mut dave_pk));
    let sent = sent.await.unwrap();
    assert!(matches!(sent, calimero_client::Joint::Waiting(w) if w.needed == 0));
    assert!(out.is_empty(), "it is the host's to receive");
    let sent = w
        .alice
        .export_ref_jointly(&room, &file, &mut out, export, None);
    assert!(matches!(
        sent.await.unwrap(),
        calimero_client::Joint::Done(_)
    ));
    assert_eq!(out.len() as u64, LEN as u64);

    // Each member reads who took what.
    for who in [&w.alice, &dave] {
        let log = Request::new(Method::GET, format!("{whole}/log"));
        let log = who.transport().json(log).await.unwrap();
        let by: Vec<_> = log["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| &r["by"])
            .collect();
        let took = |id: &str| by.contains(&&json!(format!("account:{id}")));
        assert!(by.len() == 2 && took(&dave_id) && took(&host_id), "{log}");
    }
    let log = Request::new(Method::GET, format!("{whole}/log"));
    assert!(w.bob.transport().json(log).await.is_err(), "a stranger's");
}
