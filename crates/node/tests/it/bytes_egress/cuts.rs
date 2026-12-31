//! A stream in progress is cut when egress turns off or cannot be confirmed.

use std::time::Duration;

use calimero_node::node::DEFAULT_SYS_READ_LEASE as LEASE;

use super::*;
use crate::harness::poll::{until, EVENTUALLY};

/// Opens a stream of the big file `BIG_PARTS` times on `client` without reading its body.
async fn open_big(w: &World, client: &Client, file: &str) -> reqwest::Response {
    let parts = vec![json!({ "id": file }); BIG_PARTS];
    let req = Request::new(Method::POST, format!("apps/{}/views", w.app))
        .json(json!({ "method": "streamParts", "args": { "parts": parts } }));
    client.transport().send(req).await.unwrap()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn turning_egress_off_cuts_a_non_members_stream_in_progress_and_not_a_members() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let mut outsider = open_big(&w, &w.carol[0], &file).await;
    let mut member = open_big(&w, &w.bob, &file).await;
    let first = outsider.chunk().await.unwrap().unwrap();
    let _first_member = member.chunk().await.unwrap().unwrap();
    set(&mut w, false).await;
    let (rest, whole) = drain(outsider).await;
    assert!(!whole, "the non-member's stream ended whole");
    assert!(
        first.len() + rest < BIG_PARTS * BIG_LEN,
        "the non-member received {} bytes",
        first.len() + rest
    );
    let (rest, whole) = drain(member).await;
    assert!(
        whole && rest > BIG_PARTS * BIG_LEN - (1 << 20),
        "{rest} {whole}"
    );
}

/// Waits until the node `dir` belongs to let nothing go for longer than `pause`: how many pieces
/// it let go until then.
async fn paused(dir: &std::path::Path, pause: Duration) -> u64 {
    let sent = || calimero_node::testing::egress_sent(dir);
    until(EVENTUALLY, "the stream waits for its reader", || {
        sent().is_some_and(|(_, last)| last.elapsed() > pause)
    })
    .await;
    sent().unwrap().0
}

/// Under the default access-check lease, a stream resumed after egress turned off is cut before
/// its next piece.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_resumed_after_egress_turned_off_is_cut() {
    let mut w = open_with(true, |cfg| cfg.sys_read_lease = LEASE).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let dir = w.c.configs[0].data_dir.clone();
    let mut outsider = open_big(&w, &w.carol[0], &file).await;
    let _first = outsider.chunk().await.unwrap().unwrap();
    set(&mut w, false).await;
    let sent = paused(&dir, LEASE).await;
    let (_, whole) = drain(outsider).await;
    assert!(!whole, "the non-member's stream ended whole");
    let after = calimero_node::testing::egress_sent(&dir).unwrap().0;
    assert_eq!(after, sent, "pieces let go after the pause");
}

/// A reader that pauses for longer than the grace gets the rest while egress stays on.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_stream_paused_past_the_grace_ends_whole_while_egress_is_on() {
    let grace = Duration::from_secs(1);
    let mut w = open_with(true, |cfg| {
        cfg.sys_read_lease = LEASE;
        calimero_node::testing::egress_grace(&cfg.data_dir, grace);
    })
    .await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let dir = w.c.configs[0].data_dir.clone();
    let mut outsider = open_big(&w, &w.carol[0], &file).await;
    let first = outsider.chunk().await.unwrap().unwrap().len();
    let _sent = paused(&dir, grace).await;
    let (rest, whole) = drain(outsider).await;
    assert!(whole && first + rest >= BIG_PARTS * BIG_LEN, "{rest}");
}

