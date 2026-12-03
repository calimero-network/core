//! Two things a file is made of.
//!
//! - **Segments** ([`SegmentWriter`], [`SegmentReader`], [`file_id`]): a sealed file of a
//!   component app is its plaintext cut into [`SEGMENT_BYTES`] segments, each named by its
//!   SHA-256, and the file by the hash of that list. A file is not encrypted on its own: it
//!   lives only on the TD's encrypted disk and moves only over sealed channels
//!   ([Files of component apps](https://calimero-network.github.io/core/protocol/blobs/#files-of-component-apps)).
//! - **A STREAM of AES-256-GCM chunks** under a fresh data key ([`FileSealer`], [`FileOpener`]),
//!   for bytes that leave the TD: the recovery disk's files. Layout: chunks concatenated, each
//!   `ciphertext || tag`; every chunk but the last holds [`CHUNK_BYTES`] of plaintext.

use eyre::{bail, eyre, Result as EyreResult};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use zeroize::{Zeroize, Zeroizing};

/// Plaintext bytes in every chunk but the last.
pub const CHUNK_BYTES: usize = 64 * 1024;
/// The AES-GCM tag closing each chunk.
pub const TAG_BYTES: usize = 16;

const AAD_PREFIX: &[u8] = b"calimero.file.v1"; // AAD of every chunk, then the last-chunk flag
const SEALED_CHUNK_BYTES: usize = CHUNK_BYTES + TAG_BYTES; // a chunk as stored
const SEGMENT_DOMAIN: &[u8] = b"calimero.file.segments.v2\0"; // prefix of a file id's preimage

/// Bytes of every segment of a file but the last (16 MiB).
pub const SEGMENT_BYTES: usize = 16 * 1024 * 1024;
/// The part size of an upload: one segment.
pub const PART_BYTES: usize = SEGMENT_BYTES;
const _: () = assert!(SEGMENT_BYTES <= crate::server::MAX_SEALED_BYTES); // a segment fits one sealed request

pub fn cipher(key: &[u8; 32]) -> LessSafeKey {
    // SAFETY: a 32-byte key is an AES-256 key.
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, key).expect("a 32-byte key"))
}

fn nonce(index: u64) -> Nonce {
    let mut bytes = [0u8; NONCE_LEN];
    bytes[4..].copy_from_slice(&index.to_be_bytes());
    Nonce::assume_unique_for_key(bytes)
}

fn aad(last: bool) -> Aad<[u8; AAD_PREFIX.len() + 1]> {
    let mut bytes = [0u8; AAD_PREFIX.len() + 1];
    bytes[..AAD_PREFIX.len()].copy_from_slice(AAD_PREFIX);
    bytes[AAD_PREFIX.len()] = u8::from(last);
    Aad::from(bytes)
}

/// The content type of a view answered as a stream.
pub const STREAM_CONTENT_TYPE: &str = "application/vnd.calimero.stream";
const MAX_STREAM_RECORD_BYTES: usize = 64 * 1024 * 1024; // the most a client buffers of a stream's record
const STREAM_HASH_BYTES: usize = 32; // the trailer: SHA-256 of the bytes sent

/// What a finished file adds up to.
pub struct Sealed {
    /// The ciphertext after what `write` returned.
    pub tail: Vec<u8>,
    /// Plaintext bytes.
    pub size: u64,
    /// SHA-256 of the plaintext.
    pub sha256: [u8; 32],
}

/// Encrypts plaintext fed in any split; holds at most one chunk.
pub struct FileSealer {
    key: Zeroizing<[u8; 32]>,
    cipher: LessSafeKey,
    buffer: Zeroizing<Vec<u8>>,
    index: u64,
    size: u64,
    hash: Context,
}

