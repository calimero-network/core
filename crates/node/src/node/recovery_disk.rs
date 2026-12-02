//! Writing the recovery disk (`--recovery-dir`; the format is
//! [`crate::recovery_disk`]).
//!
//! Every [`RECOVERY_EVERY`], a node writes, for each app it holds (leader or
//! not, so any one surviving disk has a whole copy of what it held), the
//! app's state at its latest snapshot, sealed to the key of whoever upgrades
//! the app ([`SystemState::backup_holder`]); the bundles those apps run; and
//! per holder its slice of the system state ([`SystemState::holder_slice`]),
//! or for the operator the whole system state. Nothing is written for a
//! holder with no key ([`SystemState::backup_keys`]); a subject whose state
//! did not move since the last file is not written again; the newest
//! [`crate::recovery_disk::KEEP`] files of each subject are kept.

use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use eyre::Result as EyreResult;
use serde_json::Value;
use zeroize::Zeroizing;

use super::Node;
use crate::recovery_disk::{self as disk, Kind, NodeSigner, Subject};
use crate::system::{BackupHolder, SystemState};

/// How often the recovery disk is written.
pub const RECOVERY_EVERY: Duration = Duration::from_secs(300);

/// How long a segment no held app lists stays on the disk: an older app
/// file kept beside the newest (`KEEP`) may still name it.
pub const SEGMENT_KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// The name of an app's file segment on the disk, beside its app's files: one per app, since
/// each is sealed under a key only that app's recovery file leads to ([`seal_segment`]).
#[must_use]
pub fn segment_file(app_id: &str, hash: &str) -> String {
    format!("seg-{}", segment_name(app_id, hash))
}

/// What [`segment_file`] names after its prefix, and what a pass keeps.
fn segment_name(app_id: &str, hash: &str) -> String {
    format!("{app_id}.{hash}")
}

/// The key segment `hash` of an app's files is sealed under on the recovery disk: derived from
/// the app's file key, which only the app's sealed recovery file carries ([`disk::AppMeta`]), and
/// from the segment, so each key seals one content.
fn segment_key(file_key: &[u8; 32], hash: &str) -> [u8; 32] {
    crate::backup::tag(file_key, format!("calimero.recovery.segment.v1|{hash}"))
}

/// Segment `hash`'s bytes sealed for the recovery disk, which lies outside the TD: a segment is
/// stored in the clear on the TD's encrypted disk, so it is sealed before it leaves.
pub fn seal_segment(file_key: &[u8; 32], hash: &str, bytes: &[u8]) -> EyreResult<Vec<u8>> {
    let mut sealer = crate::files::FileSealer::with_key(segment_key(file_key, hash));
    let mut sealed = sealer.write(bytes)?;
    sealed.extend(sealer.finish()?.tail);
    Ok(sealed)
}

/// Opens what [`seal_segment`] wrote, and only if it is segment `hash` of the app whose file key
/// is `file_key`.
pub fn open_segment(file_key: &[u8; 32], hash: &str, sealed: &[u8]) -> Option<Vec<u8>> {
    use crate::files::{FileOpener, CHUNK_BYTES, TAG_BYTES};
    let want: [u8; 32] = hex::decode(hash).ok()?.try_into().ok()?;
    let chunks = sealed.len().div_ceil(CHUNK_BYTES + TAG_BYTES).max(1);
    let size = sealed.len().checked_sub(chunks * TAG_BYTES)? as u64;
    let mut opener = FileOpener::new(&segment_key(file_key, hash));
    let mut plain = opener.push(sealed).ok()?;
    plain.extend(opener.finish_expecting(size, &want).ok()?);
    Some(plain)
}

