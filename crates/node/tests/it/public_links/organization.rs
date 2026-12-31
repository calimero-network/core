//! A public link admits visitors as the instance's own organization has it now, on every node,
//! whatever root's record of the instance shows.
//!
//! Spec: [Public links](https://calimero-network.github.io/core/protocol/organizations/#public-links)

use std::time::Duration;

use calimero_client::types::ViewsRequestConsistency;
use calimero_client::visitor::Visitor;
use calimero_client::{Client, Error};
use calimero_identity::testing::SoftAuthenticator;
use calimero_node::component::{link_uploader, CallBody, FileMark};
use calimero_node::node::CallRequest;
use calimero_node::system::cluster_version::Feature;
use calimero_node::types::Caller;
use futures_util::StreamExt;
use serde_json::{json, Value};

use super::presence::{activate, mpk};
use super::{as_visitor, s, sign};
use crate::access_gate::org_of;
use crate::common::egress::{moves, Lag};
use crate::harness::{self, signed_up, typed, wire, Cluster};
use crate::org_standing::streams::{held_runs, set, Frames};

const PACKAGE: &str = "com.test.visitor-organization";

/// Longer than an event stream waits for a node that is behind.
const ENDS_WITHIN: Duration = Duration::from_secs(15);

struct Forms {
    c: Cluster,
    alice: Client,
    pk: SoftAuthenticator,
    app: String,
    org: String,
    visitors: u8,
}

impl Forms {
    async fn start() -> Self {
        Self::on(Cluster::start(3).await).await
    }

    async fn on(c: Cluster) -> Self {
        activate(&c, Feature::VisitorEvents).await;
        activate(&c, Feature::VisitorPresence).await;
        activate(&c, Feature::VisitorBodies).await;
        let (alice, pk) = signed_up(&c, 0, "alice").await;
        let visitors = json!({ "events": true, "presence": true, "bodies": true });
        let release = mpk(PACKAGE, Some(visitors));
        let _up = alice.packages().upload(release, None).await.unwrap();
        let new = json!({ "name": "forms", "package": PACKAGE, "version": "0.1.0" });
        let app = alice.apps().create(typed(new)).await.unwrap().app_id;
        let org = s(&alice.apps().get(&app).await.map(wire).unwrap()["org"]);
        Self {
            c,
            alice,
            pk,
            app,
            org,
            visitors: 0,
        }
    }

    /// A visitor of a new link that takes bodies, under a key of its own.
    async fn visitor(&mut self) -> Visitor {
        self.visitors += 1;
        let links = self.alice.apps();
        let (rate, max) = (Some(600), Some(1 << 20));
        let pk = &mut self.pk;
        let made = links.public_link_create(&self.app, None, None, rate, max, Some(pk));
        Visitor::new(
            &s(&made.await.map(wire).unwrap()["token"]),
            [self.visitors; 32],
        )
    }

    async fn links_in(&mut self, org: &str, allowed: bool) {
        let orgs = self.alice.orgs();
        let set = orgs.settings(org, None, Some(allowed), None, Some(&mut self.pk));
        let _set = set.await.unwrap();
    }

    async fn revoke(&mut self, visitor: &Visitor) {
        let link = visitor.link();
        let apps = self.alice.apps();
        let revoked = apps.public_link_revoke(&self.app, &link, Some(&mut self.pk));
        let _revoked = revoked.await.unwrap();
    }

    /// The largest body `visitor`'s link takes from now on.
    async fn limit_bodies(&mut self, visitor: &Visitor, max: u64) {
        let link = visitor.link();
        let apps = self.alice.apps();
        let set = apps.public_link_bodies(&self.app, &link, max, Some(&mut self.pk));
        let _set = set.await.unwrap();
    }