impl FileSealer {
    /// Bytes of the current partial chunk the sealer holds.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.buffer.len()
    }

    #[must_use]
    pub fn new() -> Self {
        Self::with_data_key(Zeroizing::new(calimero_identity::random::<32>()))
    }

    /// A sealer under `key`, for a key that seals one content only (a key derived from what it
    /// seals): the nonces are counters, so a key must never seal two different contents.
    #[must_use]
    pub fn with_key(key: [u8; 32]) -> Self {
        Self::with_data_key(Zeroizing::new(key))
    }

    fn with_data_key(key: Zeroizing<[u8; 32]>) -> Self {
        Self {
            cipher: cipher(&key),
            key,
            buffer: Zeroizing::new(Vec::with_capacity(CHUNK_BYTES + TAG_BYTES)),
            index: 0,
            size: 0,
            hash: Context::new(&SHA256),
        }
    }

    /// The file's data key, to be wrapped before it is stored.
    #[must_use]
    pub fn data_key(&self) -> &[u8; 32] {
        &self.key
    }

    /// [`Self::write`] for data after which more follows: a full chunk is sealed too, as it is
    /// not the last.
    pub fn write_more(&mut self, data: &[u8]) -> EyreResult<Vec<u8>> {
        let mut out = self.write(data)?;
        if self.buffer.len() == CHUNK_BYTES {
            self.seal_buffer(false, &mut out)?;
        }
        Ok(out)
    }

    /// Take more plaintext; returns the ciphertext of every chunk it completed.
    pub fn write(&mut self, mut data: &[u8]) -> EyreResult<Vec<u8>> {
        self.hash.update(data);
        self.size += data.len() as u64;
        let mut out = Vec::new();
        while !data.is_empty() {
            // A full chunk waits for more data: it is the last one only if none comes.
            if self.buffer.len() == CHUNK_BYTES {
                self.seal_buffer(false, &mut out)?;
            }
            let take = data.len().min(CHUNK_BYTES - self.buffer.len());
            self.buffer.extend_from_slice(&data[..take]);
            data = &data[take..];
        }
        Ok(out)
    }

    /// Seal the last chunk (empty for an empty file).
    pub fn finish(mut self) -> EyreResult<Sealed> {
        let mut tail = Vec::new();
        self.seal_buffer(true, &mut tail)?;
        let digest = self.hash.finish();
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(digest.as_ref());
        Ok(Sealed {
            tail,
            size: self.size,
            sha256,
        })
    }

    fn seal_buffer(&mut self, last: bool, out: &mut Vec<u8>) -> EyreResult<()> {
        self.cipher
            .seal_in_place_append_tag(nonce(self.index), aad(last), &mut *self.buffer)
            .map_err(|_| eyre!("cannot seal chunk {}", self.index))?;
        out.extend_from_slice(&self.buffer);
        self.buffer.clear();
        self.index += 1;
        Ok(())
    }
}

impl Default for FileSealer {
    fn default() -> Self {
        Self::new()
    }
}

/// Decrypts what [`FileSealer`] wrote, ciphertext fed in any split; holds at most one chunk.
pub struct FileOpener {
    cipher: LessSafeKey,
    buffer: Zeroizing<Vec<u8>>,
    index: u64,
    size: u64,
    hash: Context,
}

impl FileOpener {
    #[must_use]
    pub fn new(data_key: &[u8; 32]) -> Self {
        Self {
            cipher: cipher(data_key),
            buffer: Zeroizing::new(Vec::with_capacity(SEALED_CHUNK_BYTES + 1)),
            index: 0,
            size: 0,
            hash: Context::new(&SHA256),
        }
    }

    /// Take more ciphertext; returns the plaintext of every chunk it completed.
    /// The output is authentic but may be a prefix of the file: nothing is final
    /// until [`finish_expecting`](Self::finish_expecting) returns `Ok`.
    pub fn push(&mut self, mut data: &[u8]) -> EyreResult<Vec<u8>> {
        let mut out = Vec::new();
        while !data.is_empty() {
            let take = data.len().min(SEALED_CHUNK_BYTES + 1 - self.buffer.len());
            self.buffer.extend_from_slice(&data[..take]);
            data = &data[take..];
            // Bytes past a full chunk prove it was not the last.
            if self.buffer.len() > SEALED_CHUNK_BYTES {
                self.open_front(SEALED_CHUNK_BYTES, false, &mut out)?;
            }
        }
        Ok(out)
    }

    /// Open the last chunk and check the whole plaintext against the size and
    /// SHA-256 recorded when it was sealed: GCM does not commit to its key.
    pub fn finish_expecting(mut self, size: u64, sha256: &[u8; 32]) -> EyreResult<Vec<u8>> {
        let last = self.open_last()?;
        if self.size != size || self.hash.finish().as_ref() != sha256 {
            bail!("the file is not the one that was sealed");
        }
        Ok(last)
    }

    /// Open the last chunk; refuses a stream that ended early.
    fn open_last(&mut self) -> EyreResult<Vec<u8>> {
        if self.buffer.len() < TAG_BYTES {
            bail!("the file is truncated");
        }
        let mut out = Vec::new();
        self.open_front(self.buffer.len(), true, &mut out)?;
        Ok(out)
    }

    fn open_front(&mut self, len: usize, last: bool, out: &mut Vec<u8>) -> EyreResult<()> {
        let index = self.index;
        let chunk = &mut self.buffer[..len];
        let plain = self
            .cipher
            .open_in_place(nonce(index), aad(last), chunk)
            .map_err(|_| eyre!("chunk {index} does not open: the file is altered, truncated or under another key"))?;
        out.extend_from_slice(plain);
        self.hash.update(plain);
        self.size += plain.len() as u64;
        chunk.zeroize();
        self.buffer.drain(..len);
        self.index += 1;
        Ok(())
    }
}

