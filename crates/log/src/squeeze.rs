//! What a backup file's frame seals: its bytes, compressed where that is smaller, and padded, so
//! that its length says little of them.
//!
//! First come the length of the bytes and the length they are kept in (4 bytes each, big-endian),
//! then the bytes, as they are where the two are equal and as a zstd frame where the second is
//! smaller, then zeros up to a multiple of [`STEP`].

use crate::sealed_file::damaged;

/// Part of the format: a file written with another step does not read.
const STEP: usize = 1024;
const HEAD: usize = 8; // the two lengths
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const LEVEL: i32 = 3; // zstd's own default

/// The most bytes a frame may hold for what it seals to take no more than `room`, compressed or not.
pub const fn most(room: usize) -> usize {
    (room / STEP * STEP).saturating_sub(HEAD)
}

/// `plain` as a frame seals it.
pub fn squeeze(plain: &[u8]) -> eyre::Result<Vec<u8>> {
    let len = u32::try_from(plain.len())?;
    let mut out = vec![0; HEAD + plain.len()];
    // zstd fails where it needs more room than the bytes themselves.
    let to = &mut out[HEAD..];
    // SAFETY: each pointer goes with the length of its own live slice, and zstd keeps neither.
    let done = unsafe {
        zstd_sys::ZSTD_compress(
            to.as_mut_ptr().cast(),
            to.len(),
            plain.as_ptr().cast(),
            plain.len(),
            LEVEL,
        )
    };
    let kept = size(done).unwrap_or(plain.len());
    if kept == plain.len() {
        out[HEAD..].copy_from_slice(plain);
    }
    out[..4].copy_from_slice(&len.to_be_bytes());
    out[4..HEAD].copy_from_slice(&u32::try_from(kept)?.to_be_bytes());
    out.truncate(HEAD + kept);
    out.resize(padded(kept), 0);
    Ok(out)
}

/// What [`squeeze`] was given. More than `max` bytes is refused before memory is taken for them.
pub fn unsqueeze(sealed: &[u8], max: usize) -> eyre::Result<Vec<u8>> {
    let ([a, b, c, d, e, f, g, h], rest) = (sealed.split_first_chunk::<HEAD>())
        .ok_or_else(|| damaged("a backup file's frame does not say its length"))?;
    let len = u32::from_be_bytes([*a, *b, *c, *d]) as usize;
    let kept = u32::from_be_bytes([*e, *f, *g, *h]) as usize;
    eyre::ensure!(
        len <= max,
        damaged("a backup file's frame is too large once decompressed")
    );
    eyre::ensure!(
        kept <= len && sealed.len() == padded(kept),
        damaged("a backup file's frame is not as long as it says")
    );
    let (from, padding) = rest.split_at(kept);
    eyre::ensure!(
        padding.iter().all(|b| *b == 0),
        damaged("a backup file's frame is not padded with zeros")
    );
    if kept == len {
        return Ok(from.to_vec());
    }
    // RocksDB builds zstd with the decoders of its old formats, which nothing here wrote.
    eyre::ensure!(
        from.starts_with(&ZSTD_MAGIC),
        damaged("a backup file's compressed frame is not zstd's")
    );
    let mut out = vec![0; len];
    // SAFETY: as in `squeeze`; zstd writes no more than `out` holds, whatever `from` says.
    let done = unsafe {
        zstd_sys::ZSTD_decompress(
            out.as_mut_ptr().cast(),
            out.len(),
            from.as_ptr().cast(),
            from.len(),
        )
    };
    eyre::ensure!(
        size(done) == Some(len),
        damaged("a backup file's frame does not decompress to the length it names")
    );
    Ok(out)
}

/// What a frame that keeps its bytes in `kept` seals.
const fn padded(kept: usize) -> usize {
    (HEAD + kept).next_multiple_of(STEP)
}

/// The bytes zstd says it wrote, `None` where it failed.
fn size(done: usize) -> Option<usize> {
    // SAFETY: it only looks at the number.
    (unsafe { zstd_sys::ZSTD_isError(done) } == 0).then_some(done)
}

#[cfg(test)]
mod tests {
    use super::*;

    const MAX: usize = 4 << 20;

    /// Bytes nothing compresses.
    fn noise(len: usize) -> Vec<u8> {
        use ring::rand::SecureRandom as _;
        let mut out = vec![0; len];
        ring::rand::SystemRandom::new().fill(&mut out).unwrap();
        out
    }

    fn lengths(sealed: &[u8]) -> (usize, usize) {
        let at = |n: usize| u32::from_be_bytes(sealed[n..n + 4].try_into().unwrap()) as usize;
        (at(0), at(4))
    }