    /// `visitor`'s watch stream, and the watch it holds on it.
    async fn watching(&self, visitor: &Visitor) -> (Frames, String) {
        let v = as_visitor(&self.c, 0, visitor).await;
        let stream = v.watch_stream(&self.app, None).await.unwrap();
        let args = json!({ "key": "k" });
        let watch = v.add_watch(&self.app, &stream.id, "getPublic", args, None);
        (stream.frames, watch.await.unwrap().sub)
    }

    /// `visitor`'s call of `method` as it reaches the replica that runs it.
    fn admitted_call(&self, visitor: &Visitor, method: &str, args: Value) -> CallRequest {
        let (link, key) = (visitor.link(), visitor.public_key());
        CallRequest::new(
            self.app.clone(),
            method.to_owned(),
            args,
            Caller::Visitor { link, key },
        )
    }

    /// Root is told nothing of what the organizations' groups commit while `on`.
    fn hold_mirrors(&self, on: bool) {
        for node in self.c.nodes.iter().flatten() {
            calimero_node::testing::hold_mirror(&node.node.config.public_url, on);
        }
    }

    /// What each node answers `visitor`'s call, view and presence request, asked side by side: the
    /// client repeats what is refused for now.
    async fn asked(&self, visitor: &Visitor) -> Vec<Result<(), Error>> {
        let asked = (0..self.c.urls.len()).map(|i| async move {
            let v = as_visitor(&self.c, i, visitor).await;
            let strong = Some(ViewsRequestConsistency::Strong);
            let (args, apps) = (Some(json!({})), v.apps());
            let (call, view, presence) = tokio::join!(
                sign(&v, &self.app, "here"),
                apps.view(&self.app, "whoamiPublic", args, strong, None),
                apps.presence_get(&self.app)
            );
            [call.map(drop), view.map(drop), presence.map(drop)]
        });
        let answers = futures_util::future::join_all(asked).await;
        answers.into_iter().flatten().collect()
    }

    async fn admitted(&self, visitor: &Visitor) {
        for answer in self.asked(visitor).await {
            answer.unwrap();
        }
    }

    /// Every node admits `visitor` once root has heard of what the organization committed.
    async fn admitted_soon(&self, visitor: &Visitor) {
        let settled = "every node admits the visitor";
        harness::poll::eventually(harness::poll::EVENTUALLY, settled, || async {
            let answers = self.asked(visitor).await;
            answers.into_iter().collect::<Result<Vec<_>, _>>().map(drop)
        })
        .await;
    }

    /// Every node refuses `visitor`, or says that it cannot judge yet where it `may_lag`.
    async fn refused(&self, visitor: &Visitor, may_lag: bool) {
        for answer in self.asked(visitor).await {
            let status = match answer {
                Err(Error::Api { status, .. }) => status,
                other => panic!("not refused: {other:?}"),
            };
            assert!(status == 401 || (may_lag && status == 503), "{status}");
        }
    }

    /// Sends one event and one presence entry to `visitor`.
    async fn address(&self, visitor: &Visitor, seq: u64) {
        let to = format!("visitors:{}", visitor.public_key());
        let args = Some(json!({ "to": to, "text": "hello" }));
        let told = (self.alice.apps()).call(&self.app, "tell", args, None, None, None);
        let _told = told.await.unwrap();
        let to = Some(vec![visitor.public_key()]);
        let apps = self.alice.apps();
        let published = apps.presence_publish(&self.app, seq, Some(Some("01")), to);
        let _published = published.await.unwrap();
    }
}

/// A body of 1000 bytes from the visitor `v`.
async fn send(v: &Client, app: &str) -> Result<(), Error> {
    let args = json!({ "keep": true });
    let sent = v.call_with_body(app, "putVisitorBody", &args, None, vec![7; 1000]);
    sent.await.map(drop)
}

fn refusal(answer: Result<(), Error>) -> (u16, String) {
    match answer {
        Err(Error::Api { status, code, .. }) => (status, code),
        other => panic!("not refused: {other:?}"),
    }
}

type Frame = Option<(String, String, Value)>;