/// The segments a portable row of an app's state names: those of the sealed
/// file its blob record holds. A blob record that does not read is an error,
/// never "no segments": the restore would go on without that file's bytes.
pub fn segments_of_row(row: &calimero_log::PortableRow) -> EyreResult<Vec<String>> {
    use crate::app::rows;
    use crate::component::blobs::BlobRecord;
    match row {
        calimero_log::PortableRow::Hidden { tag, key, value }
            if *tag == rows::CBLOB && key.len() == 32 =>
        {
            let record = crate::stored::read::<BlobRecord>(value)
                .map_err(|e| eyre::eyre!("blob record {} does not read: {e}", hex::encode(key)))?;
            Ok(record
                .file
                .filter(|f| f.scope.is_none())
                .map(|f| f.segments)
                .unwrap_or_default())
        }
        _ => Ok(Vec::new()),
    }
}

/// Whether a recovery file carries `row`: every row but a run scope, so a restored run-scoped
/// file reads as lost, as its bytes are not on the disk either.
#[must_use]
pub fn on_disk(row: &calimero_log::PortableRow) -> bool {
    !matches!(
        row,
        calimero_log::PortableRow::Hidden { tag, .. } if *tag == crate::app::rows::CRUNSCOPE
    )
}

/// What the writer keeps between passes.
#[derive(Default)]
pub(crate) struct RecoveryWriter {
    /// The receipt key's attestation every file carries.
    attestation: OnceLock<Value>,
    /// The SHA-256 of the last `holder` or `system` body written, by
    /// subject, so an unchanged one is not written again.
    last: Mutex<HashMap<String, String>>,
}

/// What one pass wrote.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RecoveryPass {
    /// Files written.
    pub written: usize,
    /// Apps held here whose holder has no backup key: not recoverable
    /// without a mero-kms.
    pub without_key: usize,
}

