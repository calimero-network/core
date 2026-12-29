//! What a backup file's frame seals: its bytes, compressed where that is smaller and they hold no
//! secret, and padded by a random length.
//!
//! First come the length of the bytes and the length they are kept in (4 bytes each, big-endian),
//! then the bytes, as they are where the two are equal and as a zstd frame where the second is
//! smaller, then zeros up to a multiple of [`STEP`]: the next one, or up to [`SPARE`] further.
//!
//! Spec: [The state of a minute](https://calimero-network.github.io/core/protocol/operator/#the-state-of-a-minute)

use std::io::{Error, ErrorKind};

use ring::rand::{SecureRandom, SystemRandom};

use crate::sealed_file::damaged;

/// Part of the format: a file written with another step does not read.
const STEP: usize = 1024;
const SPARE: usize = 2; // steps the random length may add
const HEAD: usize = 8; // the two lengths
const ZSTD_MAGIC: [u8; 4] = [0x28, 0xb5, 0x2f, 0xfd];
const LEVEL: i32 = 3; // zstd's own default

/// The most bytes a frame may hold for what it seals to take no more than `room`, compressed or not.
pub const fn most(room: usize) -> usize {
    ((room / STEP).saturating_sub(SPARE) * STEP).saturating_sub(HEAD)
}

/// `plain` as a frame seals it, its bytes as they are.
pub fn whole(plain: &[u8]) -> eyre::Result<Vec<u8>> {
    let mut out = vec![0; HEAD];
    out.extend_from_slice(plain);
    close(out, plain.len(), plain.len())
}

/// `plain` as a frame seals it, compressed where that is smaller.
pub fn squeeze(plain: &[u8]) -> eyre::Result<Vec<u8>> {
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
    match size(done).filter(|kept| *kept < plain.len()) {
        Some(kept) => close(out, plain.len(), kept),
        None => whole(plain),
    }
}

/// `out` with its two lengths and its padding: `len` bytes, kept in the `kept` after [`HEAD`].
fn close(mut out: Vec<u8>, len: usize, kept: usize) -> eyre::Result<Vec<u8>> {
    let len = u32::try_from(len)?;
    out[..4].copy_from_slice(&len.to_be_bytes());
    out[4..HEAD].copy_from_slice(&u32::try_from(kept)?.to_be_bytes());
    out.truncate(HEAD + kept);
    out.resize(padded(kept + random_length()?), 0);
    Ok(out)
}

