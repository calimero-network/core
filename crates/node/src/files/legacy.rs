//! Files sealed before 1.0.0-rc.41, read only to convert them.
//!
//! A release before 1.0.0-rc.41 sealed each file under a data key of its own, wrapped under the
//! app's file key, and named it by the hashes of its ciphertext segments
//! (`calimero.file.segments.v1`). Such a file reaches a later release only through a recovery
//! file (a cluster on 1.0.0-rc.40 is recreated, not rolled), whose disk holds its sealed
//! segments as `seg-<hash>`. [`convert`] opens it, stores its bytes as segments named by their
//! hash, and answers the record under its new id; the old id becomes an alias of the new one
//! (`rows::CFALIAS`), so an id an app or a client kept still names the file
//! ([Files sealed before 1.0.0-rc.41](https://calimero-network.github.io/core/protocol/blobs/#files-sealed-before-100-rc41)).
//! Nothing new is ever written in the old form.

#[cfg(any(test, feature = "testing"))]
use std::collections::BTreeMap;

use calimero_log::Bytes;
use eyre::{bail, eyre, Result as EyreResult};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::backup::tag;
use crate::component::blobs::BlobRecord;
use calimero_sealed::file::{cipher, FileOpener, Segment, SegmentWriter};
use calimero_sealed::wrap::open;

const FILE_WRAP_LABEL: &str = "calimero.file-wrap.v1"; // HMAC label of a wrap subkey, before rc.41
const SALT_LEN: usize = 16; // the per-wrap salt of a file-key wrap, before rc.41

/// The name of a sealed segment on a recovery disk written before 1.0.0-rc.41: its ciphertext,
/// as stored, named by its hash.
#[must_use]
pub fn segment_file(hash: &str) -> String {
    format!("seg-{hash}")
}

/// What a file's record carried before 1.0.0-rc.41 beyond today's: its wrapped data key.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyRecord {
    #[serde(default)]
    file: Option<LegacyFile>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct LegacyFile {
    #[serde(default)]
    wrapped_key: Option<Bytes>,
    #[serde(default)]
    scope: Option<String>,
}

/// A file a recovery file holds in the old form: its record as today's reader takes it (the
/// segments still the ciphertext's) and its wrapped data key.
pub struct Legacy {
    pub record: BlobRecord,
    pub wrapped_key: Vec<u8>,
}

/// The file `value` records if it was sealed before 1.0.0-rc.41 and can be converted; none for
/// any other record. A file that went with a pipeline run (its key was the run's, which no
/// recovery file carries) is not converted: it reads as lost, as it would have.
pub fn legacy(value: &[u8]) -> EyreResult<Option<Legacy>> {
    let old: LegacyRecord = crate::stored::read(value)?;
    let Some(wrapped) = old
        .file
        .filter(|f| f.scope.is_none())
        .and_then(|f| f.wrapped_key)
    else {
        return Ok(None);
    };
    let record: BlobRecord = crate::stored::read(value)?;
    if record.file.is_none() {
        return Ok(None);
    }
    Ok(Some(Legacy {
        record,
        wrapped_key: wrapped.0,
    }))
}

/// Open a data key wrapped under `file_key` for `app_id` before 1.0.0-rc.41:
/// `salt || nonce || AES-256-GCM(HMAC(file_key, label || salt), data_key)`, bound to the app.
pub fn unwrap_key(
    file_key: &[u8; 32],
    app_id: &str,
    wrapped: &[u8],
) -> EyreResult<Zeroizing<[u8; 32]>> {
    let Some((salt, rest)) = wrapped.split_first_chunk::<SALT_LEN>() else {
        bail!("the wrapped key is truncated");
    };
    let label = [FILE_WRAP_LABEL.as_bytes(), salt.as_slice()].concat();
    let key = cipher(&Zeroizing::new(tag(file_key, label)));
    open(&key, app_id.as_bytes(), rest)
}

/// What [`convert`] makes of one file: its record under its new id.
pub struct Converted {
    pub id: [u8; 32],
    pub record: BlobRecord,
}

