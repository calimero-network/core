//! A watched view's refresh that the egress log refuses is told to the watcher.

use std::time::Duration;

use super::*;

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
