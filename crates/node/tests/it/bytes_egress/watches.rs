//! A watched view's refresh that the egress log refuses is told to the watcher.

use std::time::Duration;

use super::*;
use crate::harness::poll;

const STARTS: u32 = 2; // the add and one refresh, then every refresh is refused

async fn next(
    s: &mut calimero_client::WatchStream,
    wait: Duration,
) -> Option<(String, String, Value)> {
    tokio::time::timeout(wait, s.frames.next())
        .await
        .ok()
        .flatten()
}

async fn bump(w: &World) {
    let _ok = read_call(w, &w.alice).await.unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refresh_the_log_refuses_is_told_to_the_watcher_once() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_starts_per_minute(&cfg.data_dir, STARTS);
    })
    .await;
    set(&mut w, true).await;
    let carol = &w.carol[0];
    let mut s = carol.watch_stream(&w.app, None).await.unwrap();
    let _added = carol
        .add_watch(&w.app, &s.id, "watchFile", json!({ "id": w.file }), None)
        .await
        .unwrap();
    let mut told = None;
    for _ in 0..4 {
        bump(&w).await;
        if let Some(f) = next(&mut s, Duration::from_secs(3)).await {
            told = Some(f);
            break;
        }
    }
    let (_, kind, data) = told.expect("the refusal is told");
    assert_eq!(kind, "view-result", "{data}");
    assert_eq!(data["error"]["code"], "RATE_LIMITED", "{data}");
    bump(&w).await;
    assert!(
        next(&mut s, Duration::from_secs(3)).await.is_none(),
        "the same refusal is not repeated"
    );
}

/// The refusal is judged like an answer: a watcher signed out while the view waited to run is
/// told only that the watch ended.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_refused_refresh_is_not_told_to_a_watcher_signed_out_meanwhile() {
    // The add takes the only start, so the refresh is refused.
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_starts_per_minute(&cfg.data_dir, 1);
    })
    .await;
    set(&mut w, true).await;
    let carol = &w.carol[0];
    let mut s = carol.watch_stream(&w.app, None).await.unwrap();
    let args = json!({ "id": w.file });
    let account = carol.auth().me().await.unwrap().account_id;
    let holder: usize = s.id.split('.').next().unwrap().parse().unwrap();
    let node = &w.c.nodes[holder - 1].as_ref().unwrap().node;
    let slot = node.watches.runs.slot((
        w.app.clone(),
        "watchFile".to_owned(),
        args.to_string(),
        Some(serde_json::to_string(&Caller::Account { account }).unwrap()),
    ));
    // Held from before the add: its own log row runs the view again.
    let running = slot.lock().await;
    let idle = Arc::strong_count(&slot);
    let _added = carol
        .add_watch(&w.app, &s.id, "watchFile", args.clone(), None)
        .await
        .unwrap();
    let releases = || async {
        let log = w.alice.apps().bytes_egress_log(&w.app, None, None).await;
        log.unwrap().totals.rows
    };
    let added = releases().await;
    bump(&w).await;
    poll::until(poll::EVENTUALLY, "the view waits to run", || {
        Arc::strong_count(&slot) > idle
    })
    .await;
    let elsewhere = w.c.client(1);
    elsewhere.use_session(carol.session().await.unwrap()).await;
    let _r = elsewhere.auth().logout().await.unwrap();
    drop(running);
    let (_, kind, data) = next(&mut s, poll::EVENTUALLY).await.expect("a frame");
    assert_eq!(kind, "watch-ended", "{data}");
    assert_eq!(data["reason"], "access-lost", "{data}");
    assert_eq!(releases().await, added, "the log refused the refresh");
}
