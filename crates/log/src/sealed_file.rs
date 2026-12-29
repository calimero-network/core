//! A backup file: a header, frames sealed one by one under a key of the file's own, a closing frame
//! and, where a table is read first, a footer that says where it is.
//!
//! All numbers are big-endian. The header is `MAGIC`, the format number (4 bytes), the kind of
//! file (1), three zero bytes and a random salt (32). A frame is its kind (1), the length of what
//! follows (4), and the nonce, ciphertext and tag. The header, the frame's position in the file,
//! its kind, its length and the caller's context are bound to it, so a frame moved, dropped,
//! swapped or taken from another file does not open. What a frame seals is compressed and padded
//! (`squeeze`): the length anyone can read is a whole number of steps, some of them random.
//!
//! Spec: [The state of a minute](https://calimero-network.github.io/core/protocol/operator/#the-state-of-a-minute)

use std::io::{ErrorKind, Read, Seek, SeekFrom, Write};

use ring::rand::{SecureRandom, SystemRandom};

use crate::squeeze::{most, squeeze, unsqueeze, whole};
use crate::store::{derive, Sealer};

const MAGIC: &[u8; 8] = b"CALIBKUP";
const HEADER_BYTES: usize = 48;
const FOOTER_BYTES: u64 = 16;
const FRAME_HEAD_BYTES: u64 = 5;
const SEALING_BYTES: usize = 28; // a nonce and a tag
const KEY_LABEL: &str = "calimero.backup.file.v2";
/// The kind of the frame every file ends with.
const LAST: u8 = 7;
/// A list's frame stops growing past this many bytes.
const LIST_FRAME_BYTES: usize = 1024 * 1024;

/// Why a backup file does not read. Neither is ever "there is no such file": a caller that finds one
/// of these has a backup it cannot use, and says so.
#[derive(Debug, thiserror::Error)]
pub enum FileError {
    /// Changed, cut, moved, of another cluster, or not a backup file at all.
    #[error("{0}")]
    Damaged(String),
    /// Of a format this release does not read. The number is not sealed: a damaged file may say it.
    #[error("a backup file of format {found}; this release reads format {reads}")]
    Format { found: u32, reads: u32 },
    /// It names something its reader must know, and this release does not.
    #[error("it needs a later release to read it: {0:?}")]
    NeedsLater(String),
}

/// A [`FileError::Damaged`] that says `why`.
pub fn damaged(why: impl Into<String>) -> eyre::Report {
    FileError::Damaged(why.into()).into()
}

/// What a file's first bytes say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Header {
    pub format: u32,
    pub kind: u8,
    salt: [u8; 32],
}

impl Header {
    fn new(format: u32, kind: u8) -> eyre::Result<Self> {
        let mut salt = [0; 32];
        (SystemRandom::new().fill(&mut salt)).map_err(|_| eyre::eyre!("no randomness"))?;
        Ok(Self { format, kind, salt })
    }

    fn to_bytes(self) -> [u8; HEADER_BYTES] {
        let mut out = [0; HEADER_BYTES];
        out[..8].copy_from_slice(MAGIC);
        out[8..12].copy_from_slice(&self.format.to_be_bytes());
        out[12] = self.kind;
        out[16..].copy_from_slice(&self.salt);
        out
    }

    /// The magic and the format come first and alone: what follows is a later format's to change.
    fn read(r: &mut impl Read, reads: u32) -> eyre::Result<Self> {
        let mut b = [0; HEADER_BYTES];
        let (start, rest) = b.split_at_mut(12);
        r.read_exact(start)
            .map_err(|e| ended(e, "not a backup file: it is too short"))?;
        eyre::ensure!(start[..8] == *MAGIC, damaged("not a backup file"));
        let found = u32::from_be_bytes(start[8..].try_into()?);
        eyre::ensure!(found == reads, FileError::Format { found, reads });
        r.read_exact(rest)
            .map_err(|e| ended(e, "a backup file is cut"))?;
        eyre::ensure!(
            b[13..16] == [0; 3],
            damaged("a backup file's header is not one")
        );
        Ok(Self {
            format: u32::from_be_bytes(b[8..12].try_into()?),
            kind: b[12],
            salt: b[16..].try_into()?,
        })
    }

