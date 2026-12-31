//! Writing the recovery disk (`--recovery-dir`; the format is
//! [`crate::recovery_disk`]).
//!
//! Every [`RECOVERY_EVERY`], a node writes, for each app it holds (leader or
//! not, so any one surviving disk has a whole copy of what it held), the
//! app's state at its latest snapshot, sealed to the key of whoever upgrades
//! the app ([`SystemState::backup_holder`]); the segments of its files, one this node
//! lacks tried again on each pass; the bundles those apps run; and
//! per holder its slice of the system state ([`SystemState::holder_slice`]),
//! or for the operator the whole system state. Nothing is written for a
//! holder with no key ([`Recovery::backup_keys`](calimero_control_plane::system::Recovery::backup_keys)); a subject whose state
//! did not move since the last file is not written again; the newest
//! [`crate::recovery_disk::KEEP`] files of each subject are kept, and the newest of its
//! present group.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use eyre::Result as EyreResult;
use serde_json::Value;
use tracing::warn;
use zeroize::Zeroizing;

use super::{applied_here, has_copy, Node};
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
            Ok(record.file.segments)
        }
        _ => Ok(Vec::new()),
    }
}

/// What the writer keeps between passes.
#[derive(Default)]
pub(crate) struct RecoveryWriter {
    /// The receipt key's attestation every file carries.
    attestation: OnceLock<Value>,
    /// The SHA-256 of the last `holder` or `system` body written, by
    /// subject, so an unchanged one is not written again.
    last: Mutex<HashMap<String, String>>,
    apps: crate::last_written::LastWritten,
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
    /// Test hook: what this node signs its recovery files with.
    #[cfg(feature = "testing")]
    pub async fn recovery_signer(&self) -> EyreResult<(ed25519_dalek::SigningKey, Value)> {
        Ok((self.receipt_key.clone(), self.recovery_attestation().await?))
    }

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
            slots: None,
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
            merod: crate::RELEASE_VERSION.to_owned(),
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
        let mut keys = self.sys(|s| s.recovery.backup_keys.clone());
        // An organization a joint account owns has the key its earlier owner set at most: a
        // backup would open to that one person every file its members hold together.
        keys.retain(|_, k| match &k.holder {
            BackupHolder::Org(org) => !self.sys_with_org(org, |s, o| s.joint_owns(o)),
            _ => true,
        });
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
        let mut listed: HashMap<std::path::PathBuf, HashSet<String>> = HashMap::new();
        // Each app this node holds, at its latest snapshot.
        let groups: Vec<_> = self
            .apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        // A failing app (its Raft core stopped on an entry this release cannot decode, a write
        // that fails) is logged and the pass goes on to the next: one such app kept every app
        // listed after it off the recovery disk.
        let mut failed: Vec<(String, eyre::Report)> = Vec::new();
        // A replica still getting its copy, or a newer one, has nothing of the app to write.
        let (groups, skipped): (Vec<_>, Vec<_>) = groups.into_iter().partition(|g| has_copy(g));
        // The apps whose segments this pass lists, and those whose segments it cannot.
        let mut read = HashSet::new();
        let mut unread: HashSet<String> = self.sys_machine(|m| {
            (skipped.iter().filter_map(|g| m.app_of_group(g.id())))
                .map(|app| app.app_id.clone())
                .collect()
        });
        for g in groups {
            let app_id = g.read_local(|m, _| m.app_id.clone());
            // Answers whether it listed the app's segments.
            let one = async {
                let found = self.sys(|s| {
                    let app = s.apps.records.get(&app_id)?.clone();
                    let holder = s.backup_holder(&app);
                    Some((app, holder))
                });
                let Some((app, holder)) = found else {
                    return Ok(false);
                };
                // A group being restored, or one this node keeps after the app
                // moved on, is not the app's state.
                if app.restore.is_some() || app.group != g.id() {
                    return Ok(false);
                }
                // The leader of an app that never started holds nothing to recover.
                if g.read_local(|m, _| m.state.bundle.is_none()) {
                    return Ok(false);
                }
                let Some(to) = recipient(&holder) else {
                    pass.without_key += 1;
                    return Ok(false);
                };
                let at = disk::holder_dir(&dir, &holder);
                // Before a file is sealed for it: a follower keeps none.
                let prefix = format!("app-{app_id}.");
                // A new backup key seals the app again.
                let written = at.join(&prefix).join(hex::encode(to));
                if !self.recovery.apps.holds(&written, g.id(), applied_here(&g)) {
                    let (last, snapshot_id, file) = self.fresh_snapshot(&g).await?;
                    let index = last.map_or(0, |l| l.index);
                    // Written before this process started.
                    let there = disk::files_of(&at, &format!("{prefix}{index:020}."))?;
                    let same = |p: &std::path::PathBuf| {
                        disk::read(p).is_ok_and(|opened| {
                            let h = opened.header;
                            h.group == g.id()
                                && h.cluster == self.config.cluster
                                && h.node == self.config.node_id
                                && h.recipient == hex::encode(to)
                        })
                    };
                    if let Some(path) = there.into_iter().find(same) {
                        self.recovery.apps.note(
                            written,
                            (g.id(), g.status().term),
                            index,
                            vec![path],
                        );
                    } else {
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
                        let wrote = super::off_workers(|| {
                            disk::write(&at, subject, &to, &signer, |out| {
                                disk::write_app_meta(out, &meta)?;
                                calimero_log::read_snapshot_rows(
                                    &cluster_key,
                                    group,
                                    &snapshot_id,
                                    std::fs::File::open(&file)?,
                                    |r| disk::write_row(out, &r),
                                )
                            })
                        })?;
                        drop(file);
                        if let Some(path) = &wrote {
                            pass.written += 1;
                            let files = vec![path.clone()];
                            self.recovery.apps.note(
                                written,
                                (g.id(), g.status().term),
                                index,
                                files,
                            );
                        }
                        let _pruned = disk::prune(&at, &prefix, g.id(), wrote.as_deref())?;
                    }
                }
                // On every pass: a segment this node lacked at the last one may be here now.
                let segments: Vec<String> = g.read_local(|m, _| {
                    m.state
                        .component
                        .blobs
                        .records
                        .values()
                        .flat_map(|r| r.file.segments.clone())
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
                Ok::<bool, eyre::Report>(true)
            };
            let one = one.await;
            let _new = if matches!(one, Ok(true)) {
                read.insert(app_id.clone())
            } else {
                unread.insert(app_id.clone())
            };
            if let Err(e) = one {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(group = g.id(), error_kind = %error_kind, "an app was not written to the recovery disk; the pass goes on");
                failed.push((app_id, e));
            }
        }

        // An app may have no group here: one of this node that did not start, or one that waits
        // to be restored from a file that may list them.
        self.sys(|s| {
            let unlisted = (s.apps.records.values())
                .filter(|a| a.restore.is_some() || a.replicas.contains(&self.config.node_id))
                .filter(|a| !read.contains(&a.app_id));
            unread.extend(unlisted.map(|a| a.app_id.clone()));
        });
        for (at, keep) in &listed {
            let _gone = super::off_workers(|| prune_segments(at, keep, &unread))?;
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
                (
                    Kind::System,
                    serde_json::to_vec(&self.sys_without_sessions())?,
                )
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
            // A file of this index and second is there already: a later pass writes this body.
            if wrote.is_none() {
                continue;
            }
            pass.written += 1;
            let prefix = format!("{}.", kind.name());
            let _pruned = disk::prune(&at, &prefix, self.system.id(), wrote.as_deref())?;
            if let Ok(mut l) = self.recovery.last.lock() {
                let _prev = l.insert(name.clone(), digest);
            }
        }
        let mut failures = failed.into_iter();
        let Some((first, e)) = failures.next() else {
            return Ok(pass);
        };
        let others = failures.count();
        Err(e.wrap_err(format!(
            "writing app {first} to the recovery disk (and {others} other apps); {} files written",
            pass.written
        )))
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
        let name = segment_file(app_id, hash);
        if super::off_workers(|| at.join(&name).exists()) {
            return Ok(false);
        }
        let Some(bytes) = self.engine.get_segment(hash)? else {
            return Ok(false);
        };
        super::off_workers(|| {
            let sealed = seal_segment(file_key, hash, &bytes)?;
            std::fs::create_dir_all(at)?;
            crate::backup::put_file(at, &name, &sealed)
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
/// more than [`SEGMENT_KEEP`] ago, but none of an app in `unread`: what those list
/// is not known. Answers how many went.
fn prune_segments(
    at: &Path,
    keep: &HashSet<String>,
    unread: &HashSet<String>,
) -> EyreResult<usize> {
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
        let of_unread = (named.rsplit_once('.')).is_some_and(|(app, _)| unread.contains(app));
        if of_unread || keep.contains(named) {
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

        let no_file = serde_json::json!({ "size": 1, "mime": "", "refs": 0, "idleSinceMs": 0 });
        let row = calimero_log::PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![1; 32],
            value: crate::stored::row(&no_file).unwrap(),
        };
        let e = segments_of_row(&row).unwrap_err().to_string();
        assert!(e.contains("does not read"), "a record with no file: {e}");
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

    fn blob_row() -> calimero_log::PortableRow {
        let record = crate::component::blobs::BlobRecord {
            size: 1,
            mime: String::new(),
            refs: 0,
            idle_since_ms: 0,
            file: crate::component::blobs::FileSeal {
                sha256: calimero_log::Bytes(vec![9; 32]),
                segments: vec![hex::encode([7; 32])],
                output: false,
                log: false,
                held: false,
                final_refs: 0,
                uploader: None,
                content_type: None,
                sources: Vec::new(),
            },
            uncharged: false,
        };
        calimero_log::PortableRow::Hidden {
            tag: rows::CBLOB,
            key: vec![1; 32],
            value: crate::stored::row(&record).unwrap(),
        }
    }

    #[test]
    fn a_blob_row_names_the_segments_of_its_file() {
        assert_eq!(segments_of_row(&blob_row()).unwrap().len(), 1);
    }
}
