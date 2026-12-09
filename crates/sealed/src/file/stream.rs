//! A view answered as a stream of byte parts: its record, the reader that checks the bytes as
//! they arrive and a builder of the wire for tests.

use eyre::{eyre, Result as EyreResult};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};

use super::SEGMENT_BYTES;

const MAX_STREAM_RECORD_BYTES: usize = 64 * 1024 * 1024; // the most a client buffers of a stream's record
const STREAM_HASH_BYTES: usize = 32; // the trailer: SHA-256 of the bytes sent

/// Why a stream was refused: its record does not hold up (`BadAnswer`), or its bytes are not what
/// the record and trailer say (`Tampered`). A reader's error downcasts to this.
#[derive(Debug, thiserror::Error)]
pub enum StreamFault {
    #[error("{0}")]
    BadAnswer(String),
    #[error("{0}")]
    Tampered(String),
}

fn bad(message: &str) -> eyre::Report {
    StreamFault::BadAnswer(message.to_owned()).into()
}

fn tampered(message: String) -> eyre::Report {
    StreamFault::Tampered(message).into()
}

/// The part of one segment a stream sends: `len` bytes from `offset` of a segment of `segment_len` bytes whose SHA-256 is `segment`.
/// A whole-segment piece is checked against it; a partial one only by the trailer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamPiece {
    pub segment: String,
    pub segment_len: u64,
    pub offset: u64,
    pub len: u64,
}

/// The pieces of one part: the segments of a file of `size` bytes it covers, each cut to `range`
/// (the whole file if none). An empty file is the one piece of its empty segment.
///
/// # Errors
/// A range that is empty or outside the file, or segments that do not fit its size.
pub fn pieces_of(
    size: u64,
    segments: &[String],
    range: Option<(u64, u64)>,
) -> EyreResult<Vec<StreamPiece>> {
    let wrong = || eyre!("a streamed range is outside its file");
    let segment_bytes = SEGMENT_BYTES as u64;
    if size == 0 {
        let [segment] = segments else {
            return Err(wrong());
        };
        if range.is_some() {
            return Err(wrong());
        }
        return Ok(vec![StreamPiece {
            segment: segment.clone(),
            segment_len: 0,
            offset: 0,
            len: 0,
        }]);
    }
    let (start, end) = range.unwrap_or((0, size));
    if start >= end || end > size || segments.len() as u64 != size.div_ceil(segment_bytes) {
        return Err(wrong());
    }
    (start / segment_bytes..=(end - 1) / segment_bytes)
        .map(|k| {
            let at = k * segment_bytes;
            let segment_len = segment_bytes.min(size - at);
            let (from, to) = (start.max(at) - at, end.min(at + segment_len) - at);
            Ok(StreamPiece {
                segment: segments.get(usize::try_from(k)?).ok_or_else(wrong)?.clone(),
                segment_len,
                offset: from,
                len: to - from,
            })
        })
        .collect()
}

/// A file of a whole-app export: its id, size, SHA-256 and segment hashes (hex).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportRef {
    pub id: String,
    pub size: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    pub segments: Vec<String>,
}

/// What a whole-app export opens with: the app's state as a file of rows and every ref the app
/// held at log index `index`; the stream's bytes are the state, then each ref, in this order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExportManifest {
    pub app: String,
    pub index: u64,
    pub at_ms: u64,
    pub state: ExportRef,
    pub refs: Vec<ExportRef>,
    /// Files (hex ids) the app holds whose segments the node could not fetch; none are in `refs`.
    pub missing: Vec<String>,
    /// Whether `missing` is empty.
    pub complete: bool,
}

/// What a streamed answer opens with: its total length and the pieces it sends, in order, and
/// for a whole-app export its manifest. An empty file is one piece of its empty segment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StreamRecord {
    pub size: u64,
    pub pieces: Vec<StreamPiece>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest: Option<ExportManifest>,
}

impl StreamRecord {
    /// The answer's head: the record's length (u32, big endian), then the record as JSON. The
    /// answer goes on with the pieces' bytes and ends with their SHA-256.
    pub fn head(&self) -> EyreResult<Vec<u8>> {
        let record = serde_json::to_vec(self)?;
        let len =
            u32::try_from(record.len()).map_err(|_| eyre!("the stream's record is too long"))?;
        let mut head = len.to_be_bytes().to_vec();
        head.extend_from_slice(&record);
        Ok(head)
    }

    fn check(&self) -> EyreResult<()> {
        let mut total = 0u64;
        for piece in &self.pieces {
            let whole = usize::try_from(piece.segment_len).is_ok_and(|n| n <= SEGMENT_BYTES);
            let inside = piece
                .offset
                .checked_add(piece.len)
                .is_some_and(|end| end <= piece.segment_len);
            if !whole
                || !inside
                || (piece.len == 0 && piece.segment_len != 0)
                || hex::decode(&piece.segment).map_or(true, |h| h.len() != 32)
            {
                return Err(bad("the stream's record names a bad piece"));
            }
            total = total
                .checked_add(piece.len)
                .ok_or_else(|| bad("the stream's record is too long"))?;
        }
        if total != self.size || self.pieces.is_empty() {
            return Err(bad("the stream's record does not add up to its size"));
        }
        Ok(())
    }
}

