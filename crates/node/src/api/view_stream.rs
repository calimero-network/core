//! A view answered as a stream of byte parts (`bytes.answer-stream`), as the chunked body of
//! the record, the bytes and their SHA-256 ([Byte streams of views](https://calimero-network.github.io/core/protocol/blobs/#byte-streams-of-views)).

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;
use std::time::Duration;

use axum::body::{Body, Bytes};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use calimero_sealed::file::{StreamPiece, StreamRecord, SEGMENT_BYTES, STREAM_CONTENT_TYPE};
use futures_util::{stream, StreamExt};
use ring::digest::{Context, SHA256};
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;
use tracing::{debug, warn};

use super::parse_blob_id;
use crate::component::blobs::FileSeal;
use crate::error::ApiError;
use crate::event_streams::{EventStreams, Full, StreamSlot};
use crate::node::{Node, FORWARD_TIMEOUT};
use crate::types::AppRecord;

pub(crate) const MAX_CONCURRENT_STREAMS: usize = 16; // streams one node serves at once
const MAX_STREAMS_PER_ACCOUNT: usize = 4; // one account's share of them
const MAX_STREAMS_PER_APP: usize = 8; // one app's share of them
const MAX_STREAMS_ANONYMOUS: usize = 2; // the share of callers without an account, per app
const SEND_IDLE: Duration = Duration::from_secs(30); // a reader that takes nothing this long is dropped
const SUB_CHUNK: usize = 256 << 10; // the most bytes one chunk of a stream carries
const DEADLINE_FLOOR: Duration = Duration::from_secs(60); // a stream's time before its size counts
const MIN_RATE: u64 = 64 << 10; // bytes a second a stream's deadline allows for
const DEADLINE_CAP: Duration = Duration::from_secs(6 * 3600); // no stream holds its slot longer
const LOAD_SLACK: u64 = 64 << 20; // what an answer may load beyond the bytes it sends
const RECORD_READS: usize = 16; // file records asked of the leader at once
const LOAD_BUDGET_MIB: u64 = 4096; // MiB an app's streams may load a minute beyond what they send
const MIB: u64 = 1 << 20; // the unit loads are charged in

/// A part of the answer as the view named it: a file's id and its byte range, if any.
pub(crate) type Part = (String, Option<(u64, u64)>);

/// The pieces of one part: the segments of a file of `size` bytes it covers, each cut to `range`.
fn pieces_of(
    size: u64,
    segments: &[String],
    range: Option<(u64, u64)>,
) -> Result<Vec<StreamPiece>, ApiError> {
    let wrong = || ApiError::internal("a streamed range is outside its file");
    let (start, end) = range.unwrap_or((0, size));
    let segment_bytes = SEGMENT_BYTES as u64;
    if start >= end || end > size || segments.len() as u64 != size.div_ceil(segment_bytes) {
        return Err(wrong());
    }
    (start / segment_bytes..=(end - 1) / segment_bytes)
        .map(|k| {
            let at = k * segment_bytes;
            let segment_len = segment_bytes.min(size - at);
            let (from, to) = (start.max(at) - at, end.min(at + segment_len) - at);
            Ok(StreamPiece {
                segment: segments
                    .get(usize::try_from(k).map_err(|_| wrong())?)
                    .ok_or_else(wrong)?
                    .clone(),
                segment_len,
                offset: from,
                len: to - from,
            })
        })
        .collect()
}

/// A file as its leader holds it: its size and its record.
type Record = (u64, FileSeal);

/// The size and record of `app`'s file `id` as its leader holds it, else 404.
async fn record_of(node: &Node, app: &AppRecord, id: &str) -> Result<Record, ApiError> {
    match node.file_record_strong(app, &parse_blob_id(id)?).await {
        Some(Some((size, seal)))
            if !seal.log
                && seal.leaves()
                && !(seal.scope.is_some() && node.scope_lost(&app.app_id, &seal)) =>
        {
            Ok((size, seal))
        }
        Some(_) => Err(ApiError::not_found("no such file in this app")),
        None => Err(ApiError::unavailable("the app's leader did not answer")),
    }
}

/// The bytes `pieces` load beyond the `size` sent, or `422` past the slack: a few bytes of each
/// of many segments would load gigabytes. A segment is loaded again whenever it differs from the
/// previous piece's, as the sender keeps only the last one.
fn excess_loads(pieces: &[StreamPiece], size: u64) -> Result<u64, ApiError> {
    let mut previous = None;
    let loaded: u64 = (pieces.iter())
        .filter(|p| previous.replace(&p.segment) != Some(&p.segment))
        .map(|p| p.segment_len)
        .sum();
    let excess = loaded.saturating_sub(size);
    if excess > LOAD_SLACK {
        return Err(ApiError::new(
            422,
            "STREAM_TOO_SPARSE",
            "the stream would load far more bytes than it sends: name larger ranges",
        ));
    }
    Ok(excess)
}