/// Convert `file` of `app_id`: read its sealed segments in order through `read` (each checked
/// against its hash), open them with its data key, cut the bytes into today's segments and hand
/// each to `store`, then check the whole against the recorded size and SHA-256. Holds at most
/// one segment of each form. Fails on a segment that is missing, altered or under another key.
pub fn convert(
    app_id: &str,
    file_key: &[u8; 32],
    file: &Legacy,
    mut read: impl FnMut(&str) -> EyreResult<Option<Vec<u8>>>,
    mut store: impl FnMut(Segment) -> EyreResult<()>,
) -> EyreResult<Converted> {
    let seal = file
        .record
        .file
        .as_ref()
        .ok_or_else(|| eyre!("not a file"))?;
    let data_key = unwrap_key(file_key, app_id, &file.wrapped_key)?;
    let mut opener = FileOpener::new(&data_key);
    let mut writer = SegmentWriter::new();
    for hash in &seal.segments {
        let sealed = read(hash)?.ok_or_else(|| eyre!("segment {hash} is missing"))?;
        if hex::encode(calimero_identity::sha256(&sealed)) != *hash {
            bail!("segment {hash} is altered");
        }
        for segment in writer.write(&opener.push(&sealed)?)? {
            store(segment)?;
        }
    }
    let sha256: [u8; 32] = seal
        .sha256
        .0
        .as_slice()
        .try_into()
        .map_err(|_| eyre!("the record names no SHA-256"))?;
    let last = opener.finish_expecting(file.record.size, &sha256)?;
    for segment in writer.write(&last)? {
        store(segment)?;
    }
    let done = writer.finish()?;
    store(done.last)?;
    let mut record = file.record.clone();
    if let Some(f) = record.file.as_mut() {
        f.segments = done.segments.iter().map(hex::encode).collect();
    }
    Ok(Converted {
        id: done.id,
        record,
    })
}

/// Tests only: the id a file had before 1.0.0-rc.41: the old domain over its ciphertext segments.
#[cfg(any(test, feature = "testing"))]
pub fn old_id(segments: &[[u8; 32]]) -> [u8; 32] {
    let mut preimage = b"calimero.file.segments.v1\0".to_vec();
    preimage.extend_from_slice(
        &u32::try_from(segments.len())
            .unwrap_or(u32::MAX)
            .to_be_bytes(),
    );
    preimage.extend(segments.concat());
    calimero_identity::sha256(&preimage)
}

/// Tests only: a file as a release before 1.0.0-rc.41 sealed it: its ciphertext segments by hash, its
/// record (with the wrapped key) as stored, and its old id.
#[cfg(any(test, feature = "testing"))]
pub struct OldFile {
    pub id: [u8; 32],
    pub value: Vec<u8>,
    pub segments: BTreeMap<String, Vec<u8>>,
}

/// Tests only: seal `bytes` the old way for `app_id` under `file_key`: one STREAM under a fresh data key,
/// cut every 256 chunks (16 MiB of plaintext), the key wrapped under the file key.
#[cfg(any(test, feature = "testing"))]
pub fn old_file(
    app_id: &str,
    file_key: &[u8; 32],
    bytes: &[u8],
    refs: u64,
    idle_since_ms: u64,
) -> EyreResult<OldFile> {
    use calimero_sealed::file::{FileSealer, CHUNK_BYTES, SEGMENT_BYTES, TAG_BYTES};
    use calimero_sealed::wrap::seal;
    let data_key: [u8; 32] = calimero_identity::random();
    let mut sealer = FileSealer::with_key(data_key);
    let mut sealed = sealer.write(bytes)?;
    sealed.extend(sealer.finish()?.tail);
    let per = SEGMENT_BYTES / CHUNK_BYTES * (CHUNK_BYTES + TAG_BYTES);
    let mut segments = BTreeMap::new();
    let mut hashes = Vec::new();
    for part in sealed.chunks(per) {
        let hash = calimero_identity::sha256(part);
        hashes.push(hash);
        let _prev = segments.insert(hex::encode(hash), part.to_vec());
    }
    let salt: [u8; SALT_LEN] = calimero_identity::random();
    let label = [FILE_WRAP_LABEL.as_bytes(), salt.as_slice()].concat();
    let key = cipher(&Zeroizing::new(tag(file_key, label)));
    let wrapped = [
        salt.as_slice(),
        &seal(
            &key,
            calimero_identity::random(),
            app_id.as_bytes(),
            &data_key,
        )?,
    ]
    .concat();
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct OldSeal {
        sha256: Bytes,
        wrapped_key: Bytes,
        segments: Vec<String>,
    }
    #[derive(serde::Serialize)]
    #[serde(rename_all = "camelCase")]
    struct OldRecord {
        size: u64,
        mime: String,
        refs: u64,
        idle_since_ms: u64,
        file: OldSeal,
    }
    let value = crate::stored::row(&OldRecord {
        size: bytes.len() as u64,
        mime: String::new(),
        refs,
        idle_since_ms,
        file: OldSeal {
            sha256: Bytes(calimero_identity::sha256(bytes).to_vec()),
            wrapped_key: Bytes(wrapped),
            segments: hashes.iter().map(hex::encode).collect(),
        },
    })?;
    Ok(OldFile {
        id: old_id(&hashes),
        value,
        segments,
    })
}

#[cfg(test)]
mod tests {
    use calimero_sealed::file::SEGMENT_BYTES;

    use super::*;
    use crate::component::blobs::FileSeal;