async fn next(
    stream: &mut (impl futures_util::Stream<Item = (String, String, Value)> + Unpin),
) -> Frame {
    let within = tokio::time::timeout(ENDS_WITHIN, stream.next());
    within.await.expect("a frame, or the stream's end")
}

/// A link that is revoked, or whose organization turns links off, admits nobody on any node from
/// the answer on: no call, view or presence request, and its visitors' open streams send nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_link_is_judged_on_its_organizations_own_record() {
    let mut f = Forms::start().await;
    let org = f.org.clone();
    for revoked in [false, true] {
        let visitor = f.visitor().await;
        f.admitted(&visitor).await;
        let v = as_visitor(&f.c, 1, &visitor).await;
        let mut events = Box::pin(v.events(&f.app, 0).await.unwrap());
        let mut presence = Box::pin(v.presence_stream(&f.app).await.unwrap());
        assert_eq!(next(&mut presence).await.unwrap().1, "snapshot");
        let seq = 1 + 2 * u64::from(revoked);
        f.address(&visitor, seq).await;
        assert_eq!(next(&mut events).await.unwrap().1, "Told");
        assert_eq!(next(&mut presence).await.unwrap().1, "presence");

        f.hold_mirrors(true);
        if revoked {
            f.revoke(&visitor).await;
        } else {
            f.links_in(&org, false).await;
        }
        f.refused(&visitor, false).await;
        f.address(&visitor, seq + 1).await;
        let sent = (next(&mut events).await, next(&mut presence).await);
        assert_eq!(sent, (None, None), "revoked: {revoked}");
        f.hold_mirrors(false);
        if !revoked {
            f.links_in(&org, true).await;
            f.admitted(&visitor).await;
        }
    }
}

/// A new link of an instance admits its own visitors and none of the one revoked before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_link_does_not_bring_a_revoked_one_back() {
    let mut f = Forms::start().await;
    let before = f.visitor().await;
    f.admitted(&before).await;
    f.hold_mirrors(true);
    f.revoke(&before).await;
    let after = f.visitor().await;
    f.refused(&before, false).await;
    f.hold_mirrors(false);
    f.admitted_soon(&after).await;
    f.refused(&before, false).await;
}

/// An instance that moved is judged by the organization it is in now, or not yet: never by the one
/// it left, which root still names.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_instances_link_is_judged_where_the_instance_is() {
    let mut f = Forms::start().await;
    let target = f.alice.orgs().create("Target", None, None).await;
    let target = target.unwrap().org_id;
    f.links_in(&target, false).await;
    let visitor = f.visitor().await;
    f.admitted(&visitor).await;

    let moving = moves(
        &f.c.nodes,
        f.c.client(0),
        &mut f.pk,
        (&f.app, &target),
        Lag::LetGo,
    )
    .await;
    f.refused(&visitor, true).await;
    moving.ends().await;
    // Every node knows where the instance is: the target refuses the link, which came along.
    let settled = "the target refuses the visitor on every node";
    harness::poll::eventually(harness::poll::EVENTUALLY, settled, || async {
        let answers = f.asked(&visitor).await.into_iter().map(refusal);
        let other: Vec<_> = answers.filter(|(status, _)| *status != 401).collect();
        other.is_empty().then_some(()).ok_or(other)
    })
    .await;
    f.links_in(&target, true).await;
    f.admitted_soon(&visitor).await;
}

/// A link takes bodies as large as its organization's record allows now, on every node.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_links_body_limit_is_its_organizations_own() {
    let mut f = Forms::start().await;
    let visitor = f.visitor().await;
    f.admitted(&visitor).await;
    f.hold_mirrors(true);
    f.limit_bodies(&visitor, 999).await;
    for i in 0..f.c.urls.len() {
        let v = as_visitor(&f.c, i, &visitor).await;
        assert_eq!(refusal(send(&v, &f.app).await).1, "TOO_LARGE");
    }
}