impl Node {
    /// The attestation of this node's receipt key that its recovery files
    /// carry (`purpose=receipts` over [`disk::attestation_nonce`]).
    async fn recovery_attestation(&self) -> EyreResult<Value> {
        if let Some(v) = self.recovery.attestation.get() {
            return Ok(v.clone());
        }
        let nonce = disk::attestation_nonce(&self.config.cluster, self.config.node_id);
        let governance = self.sys(SystemState::governance);
        let mut report = [0; 64];
        report[..32].copy_from_slice(&nonce);
        report[32..].copy_from_slice(&calimero_client::attest::receipt_key_binding(
            &self.receipt_public(),
            &governance,
            &self.config.cluster,
            self.config.node_id,
        ));
        let quote = self
            .quoter
            .quote_in(crate::attest::Lane::Peer, report)
            .await?;
        let doc = crate::attest::AttestationDoc {
            quote: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, quote),
            transport_key: hex::encode(self.transport.public_key()),
            app_hash: hex::encode([0_u8; 32]),
            nonce: hex::encode(nonce),
            release: self.config.attested_release(),
            cluster: self.config.cluster.clone(),
            node: self.config.node_id,
            mock: self.config.attestation == crate::attest::Mode::Mock,
            receipt_key: Some(hex::encode(self.receipt_public())),
            governance: Some(governance),
            kms: None,
            job_key: None,
            cluster_identity: None,
            interval: None,
            scratch: None,
        };
        let v = serde_json::to_value(doc)?;
        let _set = self.recovery.attestation.set(v.clone());
        Ok(v)
    }

    fn recovery_subject(&self, kind: Kind, holder: &BackupHolder) -> Subject {
        Subject {
            kind,
            holder: holder.clone(),
            cluster: self.config.cluster.clone(),
            app: None,
            org: match holder {
                BackupHolder::Org(org) => Some(org.clone()),
                _ => None,
            },
            hash: None,
            group: 0,
            index: 0,
            written_at: crate::types::now_secs(),
            merod: env!("CARGO_PKG_VERSION").to_owned(),
            release: self.own_release(),
            node: self.config.node_id,
        }
    }

    /// Write the recovery disk once (see the module docs).
    pub async fn write_recovery(&self) -> EyreResult<RecoveryPass> {
        let mut pass = RecoveryPass::default();
        let Some(dir) = self.config.recovery_dir.clone() else {
            return Ok(pass);
        };
        let keys = self.sys(|s| s.backup_keys.clone());
        if keys.is_empty() {
            pass.without_key = self.apps.read().map(|a| a.len()).unwrap_or_default();
            return Ok(pass);
        }
        let attestation = self.recovery_attestation().await?;
        let signer = NodeSigner {
            key: &self.receipt_key,
            attestation: &attestation,
        };
        let recipient = |holder: &BackupHolder| -> Option<[u8; 32]> {
            let key = keys.get(&holder.key())?;
            hex::decode(&key.public_key).ok()?.try_into().ok()
        };

        // The segments each holder's directory must keep, by directory.
        let mut listed: HashMap<std::path::PathBuf, std::collections::HashSet<String>> =
            HashMap::new();
        // Each app this node holds, at its latest snapshot.
        let groups: Vec<_> = self
            .apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        for g in groups {
            let app_id = g.read_local(|m, _| m.app_id.clone());
            let found = self.sys(|s| {
                let app = s.apps.get(&app_id)?.clone();
                let holder = s.backup_holder(&app);
                Some((app, holder))
            });
            let Some((app, holder)) = found else {
                continue;
            };
            // A group being restored, or one this node keeps after the app
            // moved on, is not the app's state.
            if app.restore.is_some() || app.group != g.id() {
                continue;
            }
            let Some(to) = recipient(&holder) else {
                pass.without_key += 1;
                continue;
            };
            let at = disk::holder_dir(&dir, &holder);
            let Some((index, snapshot_id, file)) = self.fresh_snapshot(&g).await? else {
                continue;
            };
            let prefix = format!("app-{app_id}.");
            if !disk::files_of(&at, &format!("{prefix}{index:020}."))?.is_empty() {
                continue;
            }
            let mut subject = self.recovery_subject(Kind::App, &holder);
            subject.app = Some(app_id.clone());
            subject.group = g.id();
            subject.index = index;
            let meta = disk::AppMeta {
                record: serde_json::to_value(&app)?,
                file_key: hex::encode(Zeroizing::new(crate::backup::file_key(
                    &self.cluster_key,
                    &app_id,
                ))),
            };
            let cluster_key = self.cluster_key;
            let group = g.id();
            #[cfg(feature = "testing")]
            let before_rc41 = self.recovery_before_rc41(&g, &at, &app_id)?;
            let wrote = super::off_workers(|| {
                disk::write(&at, subject, &to, &signer, |out| {
                    disk::write_app_meta(out, &meta)?;
                    calimero_log::read_snapshot_rows(
                        &cluster_key,
                        group,
                        &snapshot_id,
                        &file,
                        |r| {
                            #[cfg(feature = "testing")]
                            let r = before_rc41.row(r);
                            if on_disk(&r) {
                                disk::write_row(out, &r)
                            } else {
                                Ok(())
                            }
                        },
                    )
                })
            })?;
            if wrote.is_some() {
                pass.written += 1;
            }
            let _pruned = disk::prune(&at, &prefix)?;
            let segments: Vec<String> = g.read_local(|m, _| {
                m.state
                    .component
                    .blobs
                    .records
                    .values()
                    .filter_map(|r| r.file.as_ref())
                    .filter(|f| f.scope.is_none())
                    .flat_map(|f| f.segments.clone())
                    .collect()
            });
            let file_key = crate::backup::file_key(&self.cluster_key, &app_id);
            for hash in &segments {
                pass.written +=
                    usize::from(self.write_recovery_segment(&at, &app_id, &file_key, hash)?);
            }
            listed
                .entry(at.clone())
                .or_default()
                .extend(segments.iter().map(|h| segment_name(&app_id, h)));
            for hash in std::iter::once(&app.bundle).chain(app.compute_bundle.as_ref()) {
                pass.written +=
                    usize::from(self.write_recovery_code(&at, &holder, &to, &signer, hash)?);
            }
        }

        for (at, keep) in &listed {
            let _gone = super::off_workers(|| prune_segments(at, keep))?;
        }

        // Each holder's slice of the system state; the operator's is the
        // whole state, where it upgrades apps.
        let index = self.system.applied();
        for (name, key) in &keys {
            let Some(to) = recipient(&key.holder) else {
                continue;
            };
            let (kind, body) = if key.holder == BackupHolder::Operator {
                if self.sys(|s| s.governance().app_upgrades) != crate::system::Authority::Operator {
                    continue;
                }
                (Kind::System, serde_json::to_vec(&self.sys_with_sessions())?)
            } else {
                let slice = self.sys(|s| s.holder_slice(&key.holder));
                if slice.apps.is_empty() && slice.org.is_none() {
                    continue;
                }
                (Kind::Holder, serde_json::to_vec(&slice)?)
            };
            let digest = hex::encode(ring::digest::digest(&ring::digest::SHA256, &body));
            let seen = self
                .recovery
                .last
                .lock()
                .map(|l| l.get(name) == Some(&digest))
                .unwrap_or_default();
            if seen {
                continue;
            }
            let at = disk::holder_dir(&dir, &key.holder);
            let mut subject = self.recovery_subject(kind, &key.holder);
            subject.group = self.system.id();
            subject.index = index;
            let wrote =
                super::off_workers(|| disk::write(&at, subject, &to, &signer, |out| out(&body)))?;
            if wrote.is_some() {
                pass.written += 1;
            }
            let _pruned = disk::prune(&at, &format!("{}.", kind.name()))?;
            if let Ok(mut l) = self.recovery.last.lock() {
                let _prev = l.insert(name.clone(), digest);
            }
        }
        Ok(pass)
    }

    /// Write segment `hash` of `app_id`'s files into `at` once, sealed ([`seal_segment`]);
    /// answers whether it did (`false`: there already, or not held here yet).
    fn write_recovery_segment(
        &self,
        at: &Path,
        app_id: &str,
        file_key: &[u8; 32],
        hash: &str,
    ) -> EyreResult<bool> {
        let path = at.join(segment_file(app_id, hash));
        if path.exists() {
            return Ok(false);
        }
        let Some(bytes) = self.engine.get_segment(hash)? else {
            return Ok(false);
        };
        let tmp = at.join(format!(".{}.tmp", segment_file(app_id, hash)));
        super::off_workers(|| {
            let sealed = seal_segment(file_key, hash, &bytes)?;
            std::fs::create_dir_all(at)?;
            std::fs::write(&tmp, &sealed)?;
            std::fs::rename(&tmp, &path)?;
            Ok::<_, eyre::Report>(())
        })?;
        Ok(true)
    }

    /// Write bundle `hash` to `holder`'s directory once; answers whether it
    /// wrote it (`false`: there already, or not held here).
    fn write_recovery_code(
        &self,
        at: &Path,
        holder: &BackupHolder,
        to: &[u8; 32],
        signer: &NodeSigner<'_>,
        hash: &str,
    ) -> EyreResult<bool> {
        let mut subject = self.recovery_subject(Kind::Code, holder);
        subject.hash = Some(hash.to_owned());
        if at.join(disk::file_name(&subject)).exists() {
            return Ok(false);
        }
        let Some(bytes) = self.engine.get_blob(hash)? else {
            return Ok(false);
        };
        let wrote = super::off_workers(|| disk::write(at, subject, to, signer, |out| out(&bytes)))?;
        Ok(wrote.is_some())
    }
}

