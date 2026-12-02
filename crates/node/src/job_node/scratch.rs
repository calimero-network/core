//! How a run's files lie on a job node's scratch disk: one slot per segment of the file's bytes,
//! segment `k` in slot `k`. Where the disk keeps them from the host (a data disk the TD encrypts
//! with a key from mero-kms, or memory), a slot holds the segment as it is. Where it does not, the
//! node seals each slot under a key it draws at start and holds only in memory, so the disk never
//! holds a run's file in the clear, and a restart, which empties the scratch, loses nothing
//! ([The job node](https://calimero-network.github.io/core/protocol/compute-actions/#the-job-node)).

use std::fs::File;
use std::io::{self, Read};
use std::sync::Arc;

use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};

use crate::files::SEGMENT_BYTES;

/// Bytes a sealed slot adds to its segment: the nonce before it, the tag after it.
pub(super) const SEALED_SLOT_OVERHEAD: usize = NONCE_LEN + 16;
/// Domain of a sealed slot's associated data, with the slot's index after it.
const SLOT_AAD_DOMAIN: &[u8] = b"calimero.job-scratch-slot.v1";

/// The key a job node seals its scratch under: drawn at start, never written or sent.
pub(super) struct ScratchKey(LessSafeKey);

impl ScratchKey {
    /// A new random key.
    pub(super) fn generate() -> eyre::Result<Self> {
        let bytes = zeroize::Zeroizing::new(calimero_identity::random::<32>());
        let key = UnboundKey::new(&AES_256_GCM, bytes.as_ref())
            .map_err(|_| eyre::eyre!("cannot make the scratch key"))?;
        Ok(Self(LessSafeKey::new(key)))
    }
}

/// The layout of this node's scratch files: as they are, or sealed under its [`ScratchKey`].
#[derive(Clone, Default)]
pub(super) struct Scratch(Option<Arc<ScratchKey>>);

impl Scratch {
    /// Slots that hold their segments sealed under `key`.
    pub(super) fn sealed(key: ScratchKey) -> Self {
        Self(Some(Arc::new(key)))
    }

    /// Whether slots are sealed.
    pub(super) const fn is_sealed(&self) -> bool {
        self.0.is_some()
    }

    /// Bytes one whole slot takes on disk.
    pub(super) const fn slot_bytes(&self) -> usize {
        if self.0.is_some() {
            SEGMENT_BYTES + SEALED_SLOT_OVERHEAD
        } else {
            SEGMENT_BYTES
        }
    }

    /// Where slot `k` starts in its file.
    pub(super) fn slot_start(&self, k: usize) -> u64 {
        (k as u64).saturating_mul(self.slot_bytes() as u64)
    }

    /// What slot `k` holds for `segment`.
    pub(super) fn seal(&self, k: usize, segment: &[u8]) -> io::Result<Vec<u8>> {
        let Some(key) = &self.0 else {
            return Ok(segment.to_vec());
        };
        let nonce_bytes = calimero_identity::random::<NONCE_LEN>();
        let mut out = Vec::with_capacity(segment.len() + SEALED_SLOT_OVERHEAD);
        out.extend_from_slice(&nonce_bytes);
        out.extend_from_slice(segment);
        let tag = key
            .0
            .seal_in_place_separate_tag(
                Nonce::assume_unique_for_key(nonce_bytes),
                Aad::from(slot_aad(k)),
                &mut out[NONCE_LEN..],
            )
            .map_err(|_| io::Error::other("cannot seal a scratch slot"))?;
        out.extend_from_slice(tag.as_ref());
        Ok(out)
    }

    /// The segment slot `k` holds, from its bytes on disk.
    pub(super) fn open(&self, k: usize, mut slot: Vec<u8>) -> io::Result<Vec<u8>> {
        let Some(key) = &self.0 else {
            return Ok(slot);
        };
        let altered = || io::Error::new(io::ErrorKind::InvalidData, "a scratch slot was altered");
        if slot.len() < SEALED_SLOT_OVERHEAD {
            return Err(altered());
        }
        let nonce: [u8; NONCE_LEN] = slot[..NONCE_LEN].try_into().map_err(|_| altered())?;
        let plain_len = key
            .0
            .open_in_place(
                Nonce::assume_unique_for_key(nonce),
                Aad::from(slot_aad(k)),
                &mut slot[NONCE_LEN..],
            )
            .map_err(|_| altered())?
            .len();
        slot.copy_within(NONCE_LEN..NONCE_LEN + plain_len, 0);
        slot.truncate(plain_len);
        Ok(slot)
    }