/// `429` when `app`'s streams have loaded their budget of bytes beyond what they send this
/// minute; loads that are sent are free, so dense downloads never count.
fn charge_loads(node: &Node, app: &str, excess: u64) -> Result<(), ApiError> {
    #[cfg(feature = "testing")]
    let budget = crate::testing::view_stream_load_budget_override(&node.config.data_dir)
        .unwrap_or(LOAD_BUDGET_MIB);
    #[cfg(not(feature = "testing"))]
    let budget = LOAD_BUDGET_MIB;
    let cost = excess.div_ceil(MIB) as f64;
    if cost > 0.0
        && !(node.api_limits.exports()).take_many(
            &format!("stream-loads:{app}"),
            budget as f64,
            cost,
        )
    {
        return Err(ApiError::new(
            429,
            "RATE_LIMITED",
            "this app's streams have loaded too much beyond what they send; try again later",
        ));
    }
    Ok(())
}

/// Whether a test made every file of the node's streams run-scoped.
fn scope_forced(node: &Node) -> bool {
    #[cfg(feature = "testing")]
    return crate::testing::view_stream_scope_forced(&node.config.data_dir);
    #[cfg(not(feature = "testing"))]
    return {
        let _ = node;
        false
    };
}

/// Whether `seal`'s run scope is gone for `app` on this node.
fn scope_gone(node: &Node, app: &str, seal: &FileSeal) -> bool {
    #[cfg(feature = "testing")]
    if let Some(lost) = crate::testing::view_stream_scope_check(&node.config.data_dir) {
        return lost;
    }
    node.scope_lost(app, seal)
}

/// The segments of the run-scoped files a stream reads, with the record that names the scope.
type Scoped = HashMap<String, Arc<FileSeal>>;