/// The sum of two draws of less than a [`STEP`] each.
fn random_length() -> eyre::Result<usize> {
    let mut drawn = [0; 4];
    (SystemRandom::new().fill(&mut drawn)).map_err(|_| eyre::eyre!("no randomness"))?;
    let [a, b, c, d] = drawn;
    Ok([[a, b], [c, d]]
        .map(|two| usize::from(u16::from_be_bytes(two)) % STEP)
        .iter()
        .sum())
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
        kept <= len && (0..=SPARE).any(|n| sealed.len() == padded(kept) + n * STEP),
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
    // Zstd goes on with any frame after the first, one of an old format too.
    // SAFETY: it reads no further than `from`.
    let first = unsafe { zstd_sys::ZSTD_findFrameCompressedSize(from.as_ptr().cast(), from.len()) };
    eyre::ensure!(
        size(first) == Some(from.len()),
        damaged("a backup file's frame holds more or less than one zstd frame")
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
    whole_of(done, len)?;
    Ok(out)
}

/// Whether zstd, which answered `done`, wrote `len` bytes.
fn whole_of(done: usize, len: usize) -> eyre::Result<()> {
    // SAFETY: it only looks at the number.
    let code = unsafe { zstd_sys::ZSTD_getErrorCode(done) };
    // No fault of the file: another try may read it.
    if code == zstd_sys::ZSTD_ErrorCode::ZSTD_error_memory_allocation {
        let why = "no memory to decompress a backup file's frame";
        return Err(Error::new(ErrorKind::OutOfMemory, why).into());
    }
    eyre::ensure!(
        size(done) == Some(len),
        damaged("a backup file's frame does not decompress to the length it names")
    );
    Ok(())
}

/// The least that a frame which keeps its bytes in `kept` seals.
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
    use std::collections::BTreeSet;

    use super::*;

    const MAX: usize = 4 << 20;

    /// Bytes nothing compresses.
    fn noise(len: usize) -> Vec<u8> {
        let mut out = vec![0; len];
        SystemRandom::new().fill(&mut out).unwrap();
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
            assert!(sealed.len() <= (1 + SPARE) * STEP, "{len}");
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

    #[test]
    fn what_is_kept_whole_is_not_compressed_and_only_padded() {
        for plain in [vec![], vec![7; 5_000], noise(5_000), vec![7; MAX]] {
            let sealed = whole(&plain).unwrap();
            assert_eq!(lengths(&sealed), (plain.len(), plain.len()));
            assert_eq!(&sealed[HEAD..HEAD + plain.len()], plain);
            assert_eq!(unsqueeze(&sealed, MAX).unwrap(), plain);
        }
    }

    /// The steps some frames of the same content take.
    fn steps(seal: impl Fn() -> eyre::Result<Vec<u8>>) -> BTreeSet<usize> {
        let len = |_| seal().unwrap().len();
        let lens = Vec::from_iter((0..300).map(len));
        assert!(lens.iter().all(|len| len % STEP == 0));
        lens.iter().map(|len| len / STEP).collect()
    }

    #[test]
    fn frames_of_the_same_content_differ_in_length_by_up_to_two_steps() {
        let half = noise(STEP / 2 - HEAD);
        assert_eq!(steps(|| squeeze(&half)), [1, 2, 3].into());
        assert_eq!(steps(|| whole(&half)), [1, 2, 3].into());
        let more = vec![7; 3 * STEP + STEP / 2 - HEAD];
        let compressed = steps(|| squeeze(&more));
        assert!(compressed.len() > 1 && compressed.is_subset(&[1, 2, 3].into()));
        assert_eq!(steps(|| whole(&more)), [4, 5, 6].into());
    }

    /// One draw over the same range would give a short length eight times as often.
    #[test]
    fn a_random_length_is_the_sum_of_two_draws() {
        let short = (0..20_000).filter(|_| random_length().unwrap() < STEP / 8);
        let short = short.count();
        assert!((50..500).contains(&short), "{short}"); // 157 expected
    }

    #[test]
    fn the_most_a_frame_may_hold_fits_with_the_longest_padding() {
        for room in [3 * STEP, 4 * STEP + 1, 6 * STEP - 1] {
            let full = noise(most(room));
            let most = steps(|| squeeze(&full)).last().copied();
            assert_eq!(most, Some(room / STEP), "{room}");
        }
        assert_eq!([most(0), most(3 * STEP - 1)], [0, 0]);
    }

    #[test]
    fn padding_other_than_the_writers_is_refused() {
        // More than one step, so that one below still says its length.
        let compressed = [vec![7; 1_000], noise(2_000)].concat();
        for plain in [compressed, noise(2_000)] {
            let sealed = squeeze(&plain).unwrap();
            let (_, kept) = lengths(&sealed);
            for at in [HEAD + kept, sealed.len() - 1] {
                let mut marked = sealed.clone();
                marked[at] = 1;
                assert!(refused(&marked, MAX).contains("padded with zeros"), "{at}");
            }
            let of = |len| {
                let mut other = sealed.clone();
                other.resize(len, 0);
                other
            };
            let least = padded(kept);
            for len in [least, least + STEP, least + 2 * STEP] {
                assert_eq!(unsqueeze(&of(len), MAX).unwrap(), plain);
            }
            for len in [least - STEP, least - 1, least + 1, least + 3 * STEP] {
                assert!(
                    refused(&of(len), MAX).contains("as long as it says"),
                    "{len}"
                );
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

    /// `kept`, said to be what `len` bytes are kept in, as a writer pads it.
    fn sealed_as(len: usize, kept: &[u8]) -> Vec<u8> {
        let mut out = says(&[&[0; HEAD], kept].concat(), len, kept.len());
        out.resize(padded(kept.len()), 0);
        out
    }

    fn zstd_frame(plain: &[u8]) -> Vec<u8> {
        let sealed = squeeze(plain).unwrap();
        sealed[HEAD..HEAD + lengths(&sealed).1].to_vec()
    }

    #[test]
    fn a_frame_holds_one_zstd_frame_and_nothing_after_it() {
        let one = zstd_frame(&[7; 1_000]);
        assert_eq!(unsqueeze(&sealed_as(1_000, &one), MAX).unwrap(), [7; 1_000]);
        // They get to 1,000 bytes together.
        let (part, rest) = (zstd_frame(&[7; 400]), zstd_frame(&[7; 600]));
        let two = [part, rest].concat();
        // Four bytes that say its kind, none of content.
        let skipped = [&one[..], &[0x50, 0x2a, 0x4d, 0x18, 0, 0, 0, 0]].concat();
        // Of zstd 0.7: no more than its first bytes.
        let old = [&one[..], &[0x27, 0xb5, 0x2f, 0xfd]].concat();
        for kept in [&two, &skipped, &old, &one[..one.len() - 1].to_vec()] {
            let e = refused(&sealed_as(1_000, kept), MAX);
            assert!(e.contains("more or less than one"), "{e}");
        }
    }

    #[test]
    fn a_frame_that_wants_a_dictionary_is_refused() {
        // A frame of one segment: the magic, a byte that says what follows, and its size.
        let one = zstd_frame(&[7; 1_000]);
        assert_eq!(one[4] & 0b10_0011, 0b10_0000);
        let with = |id: u8| {
            let mut kept = one.clone();
            kept[4] |= 1;
            kept.insert(5, id);
            sealed_as(1_000, &kept)
        };
        assert_eq!(unsqueeze(&with(0), MAX).unwrap(), [7; 1_000]);
        assert!(refused(&with(9), MAX).contains("does not decompress"));
    }

    #[test]
    fn no_memory_is_not_a_damaged_file() {
        let answer = |code: usize| whole_of(0_usize.wrapping_sub(code), 5).unwrap_err();
        let short = answer(zstd_sys::ZSTD_ErrorCode::ZSTD_error_memory_allocation as usize);
        assert!(short
            .downcast_ref::<crate::sealed_file::FileError>()
            .is_none());
        let kind = short.downcast_ref::<Error>().map(Error::kind);
        assert_eq!(kind, Some(ErrorKind::OutOfMemory));
        let other = answer(zstd_sys::ZSTD_ErrorCode::ZSTD_error_corruption_detected as usize);
        assert!(other
            .downcast_ref::<crate::sealed_file::FileError>()
            .is_some());
        whole_of(5, 5).unwrap();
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
        assert!(e.contains("padded with zeros") || e.contains("more or less than one"));
        let e = refused(&says(&sealed, 1_000, kept + 1), MAX);
        assert!(e.contains("more or less than one"), "{e}");
        let mut old = sealed;
        old[HEAD] = 0x27; // zstd 0.7's
        assert!(refused(&old, MAX).contains("not zstd's"));
    }
}