/// Delete the segments in `at` no held app lists (`keep`) that were written
/// more than [`SEGMENT_KEEP`] ago. Answers how many went.
fn prune_segments(at: &Path, keep: &std::collections::HashSet<String>) -> EyreResult<usize> {
    let Ok(entries) = std::fs::read_dir(at) else {
        return Ok(0);
    };
    let mut gone = 0;
    for entry in entries {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        let Some(named) = name.strip_prefix("seg-") else {
            continue;
        };
        if keep.contains(named) {
            continue;
        }
        let age = entry.metadata()?.modified()?.elapsed().unwrap_or_default();
        if age > SEGMENT_KEEP {
            std::fs::remove_file(entry.path())?;
            gone += 1;
        }
    }
    Ok(gone)
}

/// Tests only: what a recovery file of a release before 1.0.0-rc.41 held in place of today's
/// rows ([`Node::write_recovery_as_before_rc41`]).
#[cfg(feature = "testing")]
#[derive(Default)]
struct BeforeRc41 {
    /// Today's id of each file to its old id and its old record.
    files: std::collections::BTreeMap<[u8; 32], ([u8; 32], Vec<u8>)>,
}

#[cfg(feature = "testing")]
impl BeforeRc41 {
    /// `row` as the earlier release wrote it: a file's record by its old id, a stored value's
    /// `BlobRef` to a file by its old id.
    fn row(&self, row: calimero_log::PortableRow) -> calimero_log::PortableRow {
        use crate::app::rows;
        use calimero_log::PortableRow;
        let PortableRow::Hidden { tag, key, value } = row else {
            return row;
        };
        if tag == rows::CBLOB {
            if let Some((old, record)) = <[u8; 32]>::try_from(key.as_slice())
                .ok()
                .and_then(|id| self.files.get(&id))
            {
                return PortableRow::Hidden {
                    tag,
                    key: old.to_vec(),
                    value: record.clone(),
                };
            }
        }
        if tag == rows::CKV {
            let mut value = value;
            for (new, (old, _)) in &self.files {
                let tagged = [&[0xD9, 0xCA, 0x1B, 0x58, 0x20][..], new].concat();
                let mut at = 0;
                while let Some(i) = value[at..].windows(tagged.len()).position(|w| w == tagged) {
                    let start = at + i + 5;
                    value[start..start + 32].copy_from_slice(old);
                    at = start + 32;
                }
            }
            return PortableRow::Hidden { tag, key, value };
        }
        PortableRow::Hidden { tag, key, value }
    }
}

