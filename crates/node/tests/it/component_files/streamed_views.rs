//! Views that answer a stream of byte parts, through the files fixture: the answer is the
//! record, the bytes of the named ranges and a trailer, read through the client's helper.

use super::*;

use calimero_client::{Request, StreamedView};
use calimero_node::node::ViewRequest;
use reqwest::Method;

use super::bytes_bodies::{code, shared_app, BODY_MAX};

const MAX_STREAMS: usize = 16; // the node's cap on streams at once

/// What a stream of `parts` of the view `streamParts` delivered to a client, and what reached
/// its writer on the way.
async fn streamed(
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

fn whole(id: &str) -> Value {
    json!({ "id": id })
}

fn ranged(id: &str, start: u64, end: u64) -> Value {
    json!({ "id": id, "start": start.to_string(), "end": end.to_string() })
}

impl Fixture {
    /// Keeps `len` bytes of `seed`'s stream as a file, sent as a call's byte body.
    async fn kept_body(&self, len: usize, seed: u64) -> (String, u64) {
        let r = self
            .body_call(0, "putBody", None, stream(len, seed))
            .await
            .unwrap();
        (r.result.as_str().unwrap().to_owned(), r.index)
    }

    async fn node_applied(&self, i: usize, index: u64) {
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
    let (got, out) = streamed(
        &f.clients[1],
        &f.app,
        json!([whole(&id)]),
        Some(index + 1_000),
    )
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

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_node_serves_a_bounded_number_of_streams_and_frees_a_slot_when_a_client_leaves() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (id, index) = f.kept_body(BODY_MAX, 51).await;
    f.node_applied(1, index).await;
    let open = |parts: Value| {
        let req = Request::new(Method::POST, format!("apps/{}/views", f.app))
            .json(json!({ "method": "streamParts", "args": { "parts": parts } }));
        let client = &f.clients[1];
        async move { client.transport().send(req).await.unwrap() }
    };
    let parts = json!(vec![whole(&id); 3]);
    let mut held = Vec::new();
    for _ in 0..MAX_STREAMS {
        let resp = open(parts.clone()).await;
        assert_eq!(resp.status().as_u16(), 200);
        held.push(resp);
    }
    let refused = open(parts.clone()).await;
    assert_eq!(refused.status().as_u16(), 503);
    assert_eq!(refused.headers()["retry-after"], "1");
    let body: Value = refused.json().await.unwrap();
    assert_eq!(body["error"], "BUSY");
    drop(held);
    let mut freed = false;
    for _ in 0..100 {
        let (got, out) = streamed(&f.clients[1], &f.app, json!([whole(&id)]), None).await;
        match got {
            Ok(_) => {
                assert_eq!(out.len(), BODY_MAX);
                freed = true;
                break;
            }
            Err(e) => is_error(&e, 503, "BUSY"),
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(freed, "the slots of the clients that left were not freed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_stream_that_ends_frees_its_slot() {
    let f = start().await;
    let (id, index) = f.kept_body(5000, 61).await;
    f.node_applied(1, index).await;
    for _ in 0..=MAX_STREAMS + 2 {
        let (got, _out) = streamed(&f.clients[1], &f.app, json!([whole(&id)]), None).await;
        got.unwrap();
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_call_and_a_view_read_a_file_within_the_bounds_and_are_refused_past_them() {
    let f = start().await;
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
        .call(&f.app, "touchFile", Some(json!({ "id": id })), None, None)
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
        .call(&f.app, "touchSum", Some(args(&over, "1")), None, None)
        .await
        .unwrap_err();
    assert!(
        format!("{:?}", e.details()).contains("read too large"),
        "{e}"
    );
    let e = f.clients[0]
        .apps()
        .call(&f.app, "touchSum", Some(args(&mib, "65")), None, None)
        .await
        .unwrap_err();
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
        .view(&ViewRequest {
            app_id: f.app.clone(),
            method: "streamParts".to_owned(),
            args: json!({ "parts": [whole(&id)] }),
            caller: Caller::Account { account },
            strong: true,
            min_index: 0,
            via: None,
            action: None,
        })
        .await
        .unwrap_err();
    assert_eq!(e.code, "STREAM_NOT_SERVED");
}
