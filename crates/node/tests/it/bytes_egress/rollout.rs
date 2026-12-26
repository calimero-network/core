//! A rolling upgrade: what a call's entry carries waits for the cluster version that brings it,
//! so a node of the release before applies every entry as the others do.

use std::sync::atomic::{AtomicUsize, Ordering};

use calimero_node::idempotency::ttl_ms;

use super::*;

const BEFORE: &str = "1.0.0"; // the newest cluster version a node of the release before supports

/// Makes every node answer a peer's call as a leader of the release before does.
fn previous_leader(w: &World, shape: u8) {
    for cfg in &w.c.configs {
        calimero_node::testing::previous_release_answers(&cfg.data_dir, shape);
    }
}

/// A client on a node that is not the app's leader, so its call is forwarded.
fn off_leader(w: &World, clients: &[Client]) -> usize {
    let leader = w.c.app_leader(&w.app).expect("a leader");
    (0..clients.len()).find(|i| *i != leader).unwrap()
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn forget_call(
    w: &World,
    client: &Client,
    key: Option<&str>,
) -> Result<Value, calimero_client::Error> {
    let args = Some(json!({ "id": w.file }));
    let got = client
        .apps()
        .call(&w.app, "forgetFile", args, key, None, None)
        .await;
    got.map(|v| v.result)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
}

/// A non-member's call that opens a file is refused while a node cannot log its row, with no row
/// and no effect; once every node can, the same call goes and logs it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_call_that_opens_a_file_waits_for_the_cluster_version() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    set(&mut w, true).await;
    for n in 0..2 {
        let e = read_call(&w, &w.carol[0]).await.expect_err("not active");
        assert_eq!(code(&e), (409, "FEATURE_NOT_ACTIVE".to_owned()), "{n}: {e}");
    }
    assert!(log(&w).await.is_empty(), "no row, so no file left unlogged");
    for path in ["export".to_owned(), format!("export/{}", "a".repeat(64))] {
        let req = Request::new(Method::POST, format!("apps/{}/{path}", w.app))
            .json(json!({ "jointAccount": "any" }));
        let sent = w.bob.transport().json(req).await;
        let e = sent.expect_err("a joint export, before a passkey is asked for");
        assert_eq!(
            code(&e),
            (409, "FEATURE_NOT_ACTIVE".to_owned()),
            "{path}: {e}"
        );
    }
    assert_eq!(read_call(&w, &w.bob).await.unwrap(), read_ok(), "a member");
    assert!(log(&w).await.is_empty(), "a member's call is not logged");
    activate(&w.c).await;
    assert_eq!(read_call(&w, &w.carol[0]).await.unwrap(), read_ok());
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
}

/// A page session's key goes unprefixed, as the release before sends it, until the cluster
/// version brings the wrapped key's class; then it carries the page prefix and is classed by the
/// key it wraps.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_page_sessions_key_is_prefixed_only_once_the_cluster_version_brings_it() {
    let mut w = open_with(true, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    set(&mut w, true).await;
    let (page, _console) = member_on_page(&mut w).await;
    let account = Caller::Account {
        account: s(&page.auth().me().await.map(wire).unwrap()["accountId"]),
    };
    let leader = w.c.app_leader(&w.app).expect("a leader");
    let expiry = |key: &str| {
        let node = &w.c.nodes[leader].as_ref().unwrap().node;
        let group = node.hosted(&w.app).expect("the leader hosts the app");
        group.read_local(|m, _| m.component_expiry(&account, key))
    };
    let ttl = ttl_ms(1);
    for (key, kept, version) in [
        ("node:before", "node:before", Some(BEFORE)),
        ("node:after", "page:node:after", None),
    ] {
        if version.is_none() {
            activate(&w.c).await;
        }
        let from = now_ms();
        let args = Some(json!({ "id": w.file }));
        let _ok = page
            .apps()
            .call(&w.app, "forgetFile", args, Some(key), None, None)
            .await
            .unwrap();
        let until = expiry(kept).unwrap_or_else(|| panic!("{kept} is not kept"));
        assert!(
            (from + ttl..=now_ms() + ttl).contains(&until),
            "{kept} expires {until}, which is not class 1's {ttl} ms from {from}"
        );
        let other = if kept == key {
            format!("page:{key}")
        } else {
            key.to_owned()
        };
        assert!(expiry(&other).is_none(), "{other} is kept as well");
    }
}