#[cfg(feature = "testing")]
impl Node {
    /// Tests only: when [`Node::write_recovery_as_before_rc41`] is set, seal each of the app's
    /// files the old way, write its sealed segments to `at` as `seg-<hash>`, and answer how its
    /// rows change.
    fn recovery_before_rc41(
        &self,
        g: &calimero_log::Group<crate::app::AppMachine>,
        at: &Path,
        app_id: &str,
    ) -> EyreResult<BeforeRc41> {
        let mut out = BeforeRc41::default();
        if !self
            .probes
            .recovery_before_rc41
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return Ok(out);
        }
        let files: Vec<([u8; 32], u64, u64, Vec<String>)> = g.read_local(|m, _| {
            m.state
                .component
                .blobs
                .records
                .iter()
                .filter_map(|(id, r)| {
                    let f = r.file.as_ref().filter(|f| f.scope.is_none())?;
                    Some((*id, r.refs, r.idle_since_ms, f.segments.clone()))
                })
                .collect()
        });
        let file_key = crate::backup::file_key(&self.cluster_key, app_id);
        std::fs::create_dir_all(at)?;
        for (id, refs, idle_since_ms, segments) in files {
            let mut bytes = Vec::new();
            for hash in &segments {
                bytes.extend(
                    self.engine
                        .get_segment(hash)?
                        .ok_or_else(|| eyre::eyre!("segment {hash} is not here"))?,
                );
            }
            let old =
                crate::files::legacy::old_file(app_id, &file_key, &bytes, refs, idle_since_ms)?;
            for (hash, sealed) in &old.segments {
                std::fs::write(at.join(crate::files::legacy::segment_file(hash)), sealed)?;
            }
            let _prev = out.files.insert(id, (old.id, old.value));
        }
        Ok(out)
    }
}