    fn sealer(&self, storage_key: &[u8; 32]) -> Sealer {
        let label = derive(storage_key, KEY_LABEL);
        let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &label);
        let mut out = [0; 32];
        out.copy_from_slice(ring::hmac::sign(&key, &self.salt).as_ref());
        Sealer::new(&out)
    }

    fn bound(&self, position: u64, kind: u8, len: u32, context: &[u8]) -> Vec<u8> {
        let mut out = self.to_bytes().to_vec();
        out.extend_from_slice(&position.to_be_bytes());
        out.push(kind);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(context);
        out
    }
}

/// The most bytes in a frame that takes no more than `cap`, its padding and its sealing included.
const fn most_in(cap: u32) -> usize {
    most((cap as usize).saturating_sub(SEALING_BYTES))
}

fn ended(e: std::io::Error, why: &str) -> eyre::Report {
    if e.kind() == ErrorKind::UnexpectedEof {
        damaged(why)
    } else {
        e.into()
    }
}

/// Where a frame starts: its place in the file, and how many frames are before it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FrameAt {
    pub offset: u64,
    pub position: u64,
}

impl FrameAt {
    fn to_bytes(self) -> [u8; FOOTER_BYTES as usize] {
        let mut out = [0; FOOTER_BYTES as usize];
        out[..8].copy_from_slice(&self.offset.to_be_bytes());
        out[8..].copy_from_slice(&self.position.to_be_bytes());
        out
    }

    fn from_bytes(b: &[u8]) -> eyre::Result<Self> {
        eyre::ensure!(
            b.len() == 16,
            damaged("a backup file's closing frame is not one")
        );
        Ok(Self {
            offset: u64::from_be_bytes(b[..8].try_into()?),
            position: u64::from_be_bytes(b[8..].try_into()?),
        })
    }
}

/// A backup file being written.
pub struct FrameSink<W> {
    out: W,
    header: Header,
    sealer: Sealer,
    /// As its reader's: a frame no reader takes is not written.
    cap: u32,
    at: FrameAt,
}

impl<W: Write> FrameSink<W> {
    pub fn new(
        mut out: W,
        storage_key: &[u8; 32],
        (format, kind): (u32, u8),
        cap: u32,
    ) -> eyre::Result<Self> {
        let header = Header::new(format, kind)?;
        out.write_all(&header.to_bytes())?;
        Ok(Self {
            out,
            sealer: header.sealer(storage_key),
            header,
            cap,
            at: FrameAt {
                offset: HEADER_BYTES as u64,
                position: 0,
            },
        })
    }

    /// Where the next frame goes.
    #[must_use]
    pub const fn at(&self) -> FrameAt {
        self.at
    }

    pub fn frame(&mut self, kind: u8, context: &[u8], plain: &[u8]) -> eyre::Result<()> {
        self.frame_with(kind, context, plain, false)
    }

    /// [`Self::frame`], but one with a `secret` in it is not compressed.
    pub fn frame_with(
        &mut self,
        kind: u8,
        context: &[u8],
        plain: &[u8],
        secret: bool,
    ) -> eyre::Result<()> {
        eyre::ensure!(kind != LAST, "only `finish` writes the closing frame");
        self.put(kind, context, plain, secret)
    }

    fn put(&mut self, kind: u8, context: &[u8], plain: &[u8], secret: bool) -> eyre::Result<()> {
        let bytes = plain.len();
        eyre::ensure!(
            bytes <= most_in(self.cap),
            "a frame of {bytes} bytes is too large"
        );
        let kept = if secret { whole(plain) } else { squeeze(plain) }?;
        let len = u32::try_from(kept.len() + SEALING_BYTES)?;
        let bound = self.header.bound(self.at.position, kind, len, context);
        let sealed = self.sealer.seal(&bound, &kept)?;
        self.out.write_all(&[kind])?;
        self.out.write_all(&len.to_be_bytes())?;
        self.out.write_all(&sealed)?;
        self.at.offset += FRAME_HEAD_BYTES + u64::from(len);
        self.at.position += 1;
        Ok(())
    }