/// What the stream sends, in order: every part's pieces, and the run-scoped files among them.
/// Refused before any byte if a ref is not one the app holds or the answer loads too much.
async fn plan(
    node: &Node,
    app: &AppRecord,
    parts: &[Part],
) -> Result<(StreamRecord, Scoped), ApiError> {
    let ids: Vec<String> = parts
        .iter()
        .map(|(id, _)| id.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let results: Vec<_> = stream::iter(ids.clone())
        .map(|id| async move { record_of(node, app, &id).await })
        .buffered(RECORD_READS)
        .collect()
        .await;
    let records: HashMap<&String, Record> = ids
        .iter()
        .zip(results)
        .map(|(id, record)| Ok((id, record?)))
        .collect::<Result<_, ApiError>>()?;
    let mut pieces = Vec::new();
    for (id, range) in parts {
        let (size, seal) = &records[id];
        pieces.extend(pieces_of(*size, &seal.segments, *range)?);
    }
    let size = pieces.iter().map(|p| p.len).sum();
    charge_loads(node, &app.app_id, excess_loads(&pieces, size)?)?;
    let mut scoped = Scoped::new();
    let forced = scope_forced(node);
    for (_, seal) in (records.values()).filter(|(_, s)| forced || s.scope.is_some()) {
        let shared = Arc::new(seal.clone());
        scoped.extend(
            seal.segments
                .iter()
                .map(|h| (h.clone(), Arc::clone(&shared))),
        );
    }
    Ok((StreamRecord { size, pieces }, scoped))
}

/// The streams a node serves, with its shares for one account and one app.
pub(crate) fn streams() -> EventStreams {
    EventStreams::with_limits(
        MAX_CONCURRENT_STREAMS,
        MAX_STREAMS_PER_ACCOUNT,
        MAX_STREAMS_PER_APP,
        MAX_STREAMS_ANONYMOUS,
    )
}

/// What a stream still has to send; the slot frees when it drops, whether the stream ended, the
/// client left or its reader stalled.
struct Sending {
    node: Arc<Node>,
    app: String,
    peers: Vec<String>,
    scoped: Scoped,
    head: Option<Vec<u8>>,
    pieces: VecDeque<StreamPiece>,
    rest: Bytes,
    hasher: Context,
    done: bool,
    last: Option<(String, Bytes)>,
    _slot: StreamSlot,
}

/// The next chunk: the record, each piece in sub-chunks, the trailer. A segment that cannot be
/// had ends the body with an error, so the client sees a cut stream and never a short one that
/// looks whole.
async fn next(mut s: Sending) -> Option<(Result<Bytes, io::Error>, Sending)> {
    if s.done {
        return None;
    }
    if let Some(head) = s.head.take() {
        return Some((Ok(head.into()), s));
    }
    if s.rest.is_empty() {
        let Some(piece) = s.pieces.pop_front() else {
            s.done = true;
            let trailer = Bytes::copy_from_slice(s.hasher.clone().finish().as_ref());
            return Some((Ok(trailer), s));
        };
        let from = usize::try_from(piece.offset).unwrap_or(usize::MAX);
        let to = from.saturating_add(usize::try_from(piece.len).unwrap_or(usize::MAX));
        match segment(&mut s, &piece).await {
            Ok(bytes) => s.rest = bytes.slice(from..to),
            Err(why) => {
                warn!(segment = %piece.segment, "a segment could not be read; the stream ends cut short");
                debug!(segment = %piece.segment, "{why}");
                s.done = true;
                return Some((Err(io::Error::other(why)), s));
            }
        }
    }
    let chunk = s.rest.split_to(SUB_CHUNK.min(s.rest.len()));
    s.hasher.update(&chunk);
    Some((Ok(chunk), s))
}

/// Whether `segment` belongs to a run-scoped file whose scope `lost` says is gone.
fn scope_cut(scoped: &Scoped, segment: &str, lost: impl Fn(&FileSeal) -> bool) -> bool {
    scoped.get(segment).is_some_and(|seal| lost(seal.as_ref()))
}

/// The segment `piece` names: the one the last piece loaded, else read, checked and kept. A scoped
/// file's scope is judged for every piece, a cached segment's too.
async fn segment(s: &mut Sending, piece: &StreamPiece) -> Result<Bytes, &'static str> {
    if scope_cut(&s.scoped, &piece.segment, |seal| {
        scope_gone(&s.node, &s.app, seal)
    }) {
        return Err("the run scope of a file of the stream is gone");
    }
    if let Some((hash, bytes)) = &s.last {
        if *hash == piece.segment {
            return Ok(bytes.clone());
        }
    }
    let loading = s.node.segment_from(&piece.segment, &s.peers);
    let bytes = match tokio::time::timeout(FORWARD_TIMEOUT, loading).await {
        Ok(Ok(bytes)) if bytes.len() as u64 == piece.segment_len => Bytes::from(bytes),
        Ok(Ok(_)) => return Err("a segment is not the length its file lists"),
        _ => return Err("a segment of the stream could not be had"),
    };
    s.last = Some((piece.segment.clone(), bytes.clone()));
    Ok(bytes)
}

/// Sends the stream's chunks as its reader takes them, and stops when the reader leaves, takes
/// nothing for `idle` or the whole takes longer than `deadline`. `whole` is signalled only when
/// the trailer went out, so any other end leaves the body ending in an error.
async fn feed(
    mut s: Sending,
    tx: mpsc::Sender<Result<Bytes, io::Error>>,
    (idle, deadline): (Duration, Duration),
    whole: oneshot::Sender<()>,
) {
    let sending = async {
        while let Some((chunk, rest)) = next(s).await {
            s = rest;
            let failed = chunk.is_err();
            if !matches!(tokio::time::timeout(idle, tx.send(chunk)).await, Ok(Ok(()))) || failed {
                return false;
            }
        }
        true
    };
    if let Ok(true) = tokio::time::timeout(deadline, sending).await {
        let _sent = whole.send(());
    }
}

/// How long a reader may take nothing, and how long a stream of `size` bytes may last.
fn time_limits(node: &Node, size: u64) -> (Duration, Duration) {
    #[cfg(feature = "testing")]
    if let Some(limits) = crate::testing::view_stream_limits_override(&node.config.data_dir) {
        return limits;
    }
    let _ = node;
    (SEND_IDLE, deadline_for(size))
}

/// How long a stream of `size` bytes may hold its slot.
fn deadline_for(size: u64) -> Duration {
    (DEADLINE_FLOOR + Duration::from_secs(size / MIN_RATE)).min(DEADLINE_CAP)
}

/// A slot for one stream of `account` on `app`, or the share it would go past.
fn slot(node: &Node, account: Option<&str>, app: &str) -> Result<StreamSlot, ApiError> {
    node.view_streams
        .take(account, app)
        .map_err(|full| match full {
            Full::Node => ApiError::busy("this node serves as many streams as it can; try again"),
            Full::Account => ApiError::new(
                429,
                "RATE_LIMITED",
                "this caller has reached its share of streams on this node; close one or try later",
            ),
            Full::App => ApiError::new(
                429,
                "RATE_LIMITED",
                "this app has reached its share of streams on this node; try another node or later",
            ),
        })
}

