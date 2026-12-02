//! A view answered as a stream of byte parts (`bytes.answer-stream`): the answer to `/views` and
//! `/methods/{view}` is a chunked body of the record (length and pieces, with each segment's
//! stored hash), the bytes, then the SHA-256 of the bytes sent
//! ([Byte streams of views](https://calimero-network.github.io/core/protocol/blobs/#byte-streams-of-views)).
//!
//! Nothing here judges the caller: the view ran for whoever the route admitted, as for its value.
//! Records are read when the stream starts; a segment is read, checked and sent one at a time, so
//! a range never sends a byte outside it and no object is read whole before the first byte.

use std::collections::{HashMap, VecDeque};
use std::io;
use std::sync::Arc;

use axum::body::{Body, Bytes};
use axum::http::header;
use axum::response::{IntoResponse, Response};
use calimero_sealed::file::{StreamPiece, StreamRecord, SEGMENT_BYTES, STREAM_CONTENT_TYPE};
use futures_util::{stream, StreamExt};
use ring::digest::{Context, SHA256};
use tokio::sync::OwnedSemaphorePermit;
use tracing::warn;

use super::parse_blob_id;
use crate::error::ApiError;
use crate::node::Node;
use crate::types::AppRecord;

pub(crate) const MAX_CONCURRENT_STREAMS: usize = 16; // streams one node serves at once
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
        Some(Some((size, seal))) if !seal.log && seal.leaves() => Ok((size, seal.segments)),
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

/// What a stream still has to send; the permit frees its slot when the body drops, whether it
/// ended or the client left.
struct Sending {
    node: Arc<Node>,
    peers: Vec<String>,
    head: Option<Vec<u8>>,
    pieces: VecDeque<StreamPiece>,
    hasher: Context,
    done: bool,
    _slot: OwnedSemaphorePermit,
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
    let sent = match s.node.segment_from(&piece.segment, &s.peers).await {
        Ok(bytes) if bytes.len() as u64 == piece.segment_len => Ok(bytes),
        Ok(_) => Err("a segment is not the length its file lists"),
        Err(_) => Err("a segment of the stream could not be had"),
    };
    match sent {
        Ok(bytes) => {
            let chunk = if from == 0 && to == bytes.len() {
                Bytes::from(bytes)
            } else {
                Bytes::copy_from_slice(&bytes[from..to])
            };
            s.hasher.update(&chunk);
            Some((Ok(chunk), s))
        }
        Err(why) => {
            warn!(segment = %piece.segment, "{why}; the stream ends cut short");
            s.done = true;
            Some((Err(io::Error::other(why)), s))
        }
    }
}

/// The streamed answer for `parts` of `app`: refused before any byte if a ref is not held or the
/// node is serving as many streams as it will (`503 BUSY`).
pub(crate) async fn serve(
    node: &Arc<Node>,
    app: &AppRecord,
    parts: &[Part],
) -> Result<Response, ApiError> {
    let slot = Arc::clone(&node.view_streams)
        .try_acquire_owned()
        .map_err(|_| ApiError::busy("this node serves as many streams as it can; try again"))?;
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
        _slot: slot,
    };
    Ok((
        [(header::CONTENT_TYPE, STREAM_CONTENT_TYPE)],
        Body::from_stream(stream::unfold(sending, next)),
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