/// A stream's re-check that cannot be answered for a moment (its node lags on system state)
/// is not a turn-off: the stream goes on and ends whole once the node catches up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn one_failed_re_check_does_not_cut_a_non_members_stream() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let mut outsider = open_big(&w, &w.carol[behind], &file).await;
    let mut received = outsider.chunk().await.unwrap().unwrap().len();

    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _noise = w.alice.orgs().create("Noise", None, None).await.unwrap();
    let until = tokio::time::Instant::now() + Duration::from_millis(1200);
    let mut cut = false;
    // A read waits while the node has no answer, so the time to catch up ends it.
    while let Ok(read) = tokio::time::timeout_at(until, outsider.chunk()).await {
        match read {
            Ok(Some(chunk)) => received += chunk.len(),
            Ok(None) => break,
            Err(_) => {
                cut = true;
                break;
            }
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    assert!(
        !cut,
        "cut after {received} bytes by a check it could not answer"
    );
    let (rest, whole) = drain(outsider).await;
    assert!(
        whole && received + rest >= BIG_PARTS * BIG_LEN,
        "{received} {rest}"
    );
}

/// A check that stays unanswered is not a turn-off either, but it does not keep a stream going
/// for ever: past the grace the stream is cut. The tuned grace (1 s), not the 5 s default, bounds
/// when the node cut it; the client sees the cut only after reading the megabytes the socket
/// buffers already hold, at a pace the test's own sleep and the machine's load set, so the bound
/// is on the node's cut, not on the client's read.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_re_check_unanswered_past_the_grace_cuts_a_non_members_stream() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_grace(&cfg.data_dir, std::time::Duration::from_secs(1));
    })
    .await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let mut outsider = open_big(&w, &w.carol[behind], &file).await;
    let _first = outsider.chunk().await.unwrap().unwrap();

    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _noise = w.alice.orgs().create("Noise", None, None).await.unwrap();
    let began = std::time::Instant::now();
    let mut cut = false;
    while began.elapsed() < std::time::Duration::from_secs(20) {
        match outsider.chunk().await {
            Ok(Some(_)) => tokio::time::sleep(std::time::Duration::from_millis(10)).await,
            Ok(None) => break,
            Err(_) => {
                cut = true;
                break;
            }
        }
    }
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    assert!(
        cut,
        "not cut after {:?} without a confirmation",
        began.elapsed()
    );
    let cut_at = calimero_node::testing::egress_unconfirmed_cut_at(&dir)
        .expect("the stream was cut for another reason than an unconfirmed egress");
    let after = cut_at.saturating_duration_since(began);
    assert!(
        after < std::time::Duration::from_millis(2500),
        "the node cut the stream {after:?} after its checks could no longer be answered"
    );
}

/// Reads what is left of `outsider`, after a change that ends egress, and asserts it ended
/// without its trailer.
async fn assert_cut(outsider: reqwest::Response, first: usize) {
    let (rest, whole) = drain(outsider).await;
    assert!(!whole, "the non-member's stream ended whole");
    assert!(
        first + rest < BIG_PARTS * BIG_LEN,
        "the non-member received {} bytes",
        first + rest
    );
}

/// Moving the app to another organization ends the owner's consent, so a non-member's stream in
/// progress is cut.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn moving_the_app_cuts_a_non_members_stream_in_progress() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let mut outsider = open_big(&w, &w.carol[0], &file).await;
    let first = outsider.chunk().await.unwrap().unwrap().len();
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    assert_cut(outsider, first).await;
}

/// An upgrade to a release that declares no egress cuts a non-member's stream in progress.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_that_declares_no_egress_cuts_a_non_members_stream_in_progress() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let file = big_file(&w).await;
    let mut outsider = open_big(&w, &w.carol[0], &file).await;
    let first = outsider.chunk().await.unwrap().unwrap().len();
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component_without_public_views("fixture-files");
    let plain = common::mpk_parts(PACKAGE, "1.1.0", Some(&wasm), None, "0.1.0", &key);
    let _ok = w
        .alice
        .packages()
        .upload(plain, Some(&w.org))
        .await
        .unwrap();
    let up = w
        .alice
        .apps()
        .upgrade(
            &w.app,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    assert_cut(outsider, first).await;
}

/// A member's stream on the app's own page is inside: an upgrade to a release that declares no
/// egress does not cut it, and it ends whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_that_declares_no_egress_does_not_cut_a_members_stream_on_the_apps_own_page() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (page, _console) = member_on_page(&mut w).await;
    let file = big_file(&w).await;
    let mut open = open_big(&w, &page, &file).await;
    assert_eq!(open.status().as_u16(), 200);
    let first = open.chunk().await.unwrap().unwrap().len();
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component_without_public_views("fixture-files");
    let plain = common::mpk_parts(PACKAGE, "1.1.0", Some(&wasm), None, "0.1.0", &key);
    let _ok = w
        .alice
        .packages()
        .upload(plain, Some(&w.org))
        .await
        .unwrap();
    let up = w
        .alice
        .apps()
        .upgrade(
            &w.app,
            typed(json!({ "version": "1.1.0" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap();
    assert_eq!(up["status"], "ok", "{up}");
    let (rest, whole) = drain(open).await;
    assert!(
        whole && first + rest >= BIG_PARTS * BIG_LEN,
        "{first} {rest} {whole}"
    );
}

/// The owner's switch does not govern a member's stream, on the app's own page or off it:
/// turning it off does not cut one in progress, which ends whole.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn turning_egress_off_does_not_cut_a_members_stream_on_the_apps_own_page() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, _console) = member_on_page(&mut w).await;
    let file = big_file(&w).await;
    let mut open = open_big(&w, &page, &file).await;
    assert_eq!(open.status().as_u16(), 200);
    let first = open.chunk().await.unwrap().unwrap().len();
    set(&mut w, false).await;
    let (rest, whole) = drain(open).await;
    assert!(
        whole && first + rest >= BIG_PARTS * BIG_LEN,
        "{first} {rest} {whole}"
    );
}