/// The streamed answer for `parts` of `app` to `account`: refused before any byte if a ref is
/// not held or a share of the node's streams is taken (`429 RATE_LIMITED`, `503 BUSY`).
pub(crate) async fn serve(
    node: &Arc<Node>,
    app: &AppRecord,
    account: Option<&str>,
    parts: &[Part],
) -> Result<Response, ApiError> {
    let slot = slot(node, account, &app.app_id)?;
    let (record, scoped) = plan(node, app, parts).await?;
    let limits = time_limits(node, record.size);
    let head = record
        .head()
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    let sending = Sending {
        node: Arc::clone(node),
        app: app.app_id.clone(),
        peers: node.other_replicas(app),
        scoped,
        head: Some(head),
        pieces: record.pieces.into(),
        rest: Bytes::new(),
        hasher: Context::new(&SHA256),
        done: false,
        last: None,
        _slot: slot,
    };
    let (tx, rx) = mpsc::channel(1);
    let (whole, ended_whole) = oneshot::channel();
    let _feeder = tokio::spawn(feed(sending, tx, limits, whole));
    let cut = stream::once(async move {
        ended_whole
            .await
            .err()
            .map(|_| Err(io::Error::other("the stream was cut")))
    })
    .filter_map(std::future::ready);
    Ok((
        [(header::CONTENT_TYPE, STREAM_CONTENT_TYPE)],
        Body::from_stream(ReceiverStream::new(rx).chain(cut)),
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEG: u64 = SEGMENT_BYTES as u64;

    fn segments(n: usize) -> Vec<String> {
        (0..n).map(|k| format!("{k:064x}")).collect()
    }

    fn spans(pieces: &[StreamPiece]) -> Vec<(String, u64, u64)> {
        let name = |p: &StreamPiece| p.segment.trim_start_matches('0').to_owned();
        pieces.iter().map(|p| (name(p), p.offset, p.len)).collect()
    }

    #[test]
    fn a_whole_file_is_all_its_segments_and_a_range_only_what_it_covers() {
        let size = 2 * SEG + 10;
        let whole = pieces_of(size, &segments(3), None).unwrap();
        assert_eq!(
            whole
                .iter()
                .map(|p| (p.segment_len, p.offset, p.len))
                .collect::<Vec<_>>(),
            [(SEG, 0, SEG), (SEG, 0, SEG), (10, 0, 10)]
        );
        let inside = pieces_of(size, &segments(3), Some((5, 9))).unwrap();
        assert_eq!(spans(&inside), [(String::new(), 5, 4)]);
        let across = pieces_of(size, &segments(3), Some((SEG - 3, 2 * SEG + 2))).unwrap();
        assert_eq!(
            across.iter().map(|p| (p.offset, p.len)).collect::<Vec<_>>(),
            [(SEG - 3, 3), (0, SEG), (0, 2)]
        );
        let last = pieces_of(size, &segments(3), Some((2 * SEG + 9, size))).unwrap();
        assert_eq!(
            last.iter()
                .map(|p| (p.segment_len, p.offset, p.len))
                .collect::<Vec<_>>(),
            [(10, 9, 1)]
        );
    }

    #[test]
    fn an_empty_inverted_or_outside_range_and_a_record_that_does_not_fit_are_refused() {
        let size = SEG + 1;
        for range in [
            (3, 3),
            (4, 3),
            (0, size + 1),
            (size, size + 1),
            (u64::MAX - 1, u64::MAX),
        ] {
            let e = pieces_of(size, &segments(2), Some(range)).unwrap_err();
            assert_eq!(e.status, 500, "{range:?}");
        }
        assert!(pieces_of(size, &segments(1), None).is_err());
        assert!(pieces_of(size, &segments(3), None).is_err());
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
    fn a_segment_of_a_scoped_file_is_cut_when_its_scope_is_gone_and_others_are_not() {
        let seal: FileSeal = serde_json::from_value(serde_json::json!({
            "sha256": "", "segments": ["aa"], "scope": "run"
        }))
        .unwrap();
        let scoped = Scoped::from([("aa".to_owned(), Arc::new(seal))]);
        assert!(scope_cut(&scoped, "aa", |_| true));
        assert!(!scope_cut(&scoped, "aa", |_| false));
        assert!(!scope_cut(&scoped, "bb", |_| true), "a file with no scope");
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
}