/// A node that never upgrades holds the cluster version, so the features stay off for everyone.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_node_on_the_release_before_holds_the_cluster_version() {
    let seen = AtomicUsize::new(0);
    let mut w = open_with(true, |cfg| {
        if seen.fetch_add(1, Ordering::SeqCst) == 2 {
            calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
        }
    })
    .await;
    set(&mut w, true).await;
    for _ in 0..5 {
        for n in w.c.nodes.iter().flatten() {
            let _pass = n.node.raise_cluster_version_once().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    }
    for i in 0..3 {
        assert!(!logged_on(&w.c, i), "node {i}");
    }
    let e = read_call(&w, &w.carol[0]).await.expect_err("not active");
    assert_eq!(code(&e), (409, "FEATURE_NOT_ACTIVE".to_owned()), "{e}");
    assert!(log(&w).await.is_empty());
}

/// A non-member's answer from a leader of the release before is judged on what it says: it goes
/// only for a run that reports opening nothing; one that opened a file, one that says nothing
/// (the previous release omits an empty `opened`) and a replay without it are `409`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_leader_of_the_release_before_answers_a_non_member_only_when_it_opened_nothing() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    activate(&w.c).await;
    let i = off_leader(&w, &w.carol);
    let carol = &w.carol[i];
    let _kept = forget_call(&w, carol, Some("seen")).await.unwrap();
    previous_leader(&w, 2);
    let e = read_call(&w, carol).await.expect_err("opened a file");
    assert_eq!(code(&e), (409, "FEATURE_NOT_ACTIVE".to_owned()), "{e}");
    assert!(forget_call(&w, carol, None).await.is_ok(), "opened nothing");
    assert_eq!(read_call(&w, &w.bob).await.unwrap(), read_ok(), "a member");
    previous_leader(&w, 1);
    let e = forget_call(&w, carol, None)
        .await
        .expect_err("says nothing");
    assert_eq!(code(&e), (409, "FEATURE_NOT_ACTIVE".to_owned()), "{e}");
    let e = forget_call(&w, carol, Some("seen"))
        .await
        .expect_err("a replay");
    assert_eq!(code(&e), (409, "FEATURE_NOT_ACTIVE".to_owned()), "{e}");
    previous_leader(&w, 0);
    assert!(
        forget_call(&w, carol, Some("seen")).await.is_ok(),
        "this release's replay"
    );
}

/// A record written before the cluster version brought the rows says nothing of what its run
/// opened, so it is not replayed to a non-member after; one written after is.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_record_from_before_the_cluster_version_is_not_replayed_to_a_non_member() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    set(&mut w, true).await;
    let carol = &w.carol[0];
    let _before = forget_call(&w, carol, Some("before")).await.unwrap();
    let e = forget_call(&w, carol, Some("before"))
        .await
        .expect_err("not active");
    assert!(e.to_string().contains("every node must run"), "{e}");
    activate(&w.c).await;
    let e = forget_call(&w, carol, Some("before"))
        .await
        .expect_err("withheld");
    assert_eq!(code(&e), (409, "FEATURE_NOT_ACTIVE".to_owned()), "{e}");
    assert!(e.to_string().contains("new idempotency key"), "{e}");
    let _after = forget_call(&w, carol, Some("after")).await.unwrap();
    assert!(
        forget_call(&w, carol, Some("after")).await.is_ok(),
        "replayed"
    );
}

/// A call sent under key `k` before the page class applied, retried after as `page:k`, finds its
/// record and is not run again: it opened no file the record says so of, so it is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_page_sessions_retry_across_the_cluster_version_is_not_run_twice() {
    let mut w = open_with(true, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some(BEFORE));
    })
    .await;
    set(&mut w, true).await;
    let (page, _console) = member_on_page(&mut w).await;
    let call = || async {
        let args = Some(json!({ "id": w.file }));
        page.apps()
            .call(&w.app, "forgetFile", args, Some("k"), None, None)
            .await
    };
    let _first = call().await.unwrap();
    activate(&w.c).await;
    let e = call().await.expect_err("replayed, not run again");
    assert_eq!(code(&e), (409, "FEATURE_NOT_ACTIVE".to_owned()), "{e}");
}