    fn convert_old(old: &OldFile, key: &[u8; 32]) -> EyreResult<(Converted, Vec<Vec<u8>>)> {
        let legacy = legacy(&old.value)?.expect("an old file");
        let mut stored = Vec::new();
        let done = convert(
            "app",
            key,
            &legacy,
            |h| Ok(old.segments.get(h).cloned()),
            |s| {
                assert_eq!(s.hash, calimero_identity::sha256(&s.bytes));
                stored.push(s.bytes);
                Ok(())
            },
        )?;
        Ok((done, stored))
    }

    /// A file sealed the old way comes out as its bytes, cut into today's segments, under the id
    /// today's files have, with every other field of its record kept.
    #[test]
    fn an_old_file_converts_to_its_bytes_under_todays_id() {
        let key = [3; 32];
        for len in [0, 5, SEGMENT_BYTES, SEGMENT_BYTES + 1] {
            let bytes: Vec<u8> = (0..len).map(|i| (i % 251) as u8).collect();
            let old = old_file("app", &key, &bytes, 2, 7).unwrap();
            let (done, stored) = convert_old(&old, &key).unwrap();
            assert_eq!(stored.concat(), bytes, "{len}");
            let hashes: Vec<[u8; 32]> = stored
                .iter()
                .map(|s| calimero_identity::sha256(s))
                .collect();
            assert_eq!(done.id, calimero_sealed::file::file_id(&hashes));
            assert_ne!(done.id, old.id);
            let seal: &FileSeal = done.record.file.as_ref().unwrap();
            assert_eq!(
                seal.segments,
                hashes.iter().map(hex::encode).collect::<Vec<_>>()
            );
            assert_eq!((done.record.size, done.record.refs), (len as u64, 2));
            let again = crate::stored::row(&done.record).unwrap();
            assert!(
                legacy(&again).unwrap().is_none(),
                "a converted record is not old"
            );
        }
    }

    /// The same bytes sealed twice the old way (two data keys, two old ids) are one file now.
    #[test]
    fn two_old_copies_of_the_same_bytes_are_one_file() {
        let key = [3; 32];
        let a = old_file("app", &key, b"same", 1, 7).unwrap();
        let b = old_file("app", &key, b"same", 1, 7).unwrap();
        assert_ne!(a.id, b.id);
        assert_eq!(
            convert_old(&a, &key).unwrap().0.id,
            convert_old(&b, &key).unwrap().0.id
        );
    }

    /// Another app's file key, an altered or a missing segment: nothing is answered as the file.
    #[test]
    fn an_old_file_that_does_not_open_is_an_error() {
        let key = [3; 32];
        let old = old_file("app", &key, b"secret", 0, 7).unwrap();
        assert!(convert_old(&old, &[4; 32]).is_err(), "another key");
        let mut altered = old_file("app", &key, b"secret", 0, 7).unwrap();
        for s in altered.segments.values_mut() {
            s[0] ^= 1;
        }
        assert!(convert_old(&altered, &key).is_err(), "altered");
        let mut gone = old_file("app", &key, b"secret", 0, 7).unwrap();
        gone.segments.clear();
        assert!(convert_old(&gone, &key).is_err(), "missing");
    }

    /// Today's records, plain blobs and a run's file are not old files.
    #[test]
    fn only_a_file_with_a_wrapped_key_and_no_run_scope_is_old() {
        let record = |file: Option<FileSeal>| BlobRecord {
            size: 1,
            mime: String::new(),
            refs: 0,
            idle_since_ms: 0,
            file,
            charged: false,
            epoch: 0,
            metered: false,
        };
        let seal = FileSeal {
            sha256: Bytes(vec![1; 32]),
            segments: vec![hex::encode([2; 32])],
            output: false,
            log: false,
            held: false,
            final_refs: 0,
            uploader: None,
            scope: None,
        };
        let today = crate::stored::row(&record(Some(seal))).unwrap();
        assert!(legacy(&today).unwrap().is_none());
        let plain = crate::stored::row(&record(None)).unwrap();
        assert!(legacy(&plain).unwrap().is_none());
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct Scoped {
            size: u64,
            mime: String,
            refs: u64,
            idle_since_ms: u64,
            file: ScopedSeal,
        }
        #[derive(serde::Serialize)]
        #[serde(rename_all = "camelCase")]
        struct ScopedSeal {
            sha256: Bytes,
            wrapped_key: Bytes,
            segments: Vec<String>,
            scope: String,
        }
        let scoped = crate::stored::row(&Scoped {
            size: 1,
            mime: String::new(),
            refs: 0,
            idle_since_ms: 0,
            file: ScopedSeal {
                sha256: Bytes(vec![1; 32]),
                wrapped_key: Bytes(vec![9; 60]),
                segments: vec![hex::encode([2; 32])],
                scope: "run-1".into(),
            },
        })
        .unwrap();
        assert!(legacy(&scoped).unwrap().is_none());
    }
}
