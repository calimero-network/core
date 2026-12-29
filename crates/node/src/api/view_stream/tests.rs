//! Tests of the streamed answer: its pieces, load limits, time limits and when a chunk is judged.

use calimero_sealed::file::SEGMENT_BYTES;
use serde_json::json;

use super::*;

const SEG: u64 = SEGMENT_BYTES as u64;

fn segments(n: usize) -> Vec<String> {
    (0..n).map(|k| format!("{k:064x}")).collect()
}

#[test]
fn a_range_or_a_record_that_does_not_fit_its_file_is_a_500() {
    let e = pieces_of(SEG + 1, &segments(1), None).unwrap_err();
    assert_eq!(e.status, 500);
    assert!(pieces_of(SEG + 1, &segments(2), Some((3, 3))).is_err());
    assert_eq!(pieces_of(SEG + 1, &segments(2), None).unwrap().len(), 2);
}

fn piece(segment: usize, len: u64) -> StreamPiece {
    StreamPiece {
        segment: format!("{segment:064x}"),
        segment_len: SEG,
        offset: 0,
        len,
    }
}

#[test]
fn an_answer_loading_far_more_than_it_sends_is_refused_and_ordinary_ones_are_served() {
    let sparse: Vec<_> = (0..1024).map(|k| piece(k, 1)).collect();
    let e = excess_loads(&sparse, 1024).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (422, "STREAM_TOO_SPARSE"));
    let few: Vec<_> = (0..4).map(|k| piece(k, 1)).collect();
    excess_loads(&few, 4).expect("within the slack");
    let whole: Vec<_> = (0..1024).map(|k| piece(k, SEG)).collect();
    assert_eq!(
        excess_loads(&whole, 1024 * SEG).unwrap(),
        0,
        "a large object sends what it loads"
    );
    let one_segment: Vec<_> = (0..1024).map(|k| piece(0, 1 + k)).collect();
    excess_loads(&one_segment, 1).expect("many ranges of one segment load it once");
    excess_loads(&[piece(0, 1)], 1).expect("a range inside one segment");
}

#[test]
fn ranges_alternating_between_two_segments_are_charged_for_every_load() {
    let alternating: Vec<_> = (0..1024).map(|k| piece(k % 2, 1)).collect();
    let e = excess_loads(&alternating, 1024).unwrap_err();
    assert_eq!((e.status, e.code.as_str()), (422, "STREAM_TOO_SPARSE"));
    let few: Vec<_> = (0..4).map(|k| piece(k % 2, 1)).collect();
    excess_loads(&few, 4).expect("a few reloads are within the slack");
    let runs: Vec<_> = (0..1024).map(|k| piece(k / 512, 1)).collect();
    excess_loads(&runs, 1024).expect("two runs load two segments");
}

#[test]
fn no_stream_holds_its_slot_longer_than_the_cap_however_large_it_is() {
    assert_eq!(deadline_for(0), DEADLINE_FLOOR);
    assert_eq!(
        deadline_for(MIN_RATE),
        DEADLINE_FLOOR + Duration::from_secs(1)
    );
    assert_eq!(deadline_for(16 << 30), DEADLINE_CAP);
    assert_eq!(deadline_for(u64::MAX), DEADLINE_CAP);
}

fn refusal_at(streams: &Arc<EventStreams>, account: Option<&str>, app: &str) -> ApiError {
    slot_of(streams, streams.shares(), account, app)
        .err()
        .expect("a share is full")
}

#[test]
fn a_stream_refused_at_a_share_says_when_to_try_again() {
    let streams = Arc::new(EventStreams::with_limits(16, 1, 2, 1, 8));
    let _mine = slot_of(&streams, streams.shares(), Some("a"), "app").unwrap();
    let account = refusal_at(&streams, Some("a"), "app");
    let _other = slot_of(&streams, streams.shares(), Some("b"), "app").unwrap();
    let app = refusal_at(&streams, Some("c"), "app");
    let _anon = slot_of(&streams, streams.shares(), None, "other").unwrap();
    let anonymous = refusal_at(&streams, None, "other");
    for e in [account, app, anonymous] {
        assert_eq!((e.status, e.code.as_str()), (429, "RATE_LIMITED"));
        assert_eq!(e.retry_after, Some(1));
        assert_eq!(*e.details, json!({ "retryAfter": 1 }));
    }
}

#[tokio::test(start_paused = true)]
async fn a_chunk_is_judged_only_once_the_reader_has_room_for_it() {
    let (tx, mut rx) = mpsc::channel(1);
    let chunk = || Ok(Bytes::from_static(b"x"));
    assert!(hand_on(&tx, SEND_IDLE, async { chunk() }).await);
    let judged = std::cell::Cell::new(false);
    let mut second = std::pin::pin!(hand_on(&tx, SEND_IDLE, async {
        judged.set(true);
        chunk()
    }));
    let early = tokio::time::timeout(Duration::from_secs(1), &mut second).await;
    assert!(early.is_err() && !judged.get(), "judged before the wait");
    let _first = rx.recv().await.unwrap();
    assert!(second.await && judged.get());
}

#[tokio::test(start_paused = true)]
async fn a_reader_that_leaves_ends_the_wait_for_an_answer() {
    let (tx, rx) = mpsc::channel(1);
    let unanswered = hand_on(&tx, SEND_IDLE, std::future::pending());
    let leaves = async {
        tokio::time::sleep(Duration::from_millis(10)).await;
        drop(rx);
    };
    let both = async { tokio::join!(unanswered, leaves).0 };
    let went_on = tokio::time::timeout(Duration::from_secs(1), both).await;
    assert_eq!(went_on.ok(), Some(false));
}
