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
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tracing::{debug, warn};

use super::parse_blob_id;
use crate::error::ApiError;
use crate::event_streams::{EventStreams, Full, StreamSlot};
use crate::node::{Node, FORWARD_TIMEOUT};
use crate::types::AppRecord;

pub(crate) const MAX_CONCURRENT_STREAMS: usize = 16; // streams one node serves at once
const MAX_STREAMS_PER_ACCOUNT: usize = 4; // one account's share of them
const MAX_STREAMS_PER_APP: usize = 8; // one app's share of them
const SEND_IDLE: Duration = Duration::from_secs(30); // a reader that takes nothing this long is dropped
const RECORD_READS: usize = 16; // file records asked of the leader at once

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

/// The size and segments of `app`'s file `id` as its leader holds it, else 404.
async fn record_of(node: &Node, app: &AppRecord, id: &str) -> Result<(u64, Vec<String>), ApiError> {
    match node.file_record_strong(app, &parse_blob_id(id)?).await {
        Some(Some((size, seal)))
            if !seal.log
                && seal.leaves()
                && !(seal.scope.is_some() && node.scope_lost(&app.app_id, &seal)) =>
        {
            Ok((size, seal.segments))
        }
        Some(_) => Err(ApiError::not_found("no such file in this app")),
        None => Err(ApiError::unavailable("the app's leader did not answer")),
    }
}

/// What the stream sends, in order: every part's pieces. Refused before any byte if a ref is
/// not one the app holds.
async fn plan(node: &Node, app: &AppRecord, parts: &[Part]) -> Result<StreamRecord, ApiError> {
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
    let records: HashMap<&String, (u64, Vec<String>)> = ids
        .iter()
        .zip(results)
        .map(|(id, record)| Ok((id, record?)))
        .collect::<Result<_, ApiError>>()?;
    let mut pieces = Vec::new();
    for (id, range) in parts {
        let (size, segments) = &records[id];
        pieces.extend(pieces_of(*size, segments, *range)?);
    }
    let size = pieces.iter().map(|p| p.len).sum();
    Ok(StreamRecord { size, pieces })
}

/// The streams a node serves, with its shares for one account and one app.
pub(crate) fn streams() -> EventStreams {
    EventStreams::with_limits(
        MAX_CONCURRENT_STREAMS,
        MAX_STREAMS_PER_ACCOUNT,
        MAX_STREAMS_PER_APP,
    )
}

/// What a stream still has to send; the slot frees when it drops, whether the stream ended, the
/// client left or its reader stalled.
struct Sending {
    node: Arc<Node>,
    peers: Vec<String>,
    head: Option<Vec<u8>>,
    pieces: VecDeque<StreamPiece>,
    hasher: Context,
    done: bool,
    last: Option<(String, Bytes)>,
    _slot: StreamSlot,
}

/// The next chunk: the record, each piece, the trailer. A segment that cannot be had ends the
/// body with an error, so the client sees a cut stream and never a short one that looks whole.
async fn next(mut s: Sending) -> Option<(Result<Bytes, io::Error>, Sending)> {
    if s.done {
        return None;
    }
    if let Some(head) = s.head.take() {
        return Some((Ok(head.into()), s));
    }
    let Some(piece) = s.pieces.pop_front() else {
        s.done = true;
        let trailer = Bytes::copy_from_slice(s.hasher.clone().finish().as_ref());
        return Some((Ok(trailer), s));
    };
    let from = usize::try_from(piece.offset).unwrap_or(usize::MAX);
    let to = from.saturating_add(usize::try_from(piece.len).unwrap_or(usize::MAX));
    match segment(&mut s, &piece).await {
        Ok(bytes) => {
            let chunk = bytes.slice(from..to);
            s.hasher.update(&chunk);
            Some((Ok(chunk), s))
        }
        Err(why) => {
            warn!(segment = %piece.segment, "a segment could not be read; the stream ends cut short");
            debug!(segment = %piece.segment, "{why}");
            s.done = true;
            Some((Err(io::Error::other(why)), s))
        }
    }
}

/// The segment `piece` names: the one the last piece loaded, else read, checked and kept.
async fn segment(s: &mut Sending, piece: &StreamPiece) -> Result<Bytes, &'static str> {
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

/// Sends the stream's chunks as its reader takes them, and stops when the reader leaves or
/// takes nothing for `idle`.
async fn feed(mut s: Sending, tx: mpsc::Sender<Result<Bytes, io::Error>>, idle: Duration) {
    while let Some((chunk, rest)) = next(s).await {
        s = rest;
        let failed = chunk.is_err();
        if !matches!(tokio::time::timeout(idle, tx.send(chunk)).await, Ok(Ok(()))) || failed {
            return;
        }
    }
}

fn send_idle(node: &Node) -> Duration {
    #[cfg(feature = "testing")]
    if let Some(idle) = crate::testing::view_stream_idle_override(&node.config.data_dir) {
        return idle;
    }
    let _ = node;
    SEND_IDLE
}

/// A slot for one stream of `account` on `app`, or the share it would go past.
fn slot(node: &Node, account: Option<&str>, app: &str) -> Result<StreamSlot, ApiError> {
    node.view_streams
        .take(account, app)
        .map_err(|full| {
            match full {
        Full::Node => ApiError::busy("this node serves as many streams as it can; try again"),
        Full::Account => ApiError::new(
            429,
            "RATE_LIMITED",
            "this account has reached its share of streams on this node; close one or try later",
        ),
        Full::App => ApiError::new(
            429,
            "RATE_LIMITED",
            "this app has reached its share of streams on this node; try another node or later",
        ),
    }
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
    let record = plan(node, app, parts).await?;
    let head = record
        .head()
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    let sending = Sending {
        node: Arc::clone(node),
        peers: node.other_replicas(app),
        head: Some(head),
        pieces: record.pieces.into(),
        hasher: Context::new(&SHA256),
        done: false,
        last: None,
        _slot: slot,
    };
    let (tx, rx) = mpsc::channel(1);
    let _feeder = tokio::spawn(feed(sending, tx, send_idle(node)));
    Ok((
        [(header::CONTENT_TYPE, STREAM_CONTENT_TYPE)],
        Body::from_stream(ReceiverStream::new(rx)),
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
}
