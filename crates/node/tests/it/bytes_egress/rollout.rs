//! A rolling upgrade: what a call's entry carries waits for the cluster version that brings it,
//! so a node of the release before applies every entry as the others do.

use calimero_node::idempotency::ttl_ms;

use super::*;

const BEFORE: &str = "1.0.0"; // the newest cluster version a node of the release before supports

/// Every node of `w` advertises `version`, or this build's.
fn advertise(w: &World, version: Option<&str>) {
    for url in &w.c.urls {
        calimero_node::testing::advertise_cluster_version(url, version);
    }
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
    assert_eq!(read_call(&w, &w.bob).await.unwrap(), read_ok(), "a member");
    assert!(log(&w).await.is_empty(), "a member's call is not logged");
    advertise(&w, None);
    assert_eq!(read_call(&w, &w.carol[0]).await.unwrap(), read_ok());
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
}

/// A page session's key is classed by its own prefix until the cluster version brings the
/// wrapped key's class, then by the key it wraps.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_page_sessions_key_is_classed_past_its_prefix_once_the_cluster_version_brings_it() {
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
        group.read_local(|m, _| m.component_expiry(&account, &format!("page:{key}")))
    };
    for (key, class, version) in [("node:before", 0, Some(BEFORE)), ("node:after", 1, None)] {
        advertise(&w, version);
        let from = now_ms();
        let args = Some(json!({ "id": w.file }));
        let _ok = page
            .apps()
            .call(&w.app, "forgetFile", args, Some(key), None)
            .await
            .unwrap();
        let until = expiry(key).unwrap_or_else(|| panic!("{key} is not kept"));
        let ttl = ttl_ms(class);
        assert!(
            (from + ttl..=now_ms() + ttl).contains(&until),
            "{key} expires {until}, which is not class {class}'s {ttl} ms from {from}"
        );
    }
}
