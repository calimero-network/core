//! A file an action reads through a nested view or call, as a non-member who started it, is
//! logged like any other read of that caller.

use super::*;
use std::time::Duration;

use crate::common::sha256_hex;
use crate::harness::poll::{eventually, EVENTUALLY};

/// Starts `readNoted` as `client` with the nested `method`, and waits until the action noted
/// the digest it read: that digest.
async fn noted_by(w: &World, client: &Client, method: &str) -> String {
    let args = json!({ "id": w.file, "method": method });
    let _started = client
        .apps()
        .call(&w.app, "startReadNoted", Some(args), None, None, None)
        .await
        .unwrap();
    eventually(EVENTUALLY, "lastNoted", || async {
        let v = w
            .alice
            .apps()
            .view(
                &w.app,
                "lastNoted",
                None,
                Some(ViewsRequestConsistency::Strong),
                None,
            )
            .await
            .map(|a| a.result)
            .unwrap();
        v.as_str().map(str::to_owned).ok_or(v)
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_action_that_reads_a_file_through_a_nested_view_is_logged() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let noted = noted_by(&w, &w.carol[0], "view").await;
    assert_eq!(noted, sha256_hex(&file_bytes()));
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].bytes, FILE_LEN as u64, "{rows:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_members_action_that_reads_a_file_logs_nothing() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let noted = noted_by(&w, &w.bob, "view").await;
    assert_eq!(noted, sha256_hex(&file_bytes()));
    assert!(log(&w).await.is_empty());
}

const QUIET: Duration = Duration::from_secs(3); // how long a withheld answer is watched for

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_action_whose_nested_call_closed_after_its_run_notes_nothing() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    hold_answers(&w, true);
    let args = json!({ "id": w.file, "method": "call" });
    let carol = w.carol.swap_remove(0);
    let app = w.app.clone();
    let start = tokio::spawn(async move {
        let got = carol
            .apps()
            .call(&app, "startReadNoted", Some(args), None, None, None)
            .await;
        got.map(|a| a.result)
    });
    // Parked: the starting call's answer and the nested call's.
    for _ in 0..200 {
        let parked =
            |c: &calimero_node::Config| calimero_node::testing::parked_call_answers(&c.data_dir);
        if w.c.configs.iter().map(parked).sum::<u32>() >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    set(&mut w, false).await;
    hold_answers(&w, false);
    let _started = start.await.unwrap();
    tokio::time::sleep(QUIET).await;
    let noted = w
        .alice
        .apps()
        .view(
            &w.app,
            "lastNoted",
            None,
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap()
        .result;
    assert!(
        noted.is_null(),
        "the withheld answer reached the action: {noted}"
    );
}