    /// A reader of the bytes of the scratch file `file`, a slot at a time.
    pub(super) fn reader(&self, file: File) -> SlotReader {
        SlotReader {
            file,
            scratch: self.clone(),
            k: 0,
            held: Vec::new(),
            at: 0,
        }
    }
}

fn slot_aad(k: usize) -> [u8; SLOT_AAD_DOMAIN.len() + 8] {
    let mut aad = [0; SLOT_AAD_DOMAIN.len() + 8];
    aad[..SLOT_AAD_DOMAIN.len()].copy_from_slice(SLOT_AAD_DOMAIN);
    aad[SLOT_AAD_DOMAIN.len()..].copy_from_slice(&(k as u64).to_be_bytes());
    aad
}

/// Reads a scratch file's bytes in order, opening one slot at a time: at most one segment in memory.
pub(super) struct SlotReader {
    file: File,
    scratch: Scratch,
    /// The next slot to read.
    k: usize,
    held: Vec<u8>,
    at: usize,
}

impl Read for SlotReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.at == self.held.len() {
            let mut slot = Vec::with_capacity(self.scratch.slot_bytes());
            let read = (&mut self.file)
                .take(self.scratch.slot_bytes() as u64)
                .read_to_end(&mut slot)?;
            if read == 0 {
                return Ok(0);
            }
            self.held = self.scratch.open(self.k, slot)?;
            self.k += 1;
            self.at = 0;
            if self.held.is_empty() {
                return Ok(0);
            }
        }
        let n = buf.len().min(self.held.len() - self.at);
        buf[..n].copy_from_slice(&self.held[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Seek, SeekFrom, Write};

    use super::*;

    fn write_slots(scratch: &Scratch, segments: &[Vec<u8>]) -> tempfile::NamedTempFile {
        let mut f = tempfile::NamedTempFile::new().unwrap();
        for (k, s) in segments.iter().enumerate() {
            f.as_file_mut()
                .seek(SeekFrom::Start(scratch.slot_start(k)))
                .unwrap();
            f.as_file_mut()
                .write_all(&scratch.seal(k, s).unwrap())
                .unwrap();
        }
        f
    }

    fn read_all(scratch: &Scratch, f: &tempfile::NamedTempFile) -> io::Result<Vec<u8>> {
        let mut out = Vec::new();
        let _n = scratch
            .reader(File::open(f.path()).unwrap())
            .read_to_end(&mut out)?;
        Ok(out)
    }

    #[test]
    fn a_sealed_scratch_file_holds_none_of_its_bytes_and_reads_back_whole() {
        let scratch = Scratch::sealed(ScratchKey::generate().unwrap());
        let segments = vec![vec![7u8; SEGMENT_BYTES], b"the secret tail".to_vec()];
        let f = write_slots(&scratch, &segments);
        let on_disk = std::fs::read(f.path()).unwrap();
        assert_eq!(
            on_disk.len(),
            SEGMENT_BYTES + 15 + 2 * SEALED_SLOT_OVERHEAD,
            "each slot is its segment and its nonce and tag"
        );
        assert!(
            !on_disk.windows(15).any(|w| w == b"the secret tail")
                && !on_disk.windows(64).any(|w| w == [7u8; 64]),
            "no segment is on disk in the clear"
        );
        assert_eq!(read_all(&scratch, &f).unwrap(), segments.concat());
    }

    #[test]
    fn a_slot_altered_on_disk_or_moved_to_another_place_does_not_open() {
        let scratch = Scratch::sealed(ScratchKey::generate().unwrap());
        let a = scratch.seal(0, b"first").unwrap();
        let b = scratch.seal(1, b"second").unwrap();
        assert!(scratch.open(1, a.clone()).is_err(), "slot 0 read as slot 1");
        let mut flipped = b;
        flipped[SEALED_SLOT_OVERHEAD] ^= 1;
        assert!(scratch.open(1, flipped).is_err());
        let other = Scratch::sealed(ScratchKey::generate().unwrap());
        assert!(
            other.open(0, a).is_err(),
            "another node's key opens nothing"
        );
    }

    #[test]
    fn a_plain_scratch_file_is_its_bytes() {
        let scratch = Scratch::default();
        let segments = vec![vec![1u8; SEGMENT_BYTES], b"tail".to_vec()];
        let f = write_slots(&scratch, &segments);
        assert_eq!(std::fs::read(f.path()).unwrap(), segments.concat());
        assert_eq!(read_all(&scratch, &f).unwrap(), segments.concat());
    }

    #[test]
    fn an_empty_sealed_file_reads_as_empty() {
        let scratch = Scratch::sealed(ScratchKey::generate().unwrap());
        let f = write_slots(&scratch, &[Vec::new()]);
        assert_eq!(read_all(&scratch, &f).unwrap(), Vec::<u8>::new());
    }
}