    /// `sealed` with its two lengths changed.
    fn says(sealed: &[u8], len: usize, kept: usize) -> Vec<u8> {
        let n = |n: usize| u32::try_from(n).unwrap().to_be_bytes();
        [&n(len)[..], &n(kept), &sealed[HEAD..]].concat()
    }

    fn refused(sealed: &[u8], max: usize) -> String {
        let e = unsqueeze(sealed, max).unwrap_err();
        assert!(e.downcast_ref::<crate::sealed_file::FileError>().is_some());
        e.to_string()
    }

    #[test]
    fn what_shrinks_is_compressed_and_the_rest_kept_as_it_is() {
        for len in [40, 5_000, MAX] {
            let plain = vec![7; len];
            let sealed = squeeze(&plain).unwrap();
            assert!(lengths(&sealed).1 < len, "{len}");
            assert!(sealed.len() <= STEP, "{len}");
            assert_eq!(unsqueeze(&sealed, MAX).unwrap(), plain);
        }
        for len in [0, 1, 4, 5, 6, 40, 5_000, MAX] {
            let plain = noise(len);
            let sealed = squeeze(&plain).unwrap();
            assert_eq!(lengths(&sealed), (len, len));
            assert_eq!(&sealed[HEAD..HEAD + len], plain);
            assert_eq!(unsqueeze(&sealed, MAX).unwrap(), plain);
        }
    }

    /// Of one length: whatever fits a step, compressed or not.
    #[test]
    fn a_frame_seals_whole_steps_and_no_more_than_it_needs() {
        let sealed = |plain: &[u8]| squeeze(plain).unwrap().len();
        for plain in [
            vec![],
            noise(1),
            vec![7; 9_000],
            noise(500),
            noise(STEP - HEAD),
        ] {
            assert_eq!(sealed(&plain), STEP, "{}", plain.len());
        }
        assert_eq!(sealed(&noise(STEP - HEAD + 1)), 2 * STEP);
        assert_eq!(sealed(&noise(5 * STEP - HEAD)), 5 * STEP);
        for room in [STEP, 2 * STEP + 1, 3 * STEP - 1, MAX - 28] {
            assert!(sealed(&noise(most(room))) <= room, "{room}");
            assert!(sealed(&noise(most(room) + 1)) > room, "{room}");
        }
        assert_eq!(most(STEP - 1), 0);
    }

    #[test]
    fn padding_other_than_the_writers_is_refused() {
        for plain in [vec![7; 1_000], noise(1_000), vec![]] {
            let sealed = squeeze(&plain).unwrap();
            let (_, kept) = lengths(&sealed);
            for at in [HEAD + kept, sealed.len() - 1] {
                let mut marked = sealed.clone();
                marked[at] = 1;
                assert!(refused(&marked, MAX).contains("padded with zeros"), "{at}");
            }
            for len in [sealed.len() - 1, sealed.len() + 1, sealed.len() + STEP] {
                let mut other = sealed.clone();
                other.resize(len, 0);
                assert!(refused(&other, MAX).contains("as long as it says"), "{len}");
            }
        }
        assert!(refused(&[0; HEAD - 1], MAX).contains("does not say its length"));
    }

    #[test]
    fn a_frame_that_gets_too_large_is_refused_by_the_length_it_names() {
        for plain in [vec![7; 1_001], noise(1_001)] {
            let sealed = squeeze(&plain).unwrap();
            assert_eq!(unsqueeze(&sealed, 1_001).unwrap(), plain);
            assert!(refused(&sealed, 1_000).contains("too large"));
        }
        // It is the length that refuses it: nothing after it is looked at.
        let named = says(&[0; HEAD], u32::MAX as usize, 0);
        assert!(refused(&named, MAX).contains("too large"));
    }

    #[test]
    fn a_length_the_bytes_do_not_have_is_refused() {
        let sealed = squeeze(&[7; 1_000]).unwrap();
        let (_, kept) = lengths(&sealed);
        for len in [kept + 1, 999, 1_001, 4_096] {
            let e = refused(&says(&sealed, len, kept), MAX);
            assert!(e.contains("the length it names"), "{len}: {e}");
        }
        // Kept in more than it has.
        let e = refused(&says(&sealed, kept - 1, kept), MAX);
        assert!(e.contains("as long as it says"), "{e}");
        let e = refused(&says(&sealed, 1_000, kept - 1), MAX);
        assert!(e.contains("padded with zeros") || e.contains("the length it names"));
        let e = refused(&says(&sealed, 1_000, kept + 1), MAX);
        assert!(e.contains("the length it names"), "{e}");
        let mut old = sealed;
        old[HEAD] = 0x27; // zstd 0.7's
        assert!(refused(&old, MAX).contains("not zstd's"));
    }
}