/// Reads a streamed answer as it arrives: a whole segment is checked against its stored hash, a ranged piece
/// only by the closing trailer, which must match every byte passed on. Memory stays at one segment.
pub struct StreamReader {
    buf: Vec<u8>,
    record: Option<StreamRecord>,
    piece: usize,
    hasher: Context,
    done: Option<[u8; 32]>,
}

impl Default for StreamReader {
    fn default() -> Self {
        Self::new()
    }
}

impl StreamReader {
    #[must_use]
    pub fn new() -> Self {
        Self {
            buf: Vec::new(),
            record: None,
            piece: 0,
            hasher: Context::new(&SHA256),
            done: None,
        }
    }

    /// Takes the next bytes of the answer and appends the authentic plaintext they complete to
    /// `out`; an error means the answer is not to be trusted.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) -> EyreResult<()> {
        if self.done.is_some() && !chunk.is_empty() {
            return Err(tampered("the stream went on past its trailer".into()));
        }
        self.buf.extend_from_slice(chunk);
        while if self.record.is_none() {
            self.read_record()?
        } else {
            self.read_piece(out)?
        } {}
        Ok(())
    }

    /// Reads the record once whole; whether it did.
    fn read_record(&mut self) -> EyreResult<bool> {
        let Some((len, rest)) = self.buf.split_first_chunk::<4>() else {
            return Ok(false);
        };
        let len = u32::from_be_bytes(*len) as usize;
        if len > MAX_STREAM_RECORD_BYTES {
            return Err(bad("the stream's record is too long"));
        }
        if rest.len() < len {
            return Ok(false);
        }
        let record: StreamRecord = serde_json::from_slice(&rest[..len])
            .map_err(|_| bad("the stream's record is not one"))?;
        record.check()?;
        self.buf = self.buf.split_off(4 + len);
        self.record = Some(record);
        Ok(true)
    }

    /// Passes on the next piece once whole, checked when it is a whole segment; the trailer when
    /// no piece is left. Whether it made progress.
    fn read_piece(&mut self, out: &mut Vec<u8>) -> EyreResult<bool> {
        let piece = (self.record.as_ref()).and_then(|r| r.pieces.get(self.piece));
        let Some(piece) = piece.cloned() else {
            return self.read_trailer();
        };
        let len = usize::try_from(piece.len)?;
        if self.buf.len() < len {
            return Ok(false);
        }
        if piece.offset == 0 && piece.len == piece.segment_len {
            let want = hex::decode(&piece.segment)?;
            if calimero_identity::sha256(&self.buf[..len]).as_slice() != want {
                return Err(tampered(format!(
                    "segment {} is not the one the stream lists",
                    self.piece
                )));
            }
        }
        self.hasher.update(&self.buf[..len]);
        let rest = self.buf.split_off(len);
        out.append(&mut self.buf);
        self.buf = rest;
        self.piece += 1;
        Ok(true)
    }

    /// Checks the trailer against every byte passed on; false once it is, as the stream is over.
    fn read_trailer(&mut self) -> EyreResult<bool> {
        if self.buf.len() < STREAM_HASH_BYTES {
            return Ok(false);
        }
        if self.hasher.clone().finish().as_ref() != &self.buf[..STREAM_HASH_BYTES] {
            return Err(tampered("the stream is not what its trailer hashes".into()));
        }
        let mut trailer = [0u8; STREAM_HASH_BYTES];
        trailer.copy_from_slice(&self.buf[..STREAM_HASH_BYTES]);
        self.buf = self.buf.split_off(STREAM_HASH_BYTES);
        self.done = Some(trailer);
        if !self.buf.is_empty() {
            return Err(tampered("the stream went on past its trailer".into()));
        }
        Ok(false)
    }

    /// The stream's record, once its head has arrived.
    #[must_use]
    pub fn record(&self) -> Option<&StreamRecord> {
        self.record.as_ref()
    }

    /// The stream's total length and SHA-256 once it ended whole; an error for one cut short.
    pub fn finish(self) -> EyreResult<(u64, [u8; 32])> {
        match (self.done, self.record) {
            (Some(sha256), Some(record)) => Ok((record.size, sha256)),
            _ => Err(tampered("the stream ended before its trailer".into())),
        }
    }
}

/// A stream as a node sends it, for tests: the record of `pieces` as `(segment, offset, len)`
/// of whole segments, their bytes, then the SHA-256 of those bytes.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn stream_wire(pieces: &[(&[u8], u64, u64)]) -> Vec<u8> {
    let mut body = Vec::new();
    let mut record = Vec::new();
    for (segment, offset, len) in pieces {
        let from = usize::try_from(*offset).unwrap_or(usize::MAX);
        body.extend_from_slice(&segment[from..from + usize::try_from(*len).unwrap_or(usize::MAX)]);
        record.push(StreamPiece {
            segment: hex::encode(calimero_identity::sha256(segment)),
            segment_len: segment.len() as u64,
            offset: *offset,
            len: *len,
        });
    }
    let record = StreamRecord {
        size: body.len() as u64,
        pieces: record,
        manifest: None,
    };
    let mut wire = record.head().unwrap_or_default();
    wire.extend_from_slice(&body);
    wire.extend_from_slice(&calimero_identity::sha256(&body));
    wire
}

#[cfg(test)]
mod tests;