#[cfg(test)]
mod segment_tests {
    use super::*;
    use crate::app::rows;

    /// A blob record that did not read gave "no segments", so a
    /// restore went on without that file's bytes and the restored app silently lost them.
    #[test]
    fn a_blob_record_that_does_not_read_is_an_error_not_no_segments() {
        let row = calimero_log::PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![1; 32],
            value: b"not a blob record".to_vec(),
        };
        let e = segments_of_row(&row).unwrap_err().to_string();
        assert!(e.contains("does not read"), "{e}");

        let plain = serde_json::json!({ "size": 1, "mime": "", "refs": 0, "idleSinceMs": 0 });
        let row = calimero_log::PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![1; 32],
            value: crate::stored::row(&plain).unwrap(),
        };
        assert_eq!(segments_of_row(&row).unwrap(), Vec::<String>::new());
    }

    /// A segment sealed for the recovery disk opens only as that segment of that app: another
    /// app's key, another hash or an altered byte does not open it.
    #[test]
    fn a_sealed_segment_opens_only_for_its_app_and_hash() {
        let bytes: Vec<u8> = (0..200_000).map(|i| (i % 251) as u8).collect();
        let hash = hex::encode(calimero_identity::sha256(&bytes));
        let sealed = seal_segment(&[1; 32], &hash, &bytes).unwrap();
        assert!(
            !sealed.windows(64).any(|w| w == &bytes[1000..1064]),
            "sealed"
        );
        assert_eq!(open_segment(&[1; 32], &hash, &sealed), Some(bytes.clone()));
        assert_eq!(open_segment(&[2; 32], &hash, &sealed), None, "another app");
        let other = hex::encode([7; 32]);
        assert_eq!(
            open_segment(&[1; 32], &other, &sealed),
            None,
            "another hash"
        );
        let mut altered = sealed.clone();
        altered[10] ^= 1;
        assert_eq!(open_segment(&[1; 32], &hash, &altered), None, "altered");
        let empty = hex::encode(calimero_identity::sha256(&[]));
        let sealed_empty = seal_segment(&[1; 32], &empty, &[]).unwrap();
        assert_eq!(
            open_segment(&[1; 32], &empty, &sealed_empty),
            Some(Vec::new())
        );
    }

    fn blob_row(scope: Option<&str>) -> calimero_log::PortableRow {
        let record = crate::component::blobs::BlobRecord {
            size: 1,
            mime: String::new(),
            refs: 0,
            idle_since_ms: 0,
            file: Some(crate::component::blobs::FileSeal {
                sha256: calimero_log::Bytes(vec![9; 32]),
                segments: vec![hex::encode([7; 32])],
                output: false,
                log: false,
                held: false,
                final_refs: 0,
                uploader: None,
                scope: scope.map(str::to_owned),
            }),
            charged: false,
            epoch: 0,
            metered: false,
        };
        calimero_log::PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![1; 32],
            value: crate::stored::row(&record).unwrap(),
        }
    }

    #[test]
    fn a_run_scope_is_not_written_to_a_recovery_file_and_every_other_row_is() {
        let hidden = |tag| calimero_log::PortableRow::Hidden {
            tag,
            key: b"run-1".to_vec(),
            value: b"v".to_vec(),
        };
        assert!(!on_disk(&hidden(rows::CRUNSCOPE)));
        assert!(on_disk(&hidden(rows::CPIPE)));
        assert!(on_disk(&hidden(rows::CBLOB)));
        assert!(on_disk(&calimero_log::PortableRow::Plain {
            key: b"h".to_vec(),
            value: b"v".to_vec(),
        }));
    }

    #[test]
    fn a_run_scoped_file_has_no_segments_to_copy() {
        assert_eq!(segments_of_row(&blob_row(None)).unwrap().len(), 1);
        assert!(segments_of_row(&blob_row(Some("run-1")))
            .unwrap()
            .is_empty());
    }
}
