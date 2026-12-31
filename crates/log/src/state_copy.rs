//! A full copy of a group's state as a backup keeps it: its rows, in a [`crate::sealed_file`].
//!
//! The file says nothing of whose state it is: `context` does, which the caller binds to every
//! frame, and which it keeps with the file's name in the backup's manifest.
//!
//! Spec: [Pieces](https://calimero-network.github.io/core/protocol/operator/#pieces)

use std::io::{Read, Seek, Write};

use crate::digest::StateDigest;
use crate::sealed_file::{damaged, list_items, Frame, FrameSink, FrameSource, ListFrames};

/// The backup format of such a file: 0 and 1 are snapshot files.
pub const COPY_FORMAT: u32 = 2;
const COPY: u8 = 1; // the kind of file
const ROWS: u8 = 1; // the kind of frame
/// A row's value longer than this is written in pieces, so a frame stays small.
const PIECE_BYTES: usize = 1024 * 1024;
const MAX_FRAME_BYTES: u32 = 4 << 20;

/// What was written, or read: the digest and the count of the rows, and their bytes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub digest: StateDigest,
    pub count: u64,
    pub bytes: u64,
}

impl Rows {
    fn add(&mut self, key: &[u8], value: &[u8]) {
        self.digest = self.digest.plus(StateDigest::of_row(key, value));
        self.count += 1;
        self.bytes += (key.len() + value.len()) as u64;
    }
}

/// A full copy being written, a row at a time.
pub struct CopyWriter<W> {
    out: FrameSink<W>,
    context: Vec<u8>,
    list: ListFrames,
    rows: Rows,
    secret: fn(&[u8]) -> bool,
    uncompressed: bool,
}

impl<W: Write> CopyWriter<W> {
    /// `secret` tells by a row's key whether it holds a secret value, which gets a frame of its own.
    pub fn new(
        out: W,
        storage_key: &[u8; 32],
        context: &[u8],
        secret: fn(&[u8]) -> bool,
    ) -> eyre::Result<Self> {
        Ok(Self {
            out: FrameSink::new(out, storage_key, (COPY_FORMAT, COPY), MAX_FRAME_BYTES)?,
            context: context.to_vec(),
            list: ListFrames::default(),
            rows: Rows::default(),
            secret,
            uncompressed: false,
        })
    }

    /// Compresses none of the rows that come.
    pub const fn uncompressed(&mut self) {
        self.uncompressed = true;
    }

    pub fn row(&mut self, key: &[u8], value: &[u8]) -> eyre::Result<()> {
        self.rows.add(key, value);
        let secret = (self.secret)(key);
        if secret {
            self.write(false)?;
        }
        // At least one piece, for an empty value too.
        let last = value.len().div_ceil(PIECE_BYTES).saturating_sub(1);
        for n in 0..=last {
            let piece = &value[n * PIECE_BYTES..value.len().min((n + 1) * PIECE_BYTES)];
            let mut item = vec![u8::from(n < last)];
            item.extend_from_slice(&u32::try_from(key.len())?.to_be_bytes());
            item.extend_from_slice(key);
            item.extend_from_slice(piece);
            if let Some(frame) = self.list.push(&item)? {
                self.frame(&frame, secret)?;
            }
        }
        if secret {
            self.write(true)?;
        }
        Ok(())
    }

    /// Writes the rows that are in no frame yet.
    fn write(&mut self, secret: bool) -> eyre::Result<()> {
        let frame = self.list.end();
        frame.map_or(Ok(()), |f| self.frame(&f, secret))
    }

    fn frame(&mut self, plain: &[u8], secret: bool) -> eyre::Result<()> {
        let whole = secret || self.uncompressed;
        (self.out).frame_with(ROWS, &self.context, plain, whole)
    }

    pub fn finish(mut self) -> eyre::Result<(W, Rows)> {
        self.write(false)?;
        Ok((self.out.finish(&self.context, None)?, self.rows))
    }
}

/// Reads a full copy to its end: `each` row, which is proven whole only once this answers. Rows of
/// more than `most` bytes are refused before memory is taken for them.
pub fn read_copy(
    from: impl Read + Seek,
    storage_key: &[u8; 32],
    context: &[u8],
    most: u64,
    mut each: impl FnMut(&[u8], Vec<u8>) -> eyre::Result<()>,
) -> eyre::Result<Rows> {
    let mut from = FrameSource::open(from, storage_key, COPY_FORMAT, MAX_FRAME_BYTES)?;
    eyre::ensure!(
        from.header().kind == COPY,
        damaged("a backup file, but not a full copy")
    );
    let mut rows = Rows::default();
    // The row whose pieces are being read.
    let mut begun: Option<(Vec<u8>, Vec<u8>)> = None;
    while let Frame::Of(kind, plain) = from.next(context)? {
        // Of a later release, whose manifest would have named it if it mattered.
        if kind != ROWS {
            continue;
        }
        for item in list_items(&plain)? {
            let (more, key, piece) = parts(item)?;
            let before = begun.as_ref().map_or(0, |(_, value)| value.len());
            let row = (key.len() + before + piece.len()) as u64;
            eyre::ensure!(
                rows.bytes + row <= most,
                damaged("a full copy holds more than it is said to")
            );
            let value = match begun.take() {
                None => piece.to_vec(),
                Some((of, mut value)) => {
                    eyre::ensure!(
                        of == key,
                        damaged("a row's pieces in a full copy name different keys")
                    );
                    value.extend_from_slice(piece);
                    value
                }
            };
            if more {
                begun = Some((key.to_vec(), value));
            } else {
                rows.add(key, &value);
                each(key, value)?;
            }
        }
    }
    eyre::ensure!(begun.is_none(), damaged("a full copy ends inside a row"));
    Ok(rows)
}

