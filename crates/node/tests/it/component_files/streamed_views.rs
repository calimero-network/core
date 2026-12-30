//! Views that answer a stream of byte parts, through the files fixture: the answer is the
//! record, the bytes of the named ranges and a trailer, read through the client's helper.

use super::*;

use calimero_client::testing::once;
use calimero_client::{Request, StreamedView};
use calimero_node::node::ViewRequest;
use reqwest::Method;

use super::bytes_bodies::{shared_app, BODY_MAX};
use crate::common::code;

const MAX_STREAMS_PER_ACCOUNT: usize = 4; // the node's share of streams for one account
const TWO_SEGMENTS: usize = BODY_MAX + MIB; // a segment is 16 MiB: the second is a short one
const SMALL_FILE: usize = 100_000; // bytes of a file whose one segment is that long

/// What a stream of `parts` of the view `streamParts` delivered to a client, and what reached
/// its writer on the way.
pub(super) async fn streamed(
    client: &Client,
    app: &str,
    parts: Value,
    min_index: Option<u64>,
) -> (calimero_client::Result<StreamedView>, Vec<u8>) {
    let mut out = Vec::new();
    let got = client
        .view_stream_to(
            app,
            "streamParts",
            &json!({ "parts": parts }),
            min_index,
            &mut out,
        )
        .await;
    (got, out)
}

pub(super) fn whole(id: &str) -> Value {
    json!({ "id": id })
}

pub(super) fn ranged(id: &str, start: u64, end: u64) -> Value {
    json!({ "id": id, "start": start.to_string(), "end": end.to_string() })
}

impl Fixture {
    /// Keeps `len` bytes of `seed`'s stream as a file, sent as a call's byte body.
    pub(super) async fn kept_body(&self, len: usize, seed: u64) -> (String, u64) {
        let r = self
            .body_call(0, "putBody", None, stream(len, seed))
            .await
            .unwrap();
        (r.result.as_str().unwrap().to_owned(), r.index)
    }

    pub(super) async fn node_applied(&self, i: usize, index: u64) {
        applied_on(self, i, index).await;
    }
}