    /// Close the file. `table`: where the frames to read first start; a footer then says so.
    pub fn finish(mut self, context: &[u8], table: Option<FrameAt>) -> eyre::Result<W> {
        let first = table.map_or_else(Vec::new, |t| t.to_bytes().to_vec());
        self.put(LAST, context, &first, false)?;
        self.out.write_all(&first)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

/// A frame as it was read.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame {
    Of(u8, Vec<u8>),
    /// The closing frame, with nothing after it.
    Last,
}

/// A backup file being read. Nothing it says is trusted before the frame that says it opened.
pub struct FrameSource<R> {
    from: R,
    header: Header,
    sealer: Sealer,
    /// The most bytes a frame may take, its sealing included, compressed or not.
    cap: u32,
    size: u64,
    at: FrameAt,
    /// Where the footer said the table starts, once it was followed.
    table: Option<FrameAt>,
}

impl<R: Read + Seek> FrameSource<R> {
    /// The backup file `from`, if it is of `format`.
    pub fn open(mut from: R, storage_key: &[u8; 32], format: u32, cap: u32) -> eyre::Result<Self> {
        let size = from.seek(SeekFrom::End(0))?;
        let _start = from.seek(SeekFrom::Start(0))?;
        let header = Header::read(&mut from, format)?;
        Ok(Self {
            from,
            sealer: header.sealer(storage_key),
            header,
            cap,
            size,
            at: FrameAt {
                offset: HEADER_BYTES as u64,
                position: 0,
            },
            table: None,
        })
    }

    #[must_use]
    pub const fn header(&self) -> Header {
        self.header
    }

    #[must_use]
    pub const fn at(&self) -> FrameAt {
        self.at
    }

    /// Go to the frame at `to`, which the file's table names.
    pub fn go_to(&mut self, to: FrameAt) -> eyre::Result<()> {
        eyre::ensure!(
            to.offset >= HEADER_BYTES as u64 && to.offset < self.size,
            damaged("a backup file names a frame outside it")
        );
        let _at = self.from.seek(SeekFrom::Start(to.offset))?;
        self.at = to;
        Ok(())
    }

    /// Go where the footer says the table starts. It is not sealed: only [`Frame::Last`], read
    /// after the table, says that it is where the writer put it.
    pub fn go_to_table(&mut self) -> eyre::Result<()> {
        let footer = (self.size.checked_sub(FOOTER_BYTES))
            .filter(|at| *at >= HEADER_BYTES as u64)
            .ok_or_else(|| damaged("a backup file has no footer"))?;
        let _at = self.from.seek(SeekFrom::Start(footer))?;
        let mut b = [0; FOOTER_BYTES as usize];
        self.from.read_exact(&mut b)?;
        let table = FrameAt::from_bytes(&b)?;
        self.go_to(table)?;
        self.table = Some(table);
        Ok(())
    }