/// An item: whether the next one goes on with the row, its key, and a piece of its value.
fn parts(item: &[u8]) -> eyre::Result<(bool, &[u8], &[u8])> {
    let bad = || damaged("a row in a full copy is not one");
    let (more, rest) = item.split_first().ok_or_else(bad)?;
    let (len, rest) = rest.split_first_chunk::<4>().ok_or_else(bad)?;
    let len = u32::from_be_bytes(*len) as usize;
    let (key, piece) = rest.split_at_checked(len).ok_or_else(bad)?;
    eyre::ensure!(*more <= 1, bad());
    Ok((*more == 1, key, piece))
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    const KEY: [u8; 32] = [5; 32];

    type Row = (Vec<u8>, Vec<u8>);

    fn written(rows: &[Row]) -> (Vec<u8>, Rows) {
        let mut w = CopyWriter::new(Vec::new(), &KEY, b"app", |k| k == b"secret").unwrap();
        for (k, v) in rows {
            w.row(k, v).unwrap();
        }
        w.finish().unwrap()
    }

    fn read(bytes: &[u8]) -> eyre::Result<(Vec<Row>, Rows)> {
        let mut out = Vec::new();
        let rows = read_copy(Cursor::new(bytes), &KEY, b"app", u64::MAX, |k, v| {
            out.push((k.to_vec(), v));
            Ok(())
        })?;
        Ok((out, rows))
    }

    fn row(key: &[u8], bytes: usize) -> Row {
        let value = (0..bytes).map(|i| u8::try_from(i % 251).unwrap()).collect();
        (key.to_vec(), value)
    }

    #[test]
    fn a_copy_gives_back_every_row_whatever_its_size() {
        let sizes = [
            0,
            1,
            700_000,
            PIECE_BYTES,
            PIECE_BYTES + 1,
            9 * PIECE_BYTES + 3,
            5,
        ];
        let mut rows: Vec<Row> = sizes.iter().map(|n| row(&n.to_be_bytes(), *n)).collect();
        rows.push(row(b"", 3));
        let (bytes, wrote) = written(&rows);
        assert_eq!(read(&bytes).unwrap(), (rows.clone(), wrote));
        assert_eq!(wrote.count, rows.len() as u64);
        let each = |d: StateDigest, (k, v): &Row| d.plus(StateDigest::of_row(k, v));
        assert_eq!(wrote.digest, rows.iter().fold(StateDigest::default(), each));

        let (empty, none) = written(&[]);
        assert_eq!(read(&empty).unwrap(), (vec![], none));
    }

    #[test]
    fn an_uncompressed_copy_is_no_smaller_than_its_rows_and_reads_the_same() {
        let rows: Vec<Row> = (0..200_u8).map(|n| (vec![n], vec![7; 1_000])).collect();
        let (small, wrote) = written(&rows);
        let mut w = CopyWriter::new(Vec::new(), &KEY, b"app", |_| false).unwrap();
        w.uncompressed();
        for (k, v) in &rows {
            w.row(k, v).unwrap();
        }
        let (large, same) = w.finish().unwrap();
        assert_eq!(same, wrote);
        assert!(small.len() < 20_000, "{}", small.len());
        // Its rows share frames: one each would take 400 KiB with the padding.
        let sizes = 200_000..250_000;
        assert!(sizes.contains(&large.len()), "{}", large.len());
        assert_eq!(read(&large).unwrap(), (rows, wrote));
    }

    #[test]
    fn a_secret_row_is_alone_in_a_frame_that_is_not_compressed() {
        let rows = [
            row(b"a", 40),
            (b"secret".to_vec(), vec![7; 40_000]),
            row(b"b", 40),
        ];
        let (bytes, wrote) = written(&rows);
        assert_eq!(read(&bytes).unwrap(), (rows.to_vec(), wrote));
        let mut from =
            FrameSource::open(Cursor::new(&bytes), &KEY, COPY_FORMAT, MAX_FRAME_BYTES).unwrap();
        let (mut keys, mut sizes) = (Vec::new(), Vec::new());
        let mut at = from.at().offset;
        while let Frame::Of(_, plain) = from.next(b"app").unwrap() {
            let items = list_items(&plain).unwrap();
            keys.push(Vec::from_iter(
                items.iter().map(|i| parts(i).unwrap().1.to_vec()),
            ));
            sizes.push((from.at().offset - at) / 1_024);
            at = from.at().offset;
        }
        assert_eq!(
            keys,
            [[b"a".to_vec()], [b"secret".to_vec()], [b"b".to_vec()]]
        );
        // It would take three steps at most if it were.
        assert!(
            sizes[0] <= 3 && sizes[1] >= 39 && sizes[2] <= 3,
            "{sizes:?}"
        );
    }

    #[test]
    fn a_copy_of_more_than_it_is_said_to_hold_is_refused_as_soon_as_it_is() {
        let (bytes, wrote) = written(&[row(b"a", 9), row(b"b", 3 * PIECE_BYTES)]);
        let read = |most| {
            let mut given = 0;
            let from = Cursor::new(&bytes);
            let read = read_copy(from, &KEY, b"app", most, |_, _| {
                given += 1;
                Ok(())
            });
            (read.map_err(|e| e.to_string()), given)
        };
        assert_eq!(read(wrote.bytes), (Ok(wrote), 2));
        let more = "a full copy holds more than it is said to".to_owned();
        assert_eq!(read(wrote.bytes - 1), (Err(more.clone()), 1));
        assert_eq!(read(9), (Err(more), 0));
        // A row that never ends is refused while its pieces are read.
        let mut begun = vec![1, 0, 0, 0, 1, b'a'];
        begun.resize(PIECE_BYTES, 7);
        let mut out =
            FrameSink::new(Vec::new(), &KEY, (COPY_FORMAT, COPY), MAX_FRAME_BYTES).unwrap();
        let mut list = ListFrames::default();
        for _ in 0..5 {
            if let Some(frame) = list.push(&begun).unwrap() {
                out.frame(ROWS, b"app", &frame).unwrap();
            }
        }
        if let Some(frame) = list.end() {
            out.frame(ROWS, b"app", &frame).unwrap();
        }
        let endless = out.finish(b"app", None).unwrap();
        let most = 2 * PIECE_BYTES as u64;
        let e = read_copy(Cursor::new(&endless), &KEY, b"app", most, |_, _| Ok(()));
        assert!(e
            .unwrap_err()
            .to_string()
            .contains("more than it is said to"));
    }

    /// The layout: a change to it raises [`COPY_FORMAT`], and keeps a reader for this one.
    #[test]
    fn a_copy_written_by_this_release_is_read_by_every_later_one() {
        let kept = hex::decode(include_str!("state_copy/v2.hex").trim()).unwrap();
        let rows = [row(b"a", 0), row(b"b", 40)];
        assert_eq!(read(&kept).unwrap(), (rows.to_vec(), written(&rows).1));
    }

    #[test]
    fn a_changed_cut_or_foreign_copy_is_refused() {
        let (whole, _) = written(&[row(b"a", 0), row(b"b", 40)]);
        for at in 0..whole.len() {
            let mut changed = whole.clone();
            changed[at] ^= 1;
            assert!(read(&changed).is_err(), "byte {at}");
            assert!(read(&whole[..at]).is_err(), "cut at {at}");
        }
        let open = |key: &[u8; 32], context: &[u8]| {
            read_copy(Cursor::new(&whole), key, context, u64::MAX, |_, _| Ok(()))
        };
        assert!(open(&[6; 32], b"app").is_err());
        assert!(open(&KEY, b"another app").is_err());
    }

    #[test]
    fn items_that_are_no_rows_are_refused() {
        let file = |format, kind, items: &[&[u8]]| {
            let mut out =
                FrameSink::new(Vec::new(), &KEY, (format, kind), MAX_FRAME_BYTES).unwrap();
            let mut list = ListFrames::default();
            for item in items {
                assert!(list.push(item).unwrap().is_none());
            }
            out.frame(99, b"app", b"of a later release").unwrap();
            if let Some(frame) = list.end() {
                out.frame(ROWS, b"app", &frame).unwrap();
            }
            out.finish(b"app", None).unwrap()
        };
        let refused = |bytes: &[u8], why: &str| {
            let e = read(bytes).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
        };
        let rows = |items: &[&[u8]]| file(COPY_FORMAT, COPY, items);
        let one = [0, 0, 0, 0, 1, b'a', 7];
        assert_eq!(read(&rows(&[&one])).unwrap().0, [(vec![b'a'], vec![7])]);
        for bad in [
            &[][..],
            &[0],
            &[0, 0, 0, 0],
            &[0, 0, 0, 0, 2, 1],
            &[2, 0, 0, 0, 0],
        ] {
            refused(&rows(&[bad]), "is not one");
        }
        let begun = [1, 0, 0, 0, 1, b'a', 7];
        refused(&rows(&[&begun]), "ends inside a row");
        refused(
            &rows(&[&begun, &[0, 0, 0, 0, 1, b'b', 7]]),
            "different keys",
        );
        refused(&file(COPY_FORMAT, 2, &[]), "not a full copy");
        refused(
            &file(COPY_FORMAT + 1, COPY, &[]),
            "of format 3; this release reads format 2",
        );
    }
}
