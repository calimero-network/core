//! A watch's refresh is logged for its own caller: no other watch's run answers it.

use std::collections::BTreeMap;
use std::time::Duration;

use super::*;

const MEMBER_WATCHES: usize = 2; // members whose runs are at hand when the non-member's refresh comes
const CONSOLE_WATCHES: usize = 6; // refreshes race, so more of them run ahead of the page's

/// The streams the log holds, by caller.
async fn streams_by(w: &World) -> BTreeMap<String, u64> {
    let mut by = BTreeMap::new();
    for row in log(w).await {
        *by.entry(row.by).or_default() += row.count;
    }
    by
}

/// Waits until each of `who` has `streams` streams logged, and returns what every caller has then.
async fn until_streams(w: &World, who: &[&str], streams: u64) -> BTreeMap<String, u64> {
    let mut by = streams_by(w).await;
    for _ in 0..40 {
        if who.iter().all(|a| by.get(*a) == Some(&streams)) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        by = streams_by(w).await;
    }
    by
}

async fn account_of(client: &Client) -> String {
    let me = client.auth().me().await.map(wire).unwrap();
    format!("account:{}", s(&me["accountId"]))
}

async fn watch(client: &Client, w: &World) -> calimero_client::WatchStream {
    let s = client.watch_stream(&w.app, None).await.unwrap();
    let args = json!({ "id": w.file });
    let _added = client
        .add_watch(&w.app, &s.id, "watchCounted", args, None)
        .await
        .unwrap();
    s
}

async fn bump(w: &World) {
    let _ok = read_call(w, &w.alice).await.unwrap();
}

/// A member's console watches take no log, and the same account's page watch of the same view
/// must still be logged by its refresh, whichever refresh runs first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_page_watch_is_logged_though_the_same_accounts_console_watches_ran_first() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, console) = member_on_page(&mut w).await;
    let dave = account_of(&console).await;
    let mut watches = Vec::new();
    for _ in 0..CONSOLE_WATCHES {
        watches.push(watch(&console, &w).await);
    }
    watches.push(watch(&page, &w).await);
    let by = until_streams(&w, &[&dave], 1).await;
    assert_eq!(by[&dave], 1, "the page watch's add: {by:?}");
    bump(&w).await;
    let by = until_streams(&w, &[&dave], 2).await;
    assert_eq!(by[&dave], 2, "the page watch's refresh: {by:?}");
}

/// A member's refresh of a view takes no log; a non-member's refresh of the same view at the same
/// state must still be logged, not answered with the member's run.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_watch_is_logged_though_a_members_run_of_the_view_is_at_hand() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let carol = account_of(&w.carol[0]).await;
    let mut watches = Vec::new();
    for _ in 0..MEMBER_WATCHES {
        watches.push(watch(&w.alice, &w).await);
    }
    watches.push(watch(&w.carol[0], &w).await);
    let by = until_streams(&w, &[&carol], 1).await;
    assert_eq!(by[&carol], 1, "the add: {by:?}");
    // One run a second: the refreshes come one after another, each at the same state until
    // someone is logged, so a later one finds an earlier one's run at hand.
    for r in w.c.nodes.iter().flatten() {
        r.node.watches.runs.set_per_sec(1);
    }
    bump(&w).await;
    let by = until_streams(&w, &[&carol], 2).await;
    assert_eq!(by[&carol], 2, "the refresh: {by:?}");
}