/// One segment of a file, with its SHA-256.
pub struct Segment {
    pub hash: [u8; 32],
    pub bytes: Vec<u8>,
}

/// A finished file: its last segment (the rest after what `write` returned) and what the mark records.
pub struct SegmentedFile {
    pub last: Segment,
    /// Every segment's hash, in order.
    pub segments: Vec<[u8; 32]>,
    pub id: [u8; 32],
    /// Bytes of content.
    pub size: u64,
    /// SHA-256 of the content.
    pub sha256: [u8; 32],
}

/// The file id: a hash over the ordered segment hashes.
#[must_use]
pub fn file_id(segments: &[[u8; 32]]) -> [u8; 32] {
    let mut preimage = SEGMENT_DOMAIN.to_vec();
    preimage.extend_from_slice(
        &u32::try_from(segments.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    preimage.extend(segments.concat());
    calimero_identity::sha256(&preimage)
}

fn segment_of(bytes: Vec<u8>) -> Segment {
    Segment {
        hash: calimero_identity::sha256(&bytes),
        bytes,
    }
}

/// Cuts content fed in any split into segments; holds at most one segment. A full segment is
/// closed only once more content follows it, so a file is never closed by an empty segment.
pub struct SegmentWriter {
    pending: Vec<u8>,
    segments: Vec<[u8; 32]>,
    hasher: Context,
    size: u64,
}

impl SegmentWriter {
    #[must_use]
    pub fn new() -> Self {
        Self {
            pending: Vec::new(),
            segments: Vec::new(),
            hasher: Context::new(&SHA256),
            size: 0,
        }
    }

    /// Bytes the writer holds: the partial segment.
    #[must_use]
    pub fn buffered(&self) -> usize {
        self.pending.len()
    }

    /// Take more content; returns every segment it completed.
    pub fn write(&mut self, data: &[u8]) -> EyreResult<Vec<Segment>> {
        self.take(data);
        Ok(self.cut(false))
    }

    /// [`Self::write`] for a part after which more data follows: a full segment is closed at
    /// once, so a part of whole segments closes its segments.
    pub fn write_more(&mut self, data: &[u8]) -> EyreResult<Vec<Segment>> {
        self.take(data);
        Ok(self.cut(true))
    }

    fn take(&mut self, data: &[u8]) {
        self.hasher.update(data);
        self.size += data.len() as u64;
        self.pending.extend_from_slice(data);
    }

    fn cut(&mut self, more: bool) -> Vec<Segment> {
        let mut done = Vec::new();
        while self.pending.len() > SEGMENT_BYTES || (more && self.pending.len() == SEGMENT_BYTES) {
            let rest = self.pending.split_off(SEGMENT_BYTES);
            let segment = segment_of(std::mem::replace(&mut self.pending, rest));
            self.segments.push(segment.hash);
            done.push(segment);
        }
        done
    }

    /// Close the last segment.
    pub fn finish(mut self) -> EyreResult<SegmentedFile> {
        let last = segment_of(self.pending);
        self.segments.push(last.hash);
        let mut sha256 = [0u8; 32];
        sha256.copy_from_slice(self.hasher.finish().as_ref());
        Ok(SegmentedFile {
            id: file_id(&self.segments),
            segments: self.segments,
            last,
            size: self.size,
            sha256,
        })
    }
}

impl Default for SegmentWriter {
    fn default() -> Self {
        Self::new()
    }
}

/// Joins the segments of a file in order, checking each against the list, then the whole
/// against the content's size and SHA-256.
pub struct SegmentReader {
    segments: Vec<[u8; 32]>,
    next: usize,
    hasher: Context,
    size: u64,
}

impl SegmentReader {
    #[must_use]
    pub fn new(segments: Vec<[u8; 32]>) -> Self {
        Self {
            segments,
            next: 0,
            hasher: Context::new(&SHA256),
            size: 0,
        }
    }

    /// Check the next segment: its length and hash. The caller keeps the bytes, which are
    /// authentic but may be a prefix of the file until [`Self::finish_expecting`] returns `Ok`.
    pub fn check(&mut self, segment: &[u8]) -> EyreResult<()> {
        let Some(want) = self.segments.get(self.next) else {
            bail!("the file has no segment {}", self.next);
        };
        if self.next + 1 < self.segments.len() && segment.len() != SEGMENT_BYTES {
            bail!("segment {} is not a whole segment", self.next);
        }
        if calimero_identity::sha256(segment) != *want {
            bail!("segment {} is not the one the file lists", self.next);
        }
        self.next += 1;
        self.hasher.update(segment);
        self.size += segment.len() as u64;
        Ok(())
    }

    /// Prove the content's size and SHA-256; refuses a missing segment.
    pub fn finish_expecting(self, size: u64, sha256: &[u8; 32]) -> EyreResult<()> {
        if self.next != self.segments.len() {
            bail!("the file is missing segments");
        }
        if self.size != size || self.hasher.finish().as_ref() != sha256 {
            bail!("the file is not the size and hash it was recorded with");
        }
        Ok(())
    }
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
    /// Plain blobs (hex ids) whose records are in the state but whose bytes are not exported.
    pub plain_blobs: Vec<String>,
    /// Whether `missing` and `plain_blobs` are both empty.
    pub complete: bool,
}

/// What a streamed answer opens with: its total length and the pieces it sends, in order, and
/// for a whole-app export its manifest.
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
                || piece.len == 0
                || hex::decode(&piece.segment).map_or(true, |h| h.len() != 32)
            {
                bail!("the stream's record names a bad piece");
            }
            total = total
                .checked_add(piece.len)
                .ok_or_else(|| eyre!("the stream's record is too long"))?;
        }
        if total != self.size || self.pieces.is_empty() {
            bail!("the stream's record does not add up to its size");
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
            bail!("the stream went on past its trailer");
        }
        self.buf.extend_from_slice(chunk);
        loop {
            let Some(record) = &self.record else {
                let Some((len, rest)) = self.buf.split_first_chunk::<4>() else {
                    return Ok(());
                };
                let len = u32::from_be_bytes(*len) as usize;
                if len > MAX_STREAM_RECORD_BYTES {
                    bail!("the stream's record is too long");
                }
                if rest.len() < len {
                    return Ok(());
                }
                let record: StreamRecord = serde_json::from_slice(&rest[..len])?;
                record.check()?;
                self.buf = self.buf.split_off(4 + len);
                self.record = Some(record);
                continue;
            };
            if let Some(piece) = record.pieces.get(self.piece) {
                let len = usize::try_from(piece.len)?;
                if self.buf.len() < len {
                    return Ok(());
                }
                if piece.offset == 0 && piece.len == piece.segment_len {
                    let want = hex::decode(&piece.segment)?;
                    if calimero_identity::sha256(&self.buf[..len]).as_slice() != want {
                        bail!("segment {} is not the one the stream lists", self.piece);
                    }
                }
                self.hasher.update(&self.buf[..len]);
                let rest = self.buf.split_off(len);
                out.append(&mut self.buf);
                self.buf = rest;
                self.piece += 1;
                continue;
            }
            if self.buf.len() < STREAM_HASH_BYTES {
                return Ok(());
            }
            if self.hasher.clone().finish().as_ref() != &self.buf[..STREAM_HASH_BYTES] {
                bail!("the stream is not what its trailer hashes");
            }
            let mut trailer = [0u8; STREAM_HASH_BYTES];
            trailer.copy_from_slice(&self.buf[..STREAM_HASH_BYTES]);
            self.buf = self.buf.split_off(STREAM_HASH_BYTES);
            self.done = Some(trailer);
            if !self.buf.is_empty() {
                bail!("the stream went on past its trailer");
            }
            return Ok(());
        }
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
            _ => bail!("the stream ended before its trailer"),
        }
    }
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;

    const SIZES: [usize; 6] = [
        0,
        1,
        CHUNK_BYTES - 1,
        CHUNK_BYTES,
        CHUNK_BYTES + 1,
        3 * 1024 * 1024 + 512 * 1024,
    ];

    fn plaintext(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn seal(data: &[u8], split: usize) -> (Vec<u8>, [u8; 32], Sealed) {
        let mut sealer = FileSealer::new();
        let mut ciphertext = Vec::new();
        for piece in data.chunks(split.max(1)) {
            ciphertext.extend(sealer.write(piece).unwrap());
        }
        let key = *sealer.data_key();
        let sealed = sealer.finish().unwrap();
        ciphertext.extend_from_slice(&sealed.tail);
        (ciphertext, key, sealed)
    }

    fn open(ciphertext: &[u8], key: &[u8; 32], split: usize) -> EyreResult<Vec<u8>> {
        let mut opener = FileOpener::new(key);
        let mut out = Vec::new();
        for piece in ciphertext.chunks(split.max(1)) {
            out.extend(opener.push(piece)?);
        }
        out.extend(opener.open_last()?);
        Ok(out)
    }

    #[test]
    fn every_size_round_trips_in_odd_splits() {
        for len in SIZES {
            let data = plaintext(len);
            for (write_split, read_split) in [
                (7919, 4093),
                (CHUNK_BYTES, SEALED_CHUNK_BYTES),
                (1 << 20, 3),
            ] {
                let (ciphertext, key, _) = seal(&data, write_split);
                // 3-byte reads of the large file would be slow; only the small ones use them.
                let read_split = if len > CHUNK_BYTES * 2 {
                    read_split.max(4093)
                } else {
                    read_split
                };
                assert_eq!(open(&ciphertext, &key, read_split).unwrap(), data, "{len}");
            }
        }
    }

    #[test]
    fn the_size_and_hash_are_the_plaintexts() {
        for len in SIZES {
            let data = plaintext(len);
            let (_, _, sealed) = seal(&data, 10_000);
            assert_eq!(sealed.size, len as u64);
            assert_eq!(sealed.sha256.as_slice(), Sha256::digest(&data).as_slice());
        }
    }

    #[test]
    fn chunks_have_fixed_boundaries() {
        let (ciphertext, _, _) = seal(&plaintext(2 * CHUNK_BYTES + 5), 1000);
        assert_eq!(ciphertext.len(), 2 * SEALED_CHUNK_BYTES + 5 + TAG_BYTES);
        let (ciphertext, _, _) = seal(&plaintext(CHUNK_BYTES), 1000);
        assert_eq!(ciphertext.len(), SEALED_CHUNK_BYTES);
        let (ciphertext, _, _) = seal(&[], 1);
        assert_eq!(ciphertext.len(), TAG_BYTES);
    }

    #[test]
    fn every_file_gets_its_own_key() {
        assert_ne!(seal(b"a", 1).1, seal(b"a", 1).1);
    }

    #[test]
    fn a_truncated_file_does_not_open() {
        for len in [0, 1, CHUNK_BYTES, 2 * CHUNK_BYTES + 3] {
            let (ciphertext, key, _) = seal(&plaintext(len), 4096);
            for cut in [TAG_BYTES, SEALED_CHUNK_BYTES.min(ciphertext.len())] {
                assert!(
                    open(&ciphertext[..ciphertext.len() - cut], &key, 4096).is_err(),
                    "{len} minus {cut}"
                );
            }
        }
        assert!(open(&[], &[0; 32], 1).is_err());
    }

    #[test]
    fn a_file_cut_at_a_chunk_boundary_does_not_open() {
        let (ciphertext, key, _) = seal(&plaintext(2 * CHUNK_BYTES + 3), 4096);
        let whole_chunks = &ciphertext[..2 * SEALED_CHUNK_BYTES];
        assert!(open(whole_chunks, &key, 4096).is_err());
        assert!(open(&whole_chunks[..SEALED_CHUNK_BYTES], &key, 4096).is_err());
    }

    #[test]
    fn a_file_must_match_the_size_and_hash_it_was_sealed_with() {
        let data = plaintext(CHUNK_BYTES + 10);
        let (ciphertext, key, sealed) = seal(&data, 4096);
        let finish = |size: u64, sha256: &[u8; 32]| {
            let mut opener = FileOpener::new(&key);
            let mut out = opener.push(&ciphertext).unwrap();
            out.extend(opener.finish_expecting(size, sha256)?);
            Ok::<_, eyre::Report>(out)
        };
        assert_eq!(finish(sealed.size, &sealed.sha256).unwrap(), data);
        assert!(finish(sealed.size + 1, &sealed.sha256).is_err());
        assert!(finish(sealed.size, &[0; 32]).is_err());
    }

    #[test]
    fn a_dropped_middle_chunk_does_not_open() {
        let (mut ciphertext, key, _) = seal(&plaintext(3 * CHUNK_BYTES), 4096);
        ciphertext.drain(SEALED_CHUNK_BYTES..2 * SEALED_CHUNK_BYTES);
        assert!(open(&ciphertext, &key, 4096).is_err());
    }

    #[test]
    fn a_sealed_file_matches_its_known_answer() {
        let data = plaintext(CHUNK_BYTES + 3);
        let mut sealer = FileSealer::with_key([7; 32]);
        let mut ciphertext = sealer.write(&data).unwrap();
        let sealed = sealer.finish().unwrap();
        ciphertext.extend_from_slice(&sealed.tail);
        assert_eq!(ciphertext.len(), SEALED_CHUNK_BYTES + 3 + TAG_BYTES);
        assert_eq!(
            hex::encode(Sha256::digest(&ciphertext)),
            "20b93ca7624c2b4b57bd14723f9a5549bda5ffd1b9e7ff65ac3eeaffbbce29b1"
        );
        assert_eq!(
            hex::encode(sealed.sha256),
            "6859d9b53d73fd394a476c8cbf60367e041a0188a670fa853913becda71267fc"
        );
        assert_eq!(open(&ciphertext, &[7; 32], 4096).unwrap(), data);
    }

    #[test]
    fn data_after_the_last_chunk_does_not_open() {
        for len in [0, 10, CHUNK_BYTES] {
            let (mut ciphertext, key, _) = seal(&plaintext(len), 4096);
            ciphertext.extend_from_slice(&[0u8; TAG_BYTES]);
            assert!(open(&ciphertext, &key, 4096).is_err(), "{len}");
            ciphertext.truncate(ciphertext.len() - TAG_BYTES);
            ciphertext.push(0);
            assert!(
                open(&ciphertext, &key, 4096).is_err(),
                "{len} plus one byte"
            );
        }
    }

    #[test]
    fn a_reordered_chunk_does_not_open() {
        let (mut ciphertext, key, _) = seal(&plaintext(3 * CHUNK_BYTES), 4096);
        let (first, rest) = ciphertext.split_at_mut(SEALED_CHUNK_BYTES);
        first.swap_with_slice(&mut rest[..SEALED_CHUNK_BYTES]);
        assert!(open(&ciphertext, &key, 4096).is_err());
    }

    #[test]
    fn an_altered_chunk_does_not_open() {
        let (mut ciphertext, key, _) = seal(&plaintext(2 * CHUNK_BYTES), 4096);
        ciphertext[100] ^= 1;
        assert!(open(&ciphertext, &key, 4096).is_err());
    }

    #[test]
    fn a_wrong_key_does_not_open() {
        let (ciphertext, _, _) = seal(&plaintext(100), 4096);
        assert!(open(&ciphertext, &[9; 32], 4096).is_err());
    }

    #[test]
    fn neither_side_holds_more_than_a_chunk() {
        let data = plaintext(5 * CHUNK_BYTES);
        let mut sealer = FileSealer::new();
        let mut ciphertext = Vec::new();
        for piece in data.chunks(5000) {
            ciphertext.extend(sealer.write(piece).unwrap());
            assert!(sealer.buffer.len() <= CHUNK_BYTES);
        }
        let key = *sealer.data_key();
        ciphertext.extend(sealer.finish().unwrap().tail);
        let mut opener = FileOpener::new(&key);
        for piece in ciphertext.chunks(5000) {
            opener.push(piece).unwrap();
            assert!(opener.buffer.len() <= SEALED_CHUNK_BYTES);
        }
    }

    /// 2.5 segments of content, so the file is three segments.
    const SEGMENTED_LEN: usize = SEGMENT_BYTES * 5 / 2;

    struct Made {
        segments: Vec<Vec<u8>>,
        file: SegmentedFile,
    }

    fn make(data: &[u8], split: usize) -> Made {
        let mut writer = SegmentWriter::new();
        let mut segments = Vec::new();
        for piece in data.chunks(split.max(1)) {
            segments.extend(writer.write(piece).unwrap().into_iter().map(|s| s.bytes));
        }
        let file = writer.finish().unwrap();
        segments.push(file.last.bytes.clone());
        Made { segments, file }
    }

    fn join(made: &Made, segments: &[Vec<u8>]) -> EyreResult<Vec<u8>> {
        let mut reader = SegmentReader::new(made.file.segments.clone());
        let mut out = Vec::new();
        for segment in segments {
            reader.check(segment)?;
            out.extend_from_slice(segment);
        }
        reader.finish_expecting(made.file.size, &made.file.sha256)?;
        Ok(out)
    }

    #[test]
    fn two_and_a_half_segments_of_data_make_three_segments() {
        let data = plaintext(SEGMENTED_LEN);
        let made = make(&data, 1 << 20);
        let lens: Vec<usize> = made.segments.iter().map(Vec::len).collect();
        assert_eq!(lens, [SEGMENT_BYTES, SEGMENT_BYTES, SEGMENT_BYTES / 2]);
        assert_eq!(made.file.segments.len(), 3);
        for (segment, hash) in made.segments.iter().zip(&made.file.segments) {
            assert_eq!(Sha256::digest(segment).as_slice(), hash);
        }
        assert_eq!(made.file.size, SEGMENTED_LEN as u64);
        assert_eq!(
            made.file.sha256.as_slice(),
            Sha256::digest(&data).as_slice()
        );
    }

    #[test]
    fn cutting_ignores_the_split_the_writer_was_fed() {
        let data = plaintext(SEGMENTED_LEN);
        assert_eq!(make(&data, 7919).segments, make(&data, 3 << 20).segments);
    }

    /// The same content makes the same segments and id: files are named by what they hold.
    #[test]
    fn the_same_content_is_the_same_file() {
        let data = plaintext(70_000);
        assert_eq!(make(&data, 100).file.id, make(&data, 9).file.id);
        assert_ne!(make(&data, 100).file.id, make(&data[1..], 100).file.id);
    }

    #[test]
    fn a_file_of_exactly_one_full_segment_is_one_segment() {
        let made = make(&plaintext(SEGMENT_BYTES), 1 << 20);
        assert_eq!(made.segments.len(), 1);
        assert_eq!(made.segments[0].len(), SEGMENT_BYTES);
        let made = make(&plaintext(SEGMENT_BYTES + 1), 1 << 20);
        assert_eq!(made.segments.len(), 2);
        assert_eq!(made.segments[1].len(), 1);
        let made = make(&[], 1);
        assert_eq!(made.segments.len(), 1);
        assert!(made.segments[0].is_empty());
    }

    #[test]
    fn the_reader_joins_the_segments_back() {
        let data = plaintext(SEGMENTED_LEN);
        let made = make(&data, 1 << 20);
        assert_eq!(join(&made, &made.segments).unwrap(), data);
        let small = make(&plaintext(10), 4);
        assert_eq!(join(&small, &small.segments).unwrap(), plaintext(10));
    }

    #[test]
    fn a_flipped_byte_in_any_segment_fails() {
        let made = make(&plaintext(SEGMENTED_LEN), 1 << 20);
        for k in 0..made.segments.len() {
            let mut segments = made.segments.clone();
            segments[k][1000] ^= 1;
            assert!(join(&made, &segments).is_err(), "segment {k}");
        }
    }

    #[test]
    fn a_swapped_pair_fails() {
        let made = make(&plaintext(SEGMENTED_LEN), 1 << 20);
        let mut segments = made.segments.clone();
        segments.swap(0, 1);
        assert!(join(&made, &segments).is_err());
    }

    #[test]
    fn a_dropped_last_segment_fails() {
        let made = make(&plaintext(SEGMENTED_LEN), 1 << 20);
        assert!(join(&made, &made.segments[..2]).is_err());
    }

    #[test]
    fn an_extra_segment_fails() {
        let made = make(&plaintext(10), 4);
        let mut segments = made.segments.clone();
        segments.push(made.segments[0].clone());
        assert!(join(&made, &segments).is_err());
    }

    /// Segments that check out against a list but not against the recorded size and hash
    /// (a mark naming another file's list) do not pass.
    #[test]
    fn a_list_that_is_not_the_recorded_content_fails() {
        let made = make(&plaintext(10), 4);
        let mut reader = SegmentReader::new(made.file.segments.clone());
        reader.check(&made.segments[0]).unwrap();
        assert!(reader.finish_expecting(11, &made.file.sha256).is_err());
        let mut reader = SegmentReader::new(made.file.segments.clone());
        reader.check(&made.segments[0]).unwrap();
        assert!(reader.finish_expecting(10, &[0; 32]).is_err());
    }

    #[test]
    fn the_id_changes_with_any_list_change() {
        let a = [[1u8; 32], [2; 32], [3; 32]];
        let id = file_id(&a);
        assert_eq!(id, file_id(&a));
        assert_ne!(id, file_id(&a[..2]));
        assert_ne!(id, file_id(&[a[1], a[0], a[2]]));
        assert_ne!(id, file_id(&[a[0], a[1], [4; 32]]));
        assert_ne!(id, file_id(&[a[0], a[1], a[2], a[2]]));
        assert_ne!(file_id(&a[..1]), a[0]);
    }

    #[test]
    fn one_write_of_many_segments_makes_the_segments_many_small_writes_do() {
        let data = plaintext(SEGMENTED_LEN);
        let small = make(&data, 1 << 20);
        let whole = make(&data, data.len());
        assert_eq!(whole.segments, small.segments);
        assert_eq!(join(&whole, &whole.segments).unwrap(), data);
    }

    #[test]
    fn the_id_matches_its_known_answer() {
        let mut preimage = b"calimero.file.segments.v2\0".to_vec();
        preimage.extend_from_slice(&2u32.to_be_bytes());
        preimage.extend_from_slice(&[1; 32]);
        preimage.extend_from_slice(&[2; 32]);
        assert_eq!(
            file_id(&[[1; 32], [2; 32]]).as_slice(),
            Sha256::digest(&preimage).as_slice()
        );
    }

    #[test]
    fn the_writer_holds_at_most_one_segment() {
        let mut writer = SegmentWriter::new();
        for piece in plaintext(SEGMENTED_LEN).chunks(1 << 20) {
            writer.write(piece).unwrap();
            assert!(writer.buffered() <= SEGMENT_BYTES);
        }
    }

    #[test]
    fn a_full_part_closes_its_segment_and_the_file_is_the_one_a_single_write_makes() {
        let data = plaintext(2 * PART_BYTES + 1000);
        let mut parted = SegmentWriter::new();
        let mut segments = Vec::new();
        for part in data[..2 * PART_BYTES].chunks(PART_BYTES) {
            let done = parted.write_more(part).unwrap();
            assert_eq!(done.len(), 1, "a full part closes one segment at once");
            assert_eq!(done[0].bytes.len(), SEGMENT_BYTES);
            assert_eq!(parted.buffered(), 0);
            segments.extend(done.into_iter().map(|s| s.bytes));
        }
        assert!(parted.write(&data[2 * PART_BYTES..]).unwrap().is_empty());
        segments.push(parted.finish().unwrap().last.bytes);
        assert_eq!(segments, make(&data, data.len()).segments);
    }

    fn piece_of(segment: &[u8], offset: u64, len: u64) -> StreamPiece {
        StreamPiece {
            segment: hex::encode(Sha256::digest(segment)),
            segment_len: segment.len() as u64,
            offset,
            len,
        }
    }

    /// The answer for `pieces` of `segments`: head, bytes, trailer, as a node sends it.
    fn answer(segments: &[&[u8]], pieces: Vec<StreamPiece>) -> Vec<u8> {
        let mut body = Vec::new();
        for (segment, piece) in segments.iter().zip(&pieces) {
            let from = piece.offset as usize;
            body.extend_from_slice(&segment[from..from + piece.len as usize]);
        }
        let record = StreamRecord {
            size: body.len() as u64,
            pieces,
            manifest: None,
        };
        let mut wire = record.head().unwrap();
        wire.extend_from_slice(&body);
        wire.extend_from_slice(&Sha256::digest(&body));
        wire
    }

    fn read_in(wire: &[u8], split: usize) -> EyreResult<(Vec<u8>, u64)> {
        let (mut reader, mut out) = (StreamReader::new(), Vec::new());
        for chunk in wire.chunks(split) {
            reader.push(chunk, &mut out)?;
        }
        let (size, _sha256) = reader.finish()?;
        Ok((out, size))
    }

    #[test]
    fn a_stream_reads_back_whole_and_ranged_however_it_is_split() {
        let (a, b) = (plaintext(1000), plaintext(700));
        let wire = answer(
            &[&a, &b],
            vec![piece_of(&a, 0, 1000), piece_of(&b, 100, 200)],
        );
        let want = [a.clone(), b[100..300].to_vec()].concat();
        for split in [1, 7, 64, wire.len()] {
            assert_eq!(
                read_in(&wire, split).unwrap(),
                (want.clone(), 1200),
                "{split}"
            );
        }
    }

    #[test]
    fn a_corrupted_segment_a_truncated_stream_and_a_bad_trailer_are_each_refused() {
        let a = plaintext(1000);
        let wire = answer(&[&a], vec![piece_of(&a, 0, 1000)]);
        let head = wire.len() - 1000 - 32;
        let mut corrupt = wire.clone();
        corrupt[head + 5] ^= 1;
        let e = read_in(&corrupt, 100).unwrap_err().to_string();
        assert!(e.contains("not the one the stream lists"), "{e}");
        for cut in [3, head, head + 500, wire.len() - 1] {
            let e = read_in(&wire[..cut], 100).unwrap_err().to_string();
            assert!(e.contains("before its trailer"), "{cut}: {e}");
        }
        let mut trailer = wire.clone();
        *trailer.last_mut().unwrap() ^= 1;
        let e = read_in(&trailer, 100).unwrap_err().to_string();
        assert!(e.contains("trailer"), "{e}");
        let mut long = wire;
        long.push(0);
        let e = read_in(&long, 100).unwrap_err().to_string();
        assert!(e.contains("past its trailer"), "{e}");
    }

    #[test]
    fn a_ranged_piece_is_covered_by_the_trailer_alone() {
        let a = plaintext(1000);
        let wire = answer(&[&a], vec![piece_of(&a, 10, 20)]);
        let at = wire.len() - 32 - 20;
        let mut corrupt = wire;
        corrupt[at] ^= 1;
        let e = read_in(&corrupt, 100).unwrap_err().to_string();
        assert!(e.contains("trailer"), "{e}");
    }

    #[test]
    fn a_record_that_does_not_add_up_is_refused() {
        let a = plaintext(100);
        let good = piece_of(&a, 0, 100);
        let bad_pieces = [
            StreamPiece {
                len: 0,
                ..good.clone()
            },
            StreamPiece {
                offset: 1,
                ..good.clone()
            },
            StreamPiece {
                offset: u64::MAX,
                ..good.clone()
            },
            StreamPiece {
                segment: "zz".into(),
                ..good.clone()
            },
            StreamPiece {
                segment_len: SEGMENT_BYTES as u64 + 1,
                ..good.clone()
            },
        ];
        for piece in bad_pieces {
            let head = StreamRecord {
                size: piece.len,
                pieces: vec![piece],
                manifest: None,
            }
            .head()
            .unwrap();
            assert!(StreamReader::new().push(&head, &mut Vec::new()).is_err());
        }
        for (size, pieces) in [(99, vec![good.clone()]), (0, Vec::new())] {
            let head = StreamRecord {
                size,
                pieces,
                manifest: None,
            }
            .head()
            .unwrap();
            assert!(StreamReader::new().push(&head, &mut Vec::new()).is_err());
        }
        let over = (MAX_STREAM_RECORD_BYTES as u32 + 1).to_be_bytes();
        assert!(StreamReader::new().push(&over, &mut Vec::new()).is_err());
    }
}