/// A call that passed its gate is judged again where it runs, on what the organization committed
/// since: a lower body limit, and a revoked link.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_link_is_judged_again_where_the_call_runs() {
    let mut f = Forms::start().await;
    let visitor = f.visitor().await;
    f.admitted(&visitor).await;
    let mut call = f.admitted_call(&visitor, "putVisitorBody", json!({ "keep": true }));
    call.body = Some(CallBody {
        mark: FileMark {
            id: hex::encode(calimero_node::files::file_id(&[[0; 32]])),
            size: 1000,
            sha256: vec![0; 32].into(),
            segments: vec!["00".repeat(32)],
            content_type: None,
        },
        uploader: link_uploader(&visitor.link()),
        visitor: Some(visitor.public_key()),
        sources: Vec::new(),
        known: false,
    });
    f.hold_mirrors(true);
    f.limit_bodies(&visitor, 999).await;
    let leads =
        |r: &&calimero_node::Running| (r.node.hosted(&f.app)).is_some_and(|g| g.status().is_leader);
    let leader = f.c.nodes.iter().flatten().find(leads).unwrap();
    let runs = std::sync::Arc::clone(&leader.node);
    assert_eq!(runs.call_component(&call).await.unwrap_err().status, 413);

    f.revoke(&visitor).await;
    let call = f.admitted_call(&visitor, "signGuestbook", json!({ "note": "here" }));
    let out = runs.call_component(&call).await.unwrap();
    assert_eq!(out.error, calimero_node::node::NOT_REACHED);
}

/// A visitor's live view that runs some time after its link was judged is sent once the link is
/// judged again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_visitors_live_view_is_judged_again_before_it_is_sent() {
    let mut f = Forms::on(Cluster::start_dense(1).await).await;
    let visitor = f.visitor().await;
    let (mut stream, sub) = f.watching(&visitor).await;
    set(&f.alice, &f.app, "before").await;
    assert_eq!(next(&mut stream).await.unwrap().2["answer"], "before");

    let node = std::sync::Arc::clone(&f.c.nodes[0].as_ref().unwrap().node);
    let runs = held_runs(&node).await;
    set(&f.alice, &f.app, "after").await;
    let early = tokio::time::timeout(Duration::from_millis(800), stream.next());
    assert!(early.await.is_err(), "sent although no view runs");
    f.hold_mirrors(true);
    f.revoke(&visitor).await;
    set(&f.alice, &f.app, "later").await;
    drop(runs);
    let (_, kind, data) = next(&mut stream).await.unwrap();
    assert_eq!(kind, "watch-ended", "{data}");
    assert_eq!(data, json!({ "sub": sub, "reason": "access-lost" }));
}

/// A live view of a visitor its organization admits goes on through what root's group applies
/// before it knows the link, and while the instance moves.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_visitors_live_view_outlasts_what_root_does_not_know_yet() {
    let mut f = Forms::on(Cluster::start_dense(1).await).await;
    let target = f.alice.orgs().create("Target", None, None).await;
    let target = target.unwrap().org_id;
    f.links_in(&target, true).await;

    f.hold_mirrors(true);
    let visitor = f.visitor().await;
    let (mut stream, _sub) = f.watching(&visitor).await;
    // A new organization's entry has the holder judged.
    let _another = org_of(&f.alice).await;
    set(&f.alice, &f.app, "new link").await;
    let (_, kind, data) = next(&mut stream).await.unwrap();
    assert_eq!(
        (kind.as_str(), &data["answer"]),
        ("view-result", &json!("new link"))
    );

    let moving = moves(
        &f.c.nodes,
        f.c.client(0),
        &mut f.pk,
        (&f.app, &target),
        Lag::LetGo,
    )
    .await;
    let _another = org_of(&f.alice).await;
    moving.ends().await;
    f.admitted_soon(&visitor).await;
    set(&f.alice, &f.app, "moved").await;
    let (_, kind, data) = next(&mut stream).await.unwrap();
    assert_eq!(
        (kind.as_str(), &data["answer"]),
        ("view-result", &json!("moved"))
    );
}