    /// The next frame, bound to `context`. One of a kind the caller does not know is the caller's
    /// to pass over: it was opened and counted as any other.
    pub fn next(&mut self, context: &[u8]) -> eyre::Result<Frame> {
        let cut = "a backup file ends before its closing frame";
        let mut head = [0; FRAME_HEAD_BYTES as usize];
        (self.from.read_exact(&mut head)).map_err(|e| ended(e, cut))?;
        let (kind, len) = (head[0], u32::from_be_bytes(head[1..].try_into()?));
        let next = self.at.offset + FRAME_HEAD_BYTES + u64::from(len);
        eyre::ensure!(
            len <= self.cap,
            damaged("a backup file's frame is too large")
        );
        eyre::ensure!(next <= self.size, damaged(cut));
        let mut sealed = vec![0; len as usize];
        (self.from.read_exact(&mut sealed)).map_err(|e| ended(e, cut))?;
        let bound = self.header.bound(self.at.position, kind, len, context);
        let kept = (self.sealer.open(&bound, &sealed)).map_err(|_| {
            let n = self.at.position;
            damaged(format!("frame {n} of a backup file does not open: it was changed or moved, or is of another cluster"))
        })?;
        let plain = unsqueeze(&kept, most_in(self.cap))?;
        self.at = FrameAt {
            offset: next,
            position: self.at.position + 1,
        };
        if kind != LAST {
            return Ok(Frame::Of(kind, plain));
        }
        let mut end = next;
        if !plain.is_empty() {
            let table = FrameAt::from_bytes(&plain)?;
            let mut footer = [0; FOOTER_BYTES as usize];
            (self.from.read_exact(&mut footer)).map_err(|e| ended(e, "a backup file is cut"))?;
            eyre::ensure!(
                footer == table.to_bytes() && self.table.is_none_or(|t| t == table),
                damaged("a backup file's footer is not the one it was written with")
            );
            end += FOOTER_BYTES;
        }
        eyre::ensure!(
            end == self.size,
            damaged("a backup file has bytes past its end")
        );
        Ok(Frame::Last)
    }
}

/// A list written as frames of one kind. Each says how many whole items it holds.
#[derive(Default)]
pub struct ListFrames {
    items: u32,
    buf: Vec<u8>,
}

impl ListFrames {
    /// Adds `item`; the frame to write now, if that filled one.
    pub fn push(&mut self, item: &[u8]) -> eyre::Result<Option<Vec<u8>>> {
        (self.buf).extend_from_slice(&u32::try_from(item.len())?.to_be_bytes());
        self.buf.extend_from_slice(item);
        self.items += 1;
        Ok((self.buf.len() >= LIST_FRAME_BYTES)
            .then(|| self.end())
            .flatten())
    }

