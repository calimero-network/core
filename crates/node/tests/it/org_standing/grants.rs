//! Who reaches an app is judged on the app's record in its organization's own group, on every
//! route, whatever root's mirror of it shows.

use super::streams::{next, presence, publish, publish_on, set, silent, watching};
use super::*;

/// The statuses Bob's requests are refused with: a view, a call, a read of the presence, an event
/// stream and a live view's.
async fn refusals(p: &Placed) -> Vec<Option<u16>> {
    let status = |e: Error| match e {
        Error::Api { status, .. } => status,
        other => panic!("{other:?}"),
    };
    let (key, bob, app) = (json!({ "key": "k" }), &p.bob, p.app.as_str());
    vec![
        p.strong(bob, app, "get", key).await.err().map(status),
        call_once(bob, app, "set", json!({ "key": "k", "value": "v" }))
            .await
            .err()
            .map(status),
        bob.apps().presence_get(app).await.err().map(status),
        bob.events(app, 0).await.err().map(status),
        bob.watch_stream(app, None).await.err().map(status),
    ]
}

async fn grant(p: &Placed, grants: Value) {
    let _ok = p.alice.apps().access(&p.app, typed(grants)).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_grant_taken_back_holds_on_every_route() {
    let p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    assert_eq!(refusals(&p).await, [None; 5]);
    let mut open = presence(&p.bob, &p.app).await;
    p.hold_mirrors(true);
    grant(&p, json!([])).await;
    assert_eq!(refusals(&p).await, [Some(404); 5]);
    publish(&p.alice, &p.app, 1).await;
    assert_eq!(next(&mut open).await, None, "the stream ends");
    p.hold_mirrors(false);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_new_grant_holds_on_every_route() {
    let p = Placed::start(0, "fixture-kv", Reach::Nobody, "member").await;
    assert_eq!(refusals(&p).await, [Some(404); 5]);
    p.hold_mirrors(true);
    grant(&p, json!([{ "kind": "org" }])).await;
    assert_eq!(refusals(&p).await, [None; 5]);
    p.hold_mirrors(false);
}

/// Bob reads only in the team the app now belongs to.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_read_only_row_counts_from_the_grant_that_names_its_team() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    p.team_row("readOnly").await;
    assert_eq!(refusals(&p).await, [None; 5]);
    p.hold_mirrors(true);
    grant(&p, json!([{ "kind": "team", "team": p.team }])).await;
    assert_eq!(refusals(&p).await, [None, Some(403), None, None, None]);
    p.hold_mirrors(false);
}

/// The releases an organization approves count for a session's own node, and its open streams.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_approval_holds_from_its_answer_on() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let mut open = presence(&p.bob, &p.app).await;
    let (orgs, running) = (p.alice.orgs(), p.node(p.entry).own_release());
    let another = orgs.release_approval(&p.org, "9.0.0", None, Some(&mut p.a));
    let _ok = another.await.unwrap();
    p.hold_mirrors(true);
    let withdrawn = orgs.release_approval(&p.org, &running, Some(false), Some(&mut p.a));
    let _ok = withdrawn.await.unwrap();
    assert_eq!(refusals(&p).await, [Some(401); 5]);
    publish_on(p.node(p.entry), &p.app, 1);
    assert_eq!(next(&mut open).await, None, "the stream ends");
    p.hold_mirrors(false);
}

/// While the entry node cannot see where the app moved to, a "no" of its older copies ends no
/// live view.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_live_view_outlasts_its_apps_move() {
    let mut p = Placed::start(0, "fixture-kv", Reach::Org, "member").await;
    let entry = Arc::clone(p.node(p.entry));
    let target = loop {
        let target = org_of(&p.alice).await;
        join(&p.alice, &mut p.a, &p.bob, &target).await;
        until(EVENTUALLY, "the entry node holds the target", || {
            (entry.org_of(&target)).is_some_and(|o| o.role(&p.bob_id).is_some())
        })
        .await;
        if !entry.leads_org(&target) {
            break target;
        }
    };
    let (mut stream, _sub) = watching(&p).await;
    set(&p.alice, &p.app, "before").await;
    assert_eq!(next(&mut stream).await.unwrap().2["answer"], "before");

    p.hold_mirrors(true);
    let held = Held::new(&entry, entry.sys(|s| s.tenant_groups[&target]));
    p.move_to(&target).await;
    p.remove().await;
    // A new organization's entry has the holder judged.
    let _another = org_of(&p.alice).await;
    silent(&mut stream).await;
    drop(held);
    p.hold_mirrors(false);
    set(&p.alice, &p.app, "after").await;
    assert_eq!(next(&mut stream).await.unwrap().2["answer"], "after");
}