fn is_error(e: &calimero_client::Error, status: u16, want: &str) {
    assert_eq!(code(e), (status, want.to_owned()), "{e}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn three_bodies_stream_back_byte_identical_from_a_follower() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let ((a, _), (b, _), (c, index)) = (
        f.kept_body(BODY_MAX, 1).await,
        f.kept_body(BODY_MAX, 2).await,
        f.kept_body(8 * MIB, 3).await,
    );
    let follower = (f.leader() + 1) % 3;
    f.node_applied(follower, index).await;
    let want = [stream(BODY_MAX, 1), stream(BODY_MAX, 2), stream(8 * MIB, 3)].concat();
    let (got, out) = streamed(
        &f.clients[follower],
        &f.app,
        json!([whole(&a), whole(&b), whole(&c)]),
        None,
    )
    .await;
    let done = got.unwrap();
    assert_eq!(out.len(), 40 * MIB);
    assert_eq!(out, want);
    assert_eq!(done.size, want.len() as u64);
    assert_eq!(
        hex::encode(done.sha256),
        sha256_hex(&want),
        "the trailer hashes what was sent"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_range_inside_one_part_and_a_range_across_parts_send_exactly_those_bytes() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (big, _, _) = f.put(BODY_MAX + MIB, 7).await;
    let (small, index) = f.kept_body(5000, 8).await;
    f.node_applied(1, index).await;
    let (whole_big, whole_small) = (stream(BODY_MAX + MIB, 7), stream(5000, 8));
    let edge = BODY_MAX as u64;
    let cases = [
        (
            vec![ranged(&small, 100, 200)],
            whole_small[100..200].to_vec(),
        ),
        (
            vec![ranged(&big, edge - 5, edge + 5)],
            whole_big[BODY_MAX - 5..BODY_MAX + 5].to_vec(),
        ),
        (
            vec![
                ranged(&small, 4990, 5000),
                whole(&small),
                ranged(&big, 0, 3),
            ],
            [&whole_small[4990..], &whole_small[..], &whole_big[..3]].concat(),
        ),
    ];
    for (parts, want) in cases {
        let (got, out) = streamed(&f.clients[1], &f.app, json!(parts), None).await;
        assert_eq!(got.unwrap().size, want.len() as u64, "{parts:?}");
        assert_eq!(out, want, "{parts:?}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_ref_the_app_does_not_hold_and_bad_part_lists_are_refused_before_any_byte() {
    let f = start().await;
    let (small, index) = f.kept_body(5000, 9).await;
    f.node_applied(1, index).await;
    let strange = "ab".repeat(32);
    let bad = [
        (json!([whole(&strange)]), "no such file"),
        (json!([whole(&small), whole(&strange)]), "no such file"),
        (json!([]), "at least one part"),
        (json!(vec![whole(&small); 1025]), "too many stream parts"),
        (json!([ranged(&small, 7, 7)]), "empty, inverted or past"),
        (json!([ranged(&small, 9, 3)]), "empty, inverted or past"),
        (json!([ranged(&small, 0, 5001)]), "empty, inverted or past"),
        (
            json!([ranged(&small, u64::MAX - 1, u64::MAX)]),
            "empty, inverted or past",
        ),
    ];
    for (parts, why) in bad {
        let (got, out) = streamed(&f.clients[1], &f.app, parts.clone(), None).await;
        let e = got.unwrap_err();
        assert_eq!(code(&e), (422, "APP_ERROR".to_owned()), "{e}");
        assert!(e.to_string().contains(why), "{parts}: {e}");
        assert!(out.is_empty(), "{parts}");
    }
    let (got, _) = streamed(
        &f.clients[1],
        &f.app,
        json!(vec![whole(&small); 1024]),
        None,
    )
    .await;
    assert_eq!(got.unwrap().size, 1024 * 5000);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_missing_on_the_serving_node_is_fetched_from_a_peer() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, index) = f.kept_body(3 * MIB, 11).await;
    let follower = (f.leader() + 1) % 3;
    f.node_applied(follower, index).await;
    let segment = f.segments_of(&id)[0].clone();
    f.node(follower).engine.delete_segment(&segment).unwrap();
    let (got, out) = streamed(&f.clients[follower], &f.app, json!([whole(&id)]), None).await;
    got.unwrap();
    assert_eq!(out, stream(3 * MIB, 11));
}

/// The only node that stores a segment serves it once its install of a snapshot ends. It answers
/// `503` when that takes longer than a request may wait, never that it has no such bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_installs_a_snapshot_serves_its_segments_after() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, index) = f.kept_body(3 * MIB, 12).await;
    for i in 0..3 {
        f.node_applied(i, index).await;
    }
    let segment = f.segments_of(&id)[0].clone();
    let (reader, holder) = (f.leader(), (f.leader() + 1) % 3);
    for i in (0..3).filter(|i| *i != holder) {
        f.node(i).engine.delete_segment(&segment).unwrap();
    }
    let g = f.node(holder).hosted(&f.app).unwrap();
    let installing = g.hold_state();
    f.node(holder).set_request_wait(Duration::from_millis(200));
    let named = serde_json::to_vec(&json!({ "hash": id })).unwrap();
    let path = format!("internal/segment/{segment}");
    for (method, path, body) in [
        (Method::POST, "internal/blob/get", named),
        (Method::GET, path.as_str(), Vec::new()),
    ] {
        let status = as_node(&f, reader, holder, method, path, body).await;
        assert_eq!(status, 503, "{path}");
    }
    f.node(holder).set_request_wait(Duration::from_secs(20));
    let ends = async {
        tokio::time::sleep(Duration::from_secs(1)).await;
        drop(installing);
    };
    let parts = json!([whole(&id)]);
    let read = streamed(&f.clients[reader], &f.app, parts, None);
    let ((got, out), ()) = tokio::join!(read, ends);
    got.unwrap();
    assert_eq!(out, stream(3 * MIB, 12));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_segment_no_node_can_supply_cuts_the_stream_after_the_authentic_prefix() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let ((good, _), (spoiled, index)) = (f.kept_body(4000, 21).await, f.kept_body(4000, 22).await);
    let segment = f.segments_of(&spoiled)[0].clone();
    f.node_applied(1, index).await;
    for i in 0..3 {
        let mut stored = f.node(i).engine.get_segment(&segment).unwrap().unwrap();
        stored[0] ^= 1;
        f.node(i).engine.put_segment(&segment, &stored).unwrap();
    }
    let (got, out) = streamed(
        &f.clients[1],
        &f.app,
        json!([whole(&good), whole(&spoiled)]),
        None,
    )
    .await;
    got.unwrap_err();
    assert_eq!(
        out,
        stream(4000, 21),
        "only what was checked reached the client"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn min_index_ahead_of_the_node_is_not_caught_up_and_one_it_has_applied_streams() {
    let f = start().await;
    let (id, index) = f.kept_body(5000, 31).await;
    let (got, out) = once(streamed(
        &f.clients[1],
        &f.app,
        json!([whole(&id)]),
        Some(index + 1_000),
    ))
    .await;
    is_error(&got.unwrap_err(), 503, "NOT_CAUGHT_UP");
    assert!(out.is_empty());
    let (got, out) = streamed(&f.clients[1], &f.app, json!([whole(&id)]), Some(index)).await;
    got.unwrap();
    assert_eq!(out, stream(5000, 31));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_caller_who_may_not_call_the_view_gets_no_bytes() {
    let f = start().await;
    let (bob, _bob_id, _org, app) = shared_app(&f).await;
    let (id, index) = {
        let r = f.clients[0]
            .call_with_body(&app, "putBody", &json!({}), None, stream(5000, 41))
            .await
            .unwrap();
        (r.result.as_str().unwrap().to_owned(), r.index)
    };
    f.until("the shared app's replica applied the body's call", || {
        f.c.applied_on(1, &app) >= index
    })
    .await;
    let (got, out) = streamed(&bob, &app, json!([whole(&id)]), None).await;
    got.unwrap();
    assert_eq!(out, stream(5000, 41), "a member is served");
    let (carol, _pk) = signed_up(&f.c, 2, "carol").await;
    let stranger = f.c.client(1);
    for who in [&carol, &stranger] {
        let ordinary = who
            .apps()
            .view(&app, "readFile", Some(json!({ "id": id })), None, None)
            .await
            .unwrap_err();
        let (got, out) = streamed(who, &app, json!([whole(&id)]), None).await;
        let e = got.unwrap_err();
        assert!(
            matches!(e, calimero_client::Error::Api { status, .. } if status >= 400),
            "{e}"
        );
        assert_eq!(e.code(), ordinary.code(), "{e}");
        assert!(out.is_empty());
    }
}

/// Opens `parts` of the view `method` on `client` and answers the response without reading its body.
async fn open_view(client: &Client, app: &str, method: &str, parts: &Value) -> reqwest::Response {
    let req = Request::new(Method::POST, format!("apps/{app}/views"))
        .json(json!({ "method": method, "args": { "parts": parts } }));
    client.transport().send(req).await.unwrap()
}

async fn open_stream(client: &Client, app: &str, parts: &Value) -> reqwest::Response {
    open_view(client, app, "streamParts", parts).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn one_account_holds_only_its_share_of_streams_and_another_still_gets_one() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, index) = f.kept_body(BODY_MAX, 51).await;
    f.node_applied(1, index).await;
    let parts = json!(vec![whole(&id); 3]);
    let mut held = Vec::new();
    for _ in 0..MAX_STREAMS_PER_ACCOUNT {
        let resp = open_stream(&f.clients[1], &f.app, &parts).await;
        assert_eq!(resp.status().as_u16(), 200);
        held.push(resp);
    }
    let refused = open_stream(&f.clients[1], &f.app, &parts).await;
    assert_eq!(refused.status().as_u16(), 429);
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["error"], "RATE_LIMITED");
    let (bob, _bob_id, _org, shared) = shared_app(&f).await;
    let (shared_id, shared_index) = {
        let r = f.clients[0]
            .call_with_body(&shared, "putBody", &json!({}), None, stream(5000, 52))
            .await
            .unwrap();
        (r.result.as_str().unwrap().to_owned(), r.index)
    };
    f.until("the shared app's replica applied the body's call", || {
        f.c.applied_on(1, &shared) >= shared_index
    })
    .await;
    let (got, out) = streamed(&bob, &shared, json!([whole(&shared_id)]), None).await;
    got.unwrap();
    assert_eq!(out, stream(5000, 52), "another account is served");
    drop(held);
    let mut freed = false;
    for _ in 0..100 {
        let resp = open_stream(&f.clients[1], &f.app, &json!([whole(&id)])).await;
        if resp.status().as_u16() == 200 {
            freed = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(freed, "the slots of the clients that left were not freed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_stream_shares_follow_the_cluster_s_quota_and_a_lowered_one_cuts_no_stream() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, index) = f.kept_body(BODY_MAX, 54).await;
    f.node_applied(1, index).await;
    let parts = json!(vec![whole(&id); 3]);
    let open = || open_stream(&f.clients[1], &f.app, &parts);
    f.set_byte_caps(json!({ "maxViewStreamsPerAccount": 2 }))
        .await;
    let mut held = vec![open().await, open().await];
    let refused = open().await;
    assert_eq!(refused.status().as_u16(), 429, "the lowered share of 2");
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["details"]["retryAfter"], json!(1), "{body}");

    f.set_byte_caps(json!({ "maxViewStreamsPerAccount": 1 }))
        .await;
    let chunk = held[0].chunk().await.unwrap();
    assert!(
        chunk.is_some_and(|c| !c.is_empty()),
        "an admitted stream goes on"
    );
    assert_eq!(
        open().await.status().as_u16(),
        429,
        "the next is refused at 1"
    );

    f.set_byte_caps(json!({ "maxViewStreamsPerAccount": 4 }))
        .await;
    for _ in 0..2 {
        let more = open().await;
        assert_eq!(more.status().as_u16(), 200, "a raised share admits more");
        held.push(more);
    }
    assert_eq!(open().await.status().as_u16(), 429, "4 are held");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_reader_that_takes_no_bytes_is_dropped_and_its_slot_serves_another_stream() {
    let f = start_with(
        Cluster::start_with(3, |cfg| {
            more_time(cfg);
            calimero_node::testing::view_stream_limits(
                &cfg.data_dir,
                Duration::from_secs(1),
                Duration::from_secs(600),
            );
        })
        .await,
    )
    .await;
    let (id, index) = f.kept_body(BODY_MAX, 53).await;
    f.node_applied(1, index).await;
    let parts = json!(vec![whole(&id); 3]);
    let mut stalled = Vec::new();
    for _ in 0..MAX_STREAMS_PER_ACCOUNT {
        stalled.push(open_stream(&f.clients[1], &f.app, &parts).await);
    }
    let refused = open_stream(&f.clients[1], &f.app, &parts).await;
    assert_eq!(
        refused.status().as_u16(),
        429,
        "the account is at its share"
    );
    let mut served = false;
    for _ in 0..100 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let (got, out) = streamed(&f.clients[1], &f.app, json!([whole(&id)]), None).await;
        if got.is_ok() {
            assert_eq!(out.len(), BODY_MAX);
            served = true;
            break;
        }
    }
    assert!(served, "a stalled reader kept its slots");
    drop(stalled);
}

/// Reads a stream's body at about `rate` bytes a second, as far as it goes: the bytes, how long
/// that took and whether the body ended cleanly rather than in a transport error.
async fn read_at(mut resp: reqwest::Response, rate: f64) -> (Vec<u8>, Duration, bool) {
    let (start, mut body) = (std::time::Instant::now(), Vec::new());
    let clean = loop {
        match resp.chunk().await {
            Ok(Some(chunk)) => body.extend_from_slice(&chunk),
            Ok(None) => break true,
            Err(_) => break false,
        }
        let due = start + Duration::from_secs_f64(body.len() as f64 / rate);
        tokio::time::sleep_until(due.into()).await;
    };
    (body, start.elapsed(), clean)
}

fn ends_with_trailer(body: &[u8], len: usize, seed: u64) -> bool {
    let trailer = hex::decode(sha256_hex(&stream(len, seed))).unwrap();
    body.len() > len && body.ends_with(&trailer)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_but_steady_reader_takes_a_whole_segment_though_it_takes_longer_than_the_idle_time()
{
    let f = start_with(
        Cluster::start_with(3, |cfg| {
            more_time(cfg);
            let limits = (Duration::from_millis(500), Duration::from_secs(600));
            calimero_node::testing::view_stream_limits(&cfg.data_dir, limits.0, limits.1);
        })
        .await,
    )
    .await;
    let up = f.upload(0, TWO_SEGMENTS, 55).await.unwrap();
    let id = up["id"].as_str().unwrap().to_owned();
    f.node_applied(1, up["index"].as_u64().unwrap()).await;
    let resp = open_stream(&f.clients[1], &f.app, &json!([whole(&id)])).await;
    assert_eq!(resp.status().as_u16(), 200);
    let (body, took, clean) = read_at(resp, (8 * MIB) as f64).await;
    assert!(clean, "a steady reader's body ended in an error");
    assert!(
        ends_with_trailer(&body, TWO_SEGMENTS, 55),
        "cut after {took:?}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_past_its_deadline_is_cut_and_its_slots_serve_others() {
    let f = start_with(
        Cluster::start_with(3, |cfg| {
            more_time(cfg);
            let limits = (Duration::from_secs(1), Duration::from_secs(2));
            calimero_node::testing::view_stream_limits(&cfg.data_dir, limits.0, limits.1);
        })
        .await,
    )
    .await;
    let (id, index) = f.kept_body(BODY_MAX, 56).await;
    f.node_applied(1, index).await;
    let parts = json!([whole(&id)]);
    let readers: Vec<_> =
        futures_util::future::join_all((0..MAX_STREAMS_PER_ACCOUNT).map(|_| async {
            let resp = open_stream(&f.clients[1], &f.app, &parts).await;
            read_at(resp, (2 * MIB) as f64).await
        }))
        .await;
    for (body, took, clean) in readers {
        assert!(
            !ends_with_trailer(&body, BODY_MAX, 56),
            "the stream was not cut"
        );
        assert!(!clean, "a cut stream ended like a complete one");
        assert!(took < Duration::from_secs(25), "{took:?}");
    }
    let (got, out) = streamed(&f.clients[1], &f.app, parts, None).await;
    got.unwrap();
    assert_eq!(out.len(), BODY_MAX, "the cut streams' slots serve another");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn many_small_ranges_of_one_segment_load_it_once() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, index) = f.kept_body(3 * MIB, 54).await;
    f.node_applied(1, index).await;
    let parts: Vec<Value> = (0..200).map(|k| ranged(&id, k, k + 1)).collect();
    let before = f.node(1).segment_reads();
    let (got, out) = streamed(&f.clients[1], &f.app, json!(parts), None).await;
    got.unwrap();
    assert_eq!(out, stream(3 * MIB, 54)[..200]);
    assert_eq!(f.node(1).segment_reads() - before, 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_that_ends_frees_its_slot() {
    let f = start().await;
    let (id, index) = f.kept_body(5000, 61).await;
    f.node_applied(1, index).await;
    for _ in 0..=MAX_STREAMS_PER_ACCOUNT + 2 {
        let (got, _out) = streamed(&f.clients[1], &f.app, json!([whole(&id)]), None).await;
        got.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_and_a_view_read_a_file_within_the_bounds_and_are_refused_past_them() {
    let f = start_reading().await;
    let (id, sha, index) = f.put(100_000, 5).await;
    f.node_applied(1, index).await;
    let read = f.clients[1]
        .apps()
        .view(
            &f.app,
            "readFile",
            Some(json!({ "id": id })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(read.result, json!({ "size": "100000", "sha256": sha }));
    let touched = f.clients[0]
        .apps()
        .call(
            &f.app,
            "touchFile",
            Some(json!({ "id": id })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(touched.result, json!({ "size": "100000", "sha256": sha }));
    let mib = MIB.to_string();
    let args = |max: &str, rounds: &str| json!({ "id": id, "max": max, "rounds": rounds });
    let sum = f.clients[1]
        .apps()
        .view(
            &f.app,
            "readSum",
            Some(args(&mib, "3")),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap();
    assert_eq!(sum.result, json!("100000"));
    let over = (MIB + 1).to_string();
    let e = f.clients[1]
        .apps()
        .view(
            &f.app,
            "readSum",
            Some(args(&over, "1")),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert_eq!(e.code(), Some("APP_ERROR"), "{e}");
    assert!(
        format!("{:?}", e.details()).contains("read too large"),
        "{e}"
    );
    let e = f.clients[0]
        .apps()
        .call(&f.app, "touchSum", Some(args(&over, "1")), None, None, None)
        .await
        .unwrap_err();
    assert!(
        format!("{:?}", e.details()).contains("read too large"),
        "{e}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn opening_a_file_to_read_one_byte_again_and_again_is_charged_for_the_segments_it_loads() {
    let f = start_reading().await;
    let (id, _sha, index) = f.put(4 * MIB, 9).await;
    f.node_applied(1, index).await;
    let reopen = |times: &str| {
        f.clients[1].apps().view(
            &f.app,
            "reopenSum",
            Some(json!({ "id": id, "times": times })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
    };
    assert_eq!(reopen("10").await.unwrap().result, json!("10"));
    let e = reopen("100").await.unwrap_err();
    assert!(
        format!("{:?}", e.details()).contains("run read too much"),
        "{e}"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_that_streams_is_not_answered_through_a_route_that_cannot_serve_it() {
    let f = start().await;
    let (id, index) = f.kept_body(5000, 71).await;
    f.node_applied(0, index).await;
    let account = f.account().await;
    let e = f
        .node(0)
        .view(&ViewRequest::new(
            f.app.clone(),
            "streamParts".to_owned(),
            json!({ "parts": [whole(&id)] }),
            Caller::Account { account },
        ))
        .await
        .unwrap_err();
    assert_eq!(e.code, "STREAM_NOT_SERVED");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_view_cannot_stream_a_file_only_another_app_of_the_cluster_holds() {
    let f = start().await;
    let alice = &f.clients[0];
    let bundle = alice
        .packages()
        .bundle_put(common::component("fixture-files"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let other = alice
        .apps()
        .create(typed(json!({ "name": "files-b", "bundle": bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let r = alice
        .call_with_body(&other, "putBody", &json!({}), None, stream(5000, 81))
        .await
        .unwrap();
    let foreign = r.result.as_str().unwrap().to_owned();
    let (got, out) = streamed(&f.clients[1], &f.app, json!([whole(&foreign)]), None).await;
    is_error(&got.unwrap_err(), 422, "APP_ERROR");
    assert!(out.is_empty());
    let app = f.node(0).app(&f.app).await.unwrap();
    let id = <[u8; 32]>::try_from(hex::decode(&foreign).unwrap()).unwrap();
    let held = f.node(0).file_record_strong(&app, &id).await;
    assert!(
        held.is_some_and(|record| record.is_none()),
        "the leader holds no such file for this app"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_methods_route_streams_a_view_as_the_views_route_does() {
    let f = start().await;
    let (id, index) = f.kept_body(5000, 82).await;
    f.node_applied(1, index).await;
    let args = json!({ "parts": [ranged(&id, 10, 4000)] });
    let via = |path: String, body: Value| {
        let req = Request::new(Method::POST, path).json(body);
        let client = &f.clients[1];
        async move {
            let resp = client.transport().send(req).await.unwrap();
            assert_eq!(resp.status().as_u16(), 200);
            resp.bytes().await.unwrap()
        }
    };
    let by_views = via(
        format!("apps/{}/views", f.app),
        json!({ "method": "streamParts", "args": args }),
    )
    .await;
    let by_methods = via(
        format!("apps/{}/methods/streamParts", f.app),
        json!({ "args": args }),
    )
    .await;
    assert_eq!(by_views, by_methods);
    assert!(by_views.ends_with(&hex::decode(sha256_hex(&stream(5000, 82)[10..4000])).unwrap()));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_node_that_hosts_no_replica_serves_a_stream_as_a_replica_does() {
    let f = start_with(Cluster::start_with(4, more_time).await).await;
    let (id, index) = f.kept_body(5000, 83).await;
    let app = f.node(0).app(&f.app).await.unwrap();
    let outsider = (1..=4).find(|n| !app.replicas.contains(n)).unwrap() as usize - 1;
    f.node_applied(app.replicas[0] as usize - 1, index).await;
    let client = f.c.client(outsider);
    let _s = client.sign_in(&mut *f.passkey.lock().await).await;
    let (got, out) = streamed(&client, &f.app, json!([ranged(&id, 5, 4000)]), None).await;
    got.unwrap();
    assert_eq!(out, stream(5000, 83)[5..4000]);
}

/// `parts` of two files, `n` of them one byte each, alternating between the files.
fn alternating(a: &str, b: &str, n: u64) -> Value {
    json!((0..n)
        .map(|k| ranged(if k % 2 == 0 { a } else { b }, k, k + 1))
        .collect::<Vec<_>>())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn ranges_alternating_between_two_files_are_refused_as_too_sparse_before_any_byte() {
    let f = start().await;
    let (a, _) = f.kept_body(SMALL_FILE, 91).await;
    let (b, index) = f.kept_body(SMALL_FILE, 92).await;
    f.node_applied(1, index).await;
    let (got, out) = streamed(&f.clients[1], &f.app, alternating(&a, &b, 1024), None).await;
    is_error(&got.unwrap_err(), 422, "STREAM_TOO_SPARSE");
    assert!(out.is_empty());
    let (got, out) = streamed(&f.clients[1], &f.app, alternating(&a, &b, 40), None).await;
    assert_eq!(got.unwrap().size, 40, "a few reloads are served");
    assert_eq!(out.len(), 40);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_cut_because_its_reader_stalled_ends_in_an_error_when_the_reader_returns() {
    let f = start_with(
        Cluster::start_with(3, |cfg| {
            more_time(cfg);
            let limits = (Duration::from_millis(500), Duration::from_secs(600));
            calimero_node::testing::view_stream_limits(&cfg.data_dir, limits.0, limits.1);
        })
        .await,
    )
    .await;
    let (id, index) = f.kept_body(BODY_MAX, 93).await;
    f.node_applied(1, index).await;
    let mut resp = open_stream(&f.clients[1], &f.app, &json!([whole(&id), whole(&id)])).await;
    assert!(resp.chunk().await.unwrap().is_some());
    tokio::time::sleep(Duration::from_secs(2)).await;
    let (body, _took, clean) = read_at(resp, f64::MAX).await;
    assert!(!clean, "a stalled reader's body ended like a complete one");
    assert!(body.len() < 2 * BODY_MAX, "the whole stream was sent");
}

/// A node whose apps may load only 64 MiB a minute beyond what their streams send.
async fn start_with_small_load_budget() -> Fixture {
    start_with(
        Cluster::start_with(3, |cfg| {
            more_time(cfg);
            calimero_node::testing::view_stream_load_budget(&cfg.data_dir, 64);
        })
        .await,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn repeated_sparse_answers_hit_the_apps_load_budget_and_dense_downloads_do_not() {
    let f = start_with_small_load_budget().await;
    let (a, _) = f.kept_body(SMALL_FILE, 94).await;
    let (b, _) = f.kept_body(SMALL_FILE, 95).await;
    let (big, index) = f.kept_body(BODY_MAX, 96).await;
    f.node_applied(1, index).await;
    for _ in 0..6 {
        let (got, out) = streamed(&f.clients[1], &f.app, json!([whole(&big)]), None).await;
        got.unwrap();
        assert_eq!(out.len(), BODY_MAX, "a dense download is never throttled");
    }
    let sparse = alternating(&a, &b, 500);
    let (got, _) = streamed(&f.clients[1], &f.app, sparse.clone(), None).await;
    assert_eq!(got.unwrap().size, 500);
    let (got, out) = streamed(&f.clients[1], &f.app, sparse, None).await;
    is_error(&got.unwrap_err(), 429, "RATE_LIMITED");
    assert!(out.is_empty());
    let (got, _) = streamed(&f.clients[1], &f.app, json!([whole(&big)]), None).await;
    got.expect("a dense download is still served");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn callers_without_an_account_share_two_streams_per_app_whatever_their_keys() {
    let f = start_reading().await;
    let (id, index) = f.kept_body(BODY_MAX, 97).await;
    f.node_applied(1, index).await;
    let made = f.clients[0]
        .apps()
        .public_link_create(
            &f.app,
            Some("Streams"),
            None,
            Some(60),
            None,
            Some(&mut *f.passkey.lock().await),
        )
        .await
        .map(wire)
        .unwrap();
    let token = made["token"].as_str().unwrap().to_owned();
    let parts = json!(vec![whole(&id); 3]);
    let mut held = Vec::new();
    for key in 1..=3u8 {
        let visitor = f.c.client(1);
        let who = calimero_client::visitor::Visitor::new(&token, [key; 32]);
        visitor.use_visitor(who).await;
        let resp = open_view(&visitor, &f.app, "publicStreamParts", &parts).await;
        if key <= 2 {
            assert_eq!(resp.status().as_u16(), 200, "visitor {key}");
            held.push(resp);
        } else {
            assert_eq!(resp.status().as_u16(), 429, "a third visitor, a new key");
            let body: Value = resp.json().await.unwrap();
            assert_eq!(body["error"], "RATE_LIMITED");
        }
    }
    let (got, out) = streamed(&f.clients[1], &f.app, json!([whole(&id)]), None).await;
    got.unwrap();
    assert_eq!(out.len(), BODY_MAX, "an account still gets a stream");
    drop(held);
}