    /// The frame of the items not written yet.
    pub fn end(&mut self) -> Option<Vec<u8>> {
        let items = std::mem::take(&mut self.items);
        let mut frame = items.to_be_bytes().to_vec();
        frame.append(&mut self.buf);
        (items > 0).then_some(frame)
    }
}

/// The items of one frame [`ListFrames`] made.
pub fn list_items(frame: &[u8]) -> eyre::Result<Vec<&[u8]>> {
    let bad = || damaged("a list in a backup file is not one");
    let (items, mut rest) = frame.split_first_chunk::<4>().ok_or_else(bad)?;
    let items = u32::from_be_bytes(*items) as usize;
    // Each takes 4 bytes at least, whatever the frame says.
    eyre::ensure!(items <= rest.len() / 4, bad());
    let mut out = Vec::with_capacity(items);
    for _ in 0..items {
        let (len, after) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
        let len = u32::from_be_bytes(*len) as usize;
        let (item, after) = after.split_at_checked(len).ok_or_else(bad)?;
        out.push(item);
        rest = after;
    }
    eyre::ensure!(rest.is_empty(), bad());
    Ok(out)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const KEY: [u8; 32] = [4; 32];
    const CAP: u32 = 4 << 20;

    /// Three frames and, at the third, what a table would be.
    fn file(table: bool) -> Vec<u8> {
        let mut w = FrameSink::new(Vec::new(), &KEY, (1, 2), CAP).unwrap();
        w.frame(1, b"a", b"one").unwrap();
        w.frame(200, b"a", b"of a later release").unwrap();
        let at = w.at();
        w.frame(6, b"t", b"table").unwrap();
        w.finish(b"t", table.then_some(at)).unwrap()
    }

    fn source(bytes: &[u8]) -> eyre::Result<FrameSource<Cursor<&[u8]>>> {
        FrameSource::open(Cursor::new(bytes), &KEY, 1, CAP)
    }

    fn all(bytes: &[u8]) -> eyre::Result<Vec<(u8, Vec<u8>)>> {
        let mut r = source(bytes)?;
        let mut out = Vec::new();
        loop {
            let context: &[u8] = if out.len() < 2 { b"a" } else { b"t" };
            match r.next(context)? {
                Frame::Of(kind, plain) => out.push((kind, plain)),
                Frame::Last => return Ok(out),
            }
        }
    }

    fn table(bytes: &[u8]) -> eyre::Result<Vec<u8>> {
        let mut r = source(bytes)?;
        r.go_to_table()?;
        let Frame::Of(6, plain) = r.next(b"t")? else {
            eyre::bail!("no table")
        };
        eyre::ensure!(r.next(b"t")? == Frame::Last, "more than one");
        Ok(plain)
    }

    /// The start of each frame, then the end of the last one.
    fn frames(bytes: &[u8]) -> Vec<usize> {
        let mut at = vec![HEADER_BYTES];
        for _ in 0..4 {
            let from = at[at.len() - 1];
            let len = u32::from_be_bytes(bytes[from + 1..from + 5].try_into().unwrap());
            at.push(from + 5 + len as usize);
        }
        at
    }

    #[test]
    fn what_is_written_is_read_in_order_and_from_the_table() {
        let written = vec![
            (1, b"one".to_vec()),
            (200, b"of a later release".to_vec()),
            (6, b"table".to_vec()),
        ];
        assert_eq!(all(&file(false)).unwrap(), written);
        let with_table = file(true);
        assert_eq!(all(&with_table).unwrap(), written);
        assert_eq!(table(&with_table).unwrap(), b"table");
        let header = source(&with_table).unwrap().header();
        assert_eq!((header.format, header.kind), (1, 2));
        assert_ne!(file(true), with_table, "a salt and nonces of its own");
    }

    /// The layout: a change to it needs a format number of its own, and a reader for this one.
    #[test]
    fn a_file_written_by_this_release_is_read_by_every_later_one() {
        let hex = include_str!("sealed_file/v2.hex");
        let kept = hex::decode(hex.trim()).unwrap();
        assert_eq!(all(&kept).unwrap(), all(&file(true)).unwrap());
        assert_eq!(table(&kept).unwrap(), b"table");
    }

    #[test]
    fn every_byte_counts_and_nothing_may_follow_or_be_missing() {
        for with_table in [false, true] {
            let whole = file(with_table);
            for at in 0..whole.len() {
                let mut changed = whole.clone();
                changed[at] ^= 1;
                // The header's own bytes are bound to every frame.
                assert!(all(&changed).is_err(), "byte {at}");
                assert!(all(&whole[..at]).is_err(), "cut at {at}");
            }
            let longer = [whole.as_slice(), &[0]].concat();
            let e = all(&longer).unwrap_err().to_string();
            assert!(e.contains("past its end"), "{e}");
        }
    }

    #[test]
    fn a_frame_left_out_doubled_moved_or_of_another_file_does_not_open() {
        let (one, other) = (file(false), file(false));
        let part = |of: &[u8], n: usize| {
            let at = frames(of);
            of[at[n]..at[n + 1]].to_vec()
        };
        let with = |parts: [&[u8]; 4]| [&one[..HEADER_BYTES], &parts.concat()].concat();
        let own = [0, 1, 2, 3].map(|n| part(&one, n));
        let [a, b, c, d] = own.each_ref().map(Vec::as_slice);
        assert_eq!(with([a, b, c, d]), one);
        assert!(
            all(&with([a, c, d, &[]])).is_err(),
            "a kind nobody knows left out"
        );
        assert!(all(&with([b, a, c, d])).is_err());
        assert!(all(&with([a, a, c, d])).is_err());
        assert!(all(&with([a, b, &part(&other, 2), d])).is_err());
        assert!(FrameSource::open(Cursor::new(&one), &[5; 32], 1, CAP)
            .unwrap()
            .next(b"a")
            .is_err());
        assert!(source(&one).unwrap().next(b"b").is_err(), "of another app");
    }

    /// Refused by its length alone, before the memory for it is taken.
    #[test]
    fn a_length_past_the_cap_or_the_file_is_refused_before_it_is_read() {
        let whole = file(false);
        let with_len = |len: u32| {
            let mut b = whole.clone();
            b[HEADER_BYTES + 1..HEADER_BYTES + 5].copy_from_slice(&len.to_be_bytes());
            all(&b).unwrap_err().to_string()
        };
        assert!(with_len(u32::MAX).contains("too large"));
        assert!(with_len(CAP + 1).contains("too large"));
        assert!(with_len(CAP).contains("before its closing frame"));
        assert!(with_len(0).contains("does not open"));
    }

    #[test]
    fn a_footer_that_points_elsewhere_is_refused() {
        let whole = file(true);
        let at = frames(&whole);
        let footer = whole.len() - FOOTER_BYTES as usize;
        let to = |offset: usize, position: u64| {
            let mut b = whole.clone();
            let offset = offset as u64;
            b[footer..].copy_from_slice(&FrameAt { offset, position }.to_bytes());
            table(&b)
        };
        assert_eq!(to(at[2], 2).unwrap(), b"table");
        for offset in [0, HEADER_BYTES - 1, whole.len(), usize::MAX] {
            let e = to(offset, 2).unwrap_err().to_string();
            assert!(e.contains("outside it"), "{offset}: {e}");
        }
        for (offset, position) in [
            (at[0], 0),
            (at[1], 1),
            (at[2], 1),
            (at[2] + 1, 2),
            (footer, 4),
        ] {
            assert!(to(offset, position).is_err(), "{offset} {position}");
        }
        assert!(table(&file(false)).is_err(), "it has none");

        // A second table, sealed by who holds the key: the closing frame names the first.
        let mut w = FrameSink::new(Vec::new(), &KEY, (1, 2), CAP).unwrap();
        let first = w.at();
        w.frame(6, b"t", b"first").unwrap();
        let second = w.at();
        w.frame(6, b"t", b"second").unwrap();
        let mut b = w.finish(b"t", Some(first)).unwrap();
        let footer = b.len() - FOOTER_BYTES as usize;
        b[footer..].copy_from_slice(&second.to_bytes());
        let e = table(&b).unwrap_err().to_string();
        assert!(e.contains("footer"), "{e}");
    }

    #[test]
    fn a_format_is_named_whatever_a_later_release_makes_of_the_rest() {
        let start = [&MAGIC[..], &7_u32.to_be_bytes()].concat();
        for rest in [&[][..], &[9; 3], &[9; 500]] {
            let bytes = [start.as_slice(), rest].concat();
            let e = source(&bytes).err().unwrap();
            let format = e.downcast_ref::<FileError>().unwrap();
            assert!(
                matches!(format, FileError::Format { found: 7, reads: 1 }),
                "{e}"
            );
        }
    }

    /// A caller tells a file it cannot use from a disk that does not answer.
    #[test]
    fn damage_is_told_from_an_error_of_the_disk() {
        struct Broken;
        impl Read for Broken {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("the disk"))
            }
        }
        impl Seek for Broken {
            fn seek(&mut self, _: SeekFrom) -> std::io::Result<u64> {
                Ok(1_000)
            }
        }
        let e = FrameSource::open(Broken, &KEY, 1, CAP).err().unwrap();
        assert!(e.downcast_ref::<std::io::Error>().is_some(), "{e}");
        let whole = file(true);
        for at in 0..whole.len() {
            let mut changed = whole.clone();
            changed[at] ^= 1;
            for e in [all(&changed), all(&whole[..at])] {
                let e = e.unwrap_err();
                assert!(e.downcast_ref::<FileError>().is_some(), "byte {at}: {e}");
            }
        }
    }

    #[test]
    fn a_frame_no_reader_takes_is_not_written() {
        // Four steps and the sealing, less two for the padding and the two lengths.
        let cap = u32::try_from(4 * 1_024 + SEALING_BYTES).unwrap();
        let mut most = [0; 2_040];
        SystemRandom::new().fill(&mut most).unwrap();
        let mut w = FrameSink::new(Vec::new(), &KEY, (1, 2), cap).unwrap();
        for _ in 0..100 {
            w.frame(1, b"a", &most).unwrap();
        }
        // As little fits where it would compress.
        let e = w.frame(1, b"a", &[0; 2_041]).unwrap_err().to_string();
        assert!(e.contains("2041 bytes is too large"), "{e}");
        let file = w.finish(b"a", None).unwrap();
        let mut r = FrameSource::open(Cursor::new(&file), &KEY, 1, cap).unwrap();
        for _ in 0..100 {
            assert_eq!(r.next(b"a").unwrap(), Frame::Of(1, most.to_vec()));
        }
    }

    /// Sealed by who holds the key, and larger once decompressed than its reader takes.
    #[test]
    fn a_frame_that_gets_too_large_once_decompressed_is_refused() {
        let frame = |bytes: usize| {
            let mut w = FrameSink::new(Vec::new(), &KEY, (1, 2), 2 * CAP).unwrap();
            w.frame(1, b"a", &vec![0; bytes]).unwrap();
            let file = w.finish(b"a", None).unwrap();
            assert!(file.len() < 7_000, "{}", file.len());
            source(&file).unwrap().next(b"a")
        };
        let most = most_in(CAP);
        assert_eq!(frame(most).unwrap(), Frame::Of(1, vec![0; most]));
        let e = frame(most + 1).unwrap_err();
        assert!(e.downcast_ref::<FileError>().is_some());
        assert!(e.to_string().contains("too large once decompressed"), "{e}");
    }

    /// The length does not hide whether a frame was compressed: a short one that is not the last of
    /// its list was.
    #[test]
    fn a_frame_with_a_secret_is_not_compressed_and_reads_as_any_other() {
        let text = b"a line of text ".repeat(1_000);
        let steps = |secret| {
            let mut w = FrameSink::new(Vec::new(), &KEY, (1, 2), CAP).unwrap();
            let from = w.at().offset;
            w.frame_with(1, b"a", &text, secret).unwrap();
            let steps = (w.at().offset - from) / 1_024;
            let file = w.finish(b"a", None).unwrap();
            let read = source(&file).unwrap().next(b"a").unwrap();
            assert_eq!(read, Frame::Of(1, text.clone()));
            steps
        };
        assert!((1..=3).contains(&steps(false)));
        assert!((15..=17).contains(&steps(true)));
    }

    #[test]
    fn what_is_no_backup_file_is_named_so() {
        for bytes in [&b""[..], b"CALIBKUP", &[0; 100]] {
            let e = source(bytes).err().unwrap().to_string();
            assert!(e.contains("not a backup file"), "{e}");
        }
    }

    #[test]
    fn a_list_spans_frames_and_an_item_never_does() {
        let items: Vec<Vec<u8>> = [0, 1, 400_000, 700_000, 5, LIST_FRAME_BYTES + 9, 3]
            .iter()
            .map(|n| vec![7; *n])
            .collect();
        let mut list = ListFrames::default();
        let mut frames = Vec::new();
        for item in &items {
            frames.extend(list.push(item).unwrap());
        }
        frames.extend(list.end());
        assert_eq!(list.end(), None);
        assert_eq!(frames.len(), 3);
        let read: Vec<_> = frames.iter().flat_map(|f| list_items(f).unwrap()).collect();
        assert_eq!(read, items);
    }

    #[test]
    fn a_list_that_lies_about_its_items_is_refused() {
        let good = [&2_u32.to_be_bytes()[..], &[0, 0, 0, 1, 9, 0, 0, 0, 0]].concat();
        assert_eq!(list_items(&good).unwrap(), [&[9][..], &[]]);
        for items in [0_u32, 1, 3, u32::MAX] {
            let mut b = good.clone();
            b[..4].copy_from_slice(&items.to_be_bytes());
            assert!(list_items(&b).is_err(), "{items}");
        }
        for cut in 0..good.len() {
            assert!(list_items(&good[..cut]).is_err(), "cut at {cut}");
        }
    }
}
