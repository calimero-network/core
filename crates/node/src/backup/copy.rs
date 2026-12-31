//! A full copy of an app's state, backup format 2: its rows ([`calimero_log::state_copy`]) beside a
//! sealed manifest that says whose they are and where in its log, and later the proof of it.
//!
//! Spec: [Pieces](https://calimero-network.github.io/core/protocol/operator/#pieces)

use std::io::{BufReader, BufWriter, Read, Seek};
use std::path::{Path, PathBuf};

use calimero_log::state_copy::{read_copy, CopyWriter, Rows, COPY_FORMAT};
use calimero_log::types::LogId;
use calimero_log::{NodeId, StateDigest, SteadyFile};
use serde::{Deserialize, Serialize};

use super::pack::{known, History, Proof};
use super::{
    aside, bad, check_release, file_name, file_sha256, manifest_aad, manifest_path, not_the_one,
    open_file, open_plain, parse_name, put_aside, put_file, read_at_most, sha256_of, sync_dir, tag,
    BackupError, Manifest, MANIFEST_MAGIC, MANIFEST_SUFFIX, MAX_MANIFEST_BYTES, SYSTEM,
};
use crate::component::is_secrets_key;
use crate::node::pieces::{Crashed, Step};

/// What the name of a copy's proof ends with, beside its file's.
pub const PROOF_SUFFIX: &str = ".proof";
const COPY_ID_LABEL: &str = "calimero.backup.copy-id.v2";
const PROOF_FORMAT: u32 = 1;

/// What the file of a copy's proof holds. A field of a later release is passed over, unless
/// [`Self::needed_to_read`] names it.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProofFile {
    format: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    needed_to_read: Vec<String>,
    proof: Proof,
}

/// The part of [`ProofFile`] that reads whatever its format is.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ProofHead {
    format: u32,
    #[serde(default)]
    needed_to_read: Vec<String>,
}

/// What a full copy records about itself, sealed beside it as `{name}.manifest`. A field of a later
/// release is passed over, unless [`Self::needed_to_read`] names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CopyManifest {
    /// First, and by the name every release reads it under: an older one says which it lacks.
    pub format: u32,
    pub merod: String,
    /// The mero-tee release the writing node attested.
    pub release: String,
    pub node: NodeId,
    pub of: History,
    /// The last entry the state holds.
    pub last: LogId,
    pub digest: StateDigest,
    pub digest_version: u32,
    pub state_bytes: u64,
    pub state_rows: u64,
    /// When the writer's replica applied `last`, by its own clock, Unix seconds.
    pub at: u64,
    /// The writer does not know that time, as after a start: `at` was taken once it had read the
    /// state, so it is too late, never too early.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub guessed: bool,
    /// Up to when nothing came after `last`, by the same clock: taken before the writer asked for
    /// the log's end. `None`: it did not learn whether `last` was the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub confirmed_at: Option<u64>,
    /// Of its file.
    pub file_bytes: u64,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub needed_to_read: Vec<String>,
}

/// Fields of `parts` one after another, each with its length before it.
fn joined(parts: &[&[u8]]) -> Vec<u8> {
    let mut out = Vec::new();
    for part in parts {
        out.extend_from_slice(&(part.len() as u64).to_be_bytes());
        out.extend_from_slice(part);
    }
    out
}

impl CopyManifest {
    /// The last time the app is known to have had this state: `at` alone may be long before the copy.
    pub(crate) fn known_at(&self) -> u64 {
        self.confirmed_at.map_or(self.at, |at| at.max(self.at))
    }

    /// The copy's file name. The part no one without the cluster key can guess covers all that
    /// tells two copies apart, the node too: two nodes seal one state into different files.
    pub fn name(&self, cluster_key: &[u8; 32]) -> eyre::Result<String> {
        let mac = tag(
            &tag(cluster_key, COPY_ID_LABEL),
            joined(&[
                &self.format.to_be_bytes(),
                &self.node.to_be_bytes(),
                &self.context()?,
                &self.digest.to_bytes(),
            ]),
        );
        let id = format!("{}-{}", self.last.index, hex::encode(&mac[..16]));
        Ok(file_name(self.last.index, self.of.group, &id))
    }

    /// What every frame of the copy is bound to.
    fn context(&self) -> eyre::Result<Vec<u8>> {
        Ok(joined(&[
            b"copy",
            self.of.app.as_bytes(),
            self.of.founding.as_bytes(),
            &self.of.group.to_be_bytes(),
            &calimero_cbor::to_vec(&self.last)?,
        ]))
    }

    /// What it says as the manifest of the backup `name`.
    pub(super) fn of_backup(self, name: &str) -> Manifest {
        Manifest {
            format: self.format,
            merod: self.merod,
            release: self.release,
            app: self.of.app,
            group: self.of.group,
            index: self.last.index,
            snapshot_id: parse_name(name).map_or_else(String::new, |(.., id)| id.to_owned()),
            sha256: self.sha256,
            written_at: self.at,
            node: self.node,
        }
    }

    fn seal(&self, cluster_key: &[u8; 32], name: &str) -> eyre::Result<Vec<u8>> {
        seal(cluster_key, &self.of.app, name, self)
    }
}

/// The full copy's manifest sealed as `bytes` for the backup `name` of `app`; `None` when it is of
/// a snapshot file. Refused when a newer release than `own` wrote it, if that is given.
pub(super) fn open_manifest(
    cluster_key: &[u8; 32],
    app: &str,
    name: &str,
    bytes: &[u8],
    own: Option<&str>,
) -> Result<Option<CopyManifest>, BackupError> {
    let file = format!("{app}/{name}");
    let plain = open_plain(cluster_key, app, name, bytes, COPY_FORMAT)?;
    let head: super::ManifestHead = serde_json::from_slice(&plain).map_err(|e| bad(&file, e))?;
    if head.format != COPY_FORMAT {
        return Ok(None);
    }
    // Before the rest: a newer release's may not read here.
    if let Some(own) = own {
        check_release(&file, &head.merod, own)?;
    }
    let manifest: CopyManifest = serde_json::from_slice(&plain).map_err(|e| bad(&file, e))?;
    known(&manifest.needed_to_read).map_err(|e| bad(&file, e))?;
    let named = manifest.name(cluster_key).map_err(|e| bad(&file, e))?;
    if manifest.of.app != app || named != name {
        return Err(not_the_one(&file));
    }
    Ok(Some(manifest))
}

/// `what` sealed as the manifest `name` of `app`.
fn seal(
    cluster_key: &[u8; 32],
    app: &str,
    name: &str,
    what: &impl Serialize,
) -> eyre::Result<Vec<u8>> {
    let plain = serde_json::to_vec(what)?;
    let mut out = MANIFEST_MAGIC.to_vec();
    out.extend(super::manifest_sealer(cluster_key).seal(&manifest_aad(app, name), &plain)?);
    Ok(out)
}

/// Write a full copy into `dir`: `rows` puts them, and `manifest` says whose they are and what
/// they should sum to. Its file's hash, size and count are filled in here. Answers its name. The
/// copy is read back before it gets that name, and nothing is left behind when it is not good. One
/// already there stays: a crash between a new file and its manifest would ruin it.
pub fn write(
    dir: &Path,
    cluster_key: &[u8; 32],
    manifest: CopyManifest,
    rows: impl FnOnce(&mut CopyWriter<BufWriter<SteadyFile>>) -> eyre::Result<()>,
) -> eyre::Result<String> {
    write_new(dir, cluster_key, manifest, rows).map(|(name, _)| name)
}

/// [`write()`], and whether it wrote one: none when one that opens is there already.
pub(crate) fn write_new(
    dir: &Path,
    cluster_key: &[u8; 32],
    mut manifest: CopyManifest,
    rows: impl FnOnce(&mut CopyWriter<BufWriter<SteadyFile>>) -> eyre::Result<()>,
) -> eyre::Result<(String, bool)> {
    let app_dir = dir.join(&manifest.of.app);
    std::fs::create_dir_all(&app_dir)?;
    let name = manifest.name(cluster_key)?;
    let own = &manifest.merod;
    let there = Copy::find(dir, cluster_key, &manifest.of.app, &name, own);
    if there.is_ok_and(|copy| copy.rows(cluster_key, |_, _| Ok(())).is_ok()) {
        return Ok((name, false));
    }
    let secret = if manifest.of.app == SYSTEM {
        crate::system::holds_secret_values
    } else {
        is_secrets_key
    };
    let tmp = app_dir.join(format!(".{name}.tmp"));
    let named = format!("{name}{MANIFEST_SUFFIX}");
    let mut renamed = false;
    let written = (|| {
        let out = BufWriter::new(SteadyFile::create(&tmp)?);
        let mut out = CopyWriter::new(out, cluster_key, &manifest.context()?, secret)?;
        rows(&mut out)?;
        let (out, wrote) = out.finish()?;
        out.into_inner()?.sync_all()?;
        eyre::ensure!(
            wrote.digest == manifest.digest,
            "the rows written are not the state they are said to be"
        );
        (manifest.state_rows, manifest.state_bytes) = (wrote.count, wrote.bytes);
        manifest.file_bytes = tmp.metadata()?.len();
        manifest.sha256 = file_sha256(&tmp)?;
        let read = read_rows(&tmp, cluster_key, &manifest, |_, _| Ok(()))?;
        eyre::ensure!(read == wrote, "a copy does not read back as it was written");
        let sealed = manifest.seal(cluster_key, &name)?;
        eyre::ensure!(
            sealed.len() as u64 <= MAX_MANIFEST_BYTES,
            "a copy's manifest is too large"
        );
        // Aside first: it says whose the copy is if a crash leaves that without its manifest.
        put_aside(&app_dir, &named, &sealed, None)?;
        sync_dir(&app_dir)?;
        std::fs::rename(&tmp, app_dir.join(&name))?;
        renamed = true;
        sync_dir(&app_dir)?;
        crate::node::pieces::step(&app_dir, Step::Renamed)?;
        // Last: a manifest names a file already there.
        std::fs::rename(aside(&app_dir, &named), app_dir.join(&named))?;
        sync_dir(&app_dir)
    })();
    match &written {
        Err(e) if e.is::<Crashed>() => {}
        Err(_) if renamed => drop(remove_unfinished(&app_dir, &name)),
        // One of that name there is of an earlier write.
        Err(_) => {
            let _gone = std::fs::remove_file(tmp);
            let _gone = std::fs::remove_file(aside(&app_dir, &named));
        }
        Ok(()) => {}
    }
    written.map(|()| (name, true))
}

fn read_rows(
    path: &Path,
    cluster_key: &[u8; 32],
    manifest: &CopyManifest,
    each: impl FnMut(&[u8], Vec<u8>) -> eyre::Result<()>,
) -> eyre::Result<Rows> {
    let from = BufReader::new(open_file(path)?);
    let context = manifest.context()?;
    read_copy(from, cluster_key, &context, manifest.state_bytes, each)
}

/// A full copy in a backup directory: its manifest opened, and the file is the one it names.
#[derive(Clone, Debug)]
pub struct Copy {
    pub path: PathBuf,
    pub name: String,
    pub manifest: CopyManifest,
}

impl Copy {
    /// What the backup `name` of `app` in `dir` says of itself, without a look at its rows; `None`
    /// when it is a snapshot file, no copy of this format.
    pub fn look(
        dir: &Path,
        cluster_key: &[u8; 32],
        app: &str,
        name: &str,
        own: &str,
    ) -> Result<Option<CopyManifest>, BackupError> {
        Self::look_at(
            &manifest_path(&dir.join(app), name),
            cluster_key,
            app,
            name,
            own,
        )
    }

    /// [`Self::look`], its manifest read at `path`.
    fn look_at(
        path: &Path,
        cluster_key: &[u8; 32],
        app: &str,
        name: &str,
        own: &str,
    ) -> Result<Option<CopyManifest>, BackupError> {
        let file = format!("{app}/{name}");
        let read = read_at_most(path, MAX_MANIFEST_BYTES);
        let bytes = match read {
            Ok(Some(bytes)) => bytes,
            Ok(None) => return Err(bad(&file, "its manifest is too large")),
            Err(e) => return Err(bad(&file, format_args!("its manifest does not read: {e}"))),
        };
        open_manifest(cluster_key, app, name, &bytes, Some(own))
    }

    /// The copy `name` of `app` in `dir`, for a node that runs `own`.
    pub fn find(
        dir: &Path,
        cluster_key: &[u8; 32],
        app: &str,
        name: &str,
        own: &str,
    ) -> Result<Self, BackupError> {
        Self::find_with(dir, cluster_key, app, name, own, open_file)
    }

    /// [`Self::find`], its file read through what `open` gives.
    pub(super) fn find_with<R: Read>(
        dir: &Path,
        cluster_key: &[u8; 32],
        app: &str,
        name: &str,
        own: &str,
        open: impl FnOnce(&Path) -> std::io::Result<R>,
    ) -> Result<Self, BackupError> {
        let (app_dir, file) = (dir.join(app), format!("{app}/{name}"));
        let looked = Self::look(dir, cluster_key, app, name, own)?;
        let manifest =
            looked.ok_or_else(|| bad(&file, "it is a snapshot file, not a full copy"))?;
        let path = app_dir.join(name);
        if !path.is_file() {
            return Err(BackupError::NotFound(format!("of {app} named {name}")));
        }
        // Before its hash: a file of another size is not read.
        let bytes = path.metadata().map_err(|e| bad(&file, e))?.len();
        if bytes != manifest.file_bytes {
            return Err(not_the_one(&file));
        }
        let read = open(&path).map_err(|e| bad(&file, e))?;
        if sha256_of(read).map_err(|e| bad(&file, e))? != manifest.sha256 {
            return Err(not_the_one(&file));
        }
        Ok(Self {
            path,
            name: name.to_owned(),
            manifest,
        })
    }

    /// The copy that the backup `found` is.
    pub(crate) fn of_backup(
        cluster_key: &[u8; 32],
        found: &super::Found,
    ) -> Result<Self, BackupError> {
        let (app, name) = (&found.subject, &found.name);
        let at = manifest_path(found.path.parent().unwrap_or(&found.path), name);
        // The caller judges which release wrote it.
        let own = found.manifest.as_ref().map_or("", |m| m.merod.as_str());
        let manifest = Self::look_at(&at, cluster_key, app, name, own)?;
        let file = format!("{app}/{name}");
        Ok(Self {
            path: found.path.clone(),
            name: name.clone(),
            manifest: manifest.ok_or_else(|| not_the_one(&file))?,
        })
    }

    /// Reads the copy to its end, `each` row.
    pub fn rows(
        &self,
        cluster_key: &[u8; 32],
        each: impl FnMut(&[u8], Vec<u8>) -> eyre::Result<()>,
    ) -> eyre::Result<Rows> {
        let read = read_rows(&self.path, cluster_key, &self.manifest, each)?;
        let m = &self.manifest;
        eyre::ensure!(
            (read.digest, read.count, read.bytes) == (m.digest, m.state_rows, m.state_bytes),
            not_the_one(&format!("{}/{}", m.of.app, self.name))
        );
        Ok(read)
    }

    /// Keeps `proof` beside the copy, for as long as the copy: the pieces that proved it go sooner.
    pub fn put_proof(&self, cluster_key: &[u8; 32], proof: &Proof) -> eyre::Result<()> {
        let name = format!("{}{PROOF_SUFFIX}", self.name);
        let proof = ProofFile {
            format: PROOF_FORMAT,
            needed_to_read: Vec::new(),
            proof: proof.clone(),
        };
        let sealed = seal(cluster_key, &self.manifest.of.app, &name, &proof)?;
        let dir = self.path.parent().unwrap_or(&self.path);
        put_file(dir, &name, &sealed)
    }

    /// The proof beside the copy, `None` when it has none. It says who agreed on which state: the
    /// caller judges whether that proves this one.
    pub fn proof(&self, cluster_key: &[u8; 32]) -> Result<Option<Proof>, BackupError> {
        let dir = self.path.parent().unwrap_or(&self.path);
        proof_of(dir, cluster_key, &self.manifest.of.app, &self.name)
    }

    /// Starts `replay` from this copy, read from `from`.
    pub fn load_into<M: calimero_log::Machine>(
        &self,
        replay: &mut calimero_log::Replay<M>,
        cluster_key: &[u8; 32],
        from: impl Read + Seek,
    ) -> Result<(), calimero_log::ReplayError> {
        let (m, context) = (&self.manifest, self.manifest.context()?);
        replay.load_copy(from, cluster_key, &context, m.state_bytes, m.last, m.digest)
    }
}

/// The proof beside the copy `name` of `app` in `app_dir`.
pub(crate) fn proof_of(
    app_dir: &Path,
    cluster_key: &[u8; 32],
    app: &str,
    name: &str,
) -> Result<Option<Proof>, BackupError> {
    let name = format!("{name}{PROOF_SUFFIX}");
    let file = format!("{app}/{name}");
    let bytes = match read_at_most(&app_dir.join(&name), MAX_MANIFEST_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return Err(bad(&file, "it is too large")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(bad(&file, e)),
    };
    let plain = super::open_sealed(cluster_key, app, &name, &bytes)?;
    // First: another format's proof may not read here.
    let head: ProofHead = serde_json::from_slice(&plain).map_err(|e| bad(&file, e))?;
    known(&head.needed_to_read).map_err(|e| bad(&file, e))?;
    if head.format != PROOF_FORMAT {
        let why = format_args!("its format {} is not one this release reads", head.format);
        return Err(bad(&file, why));
    }
    let ProofFile { proof, .. } = serde_json::from_slice(&plain).map_err(|e| bad(&file, e))?;
    if !proof.names_voters() {
        return Err(bad(&file, "it names no voters"));
    }
    Ok(Some(proof))
}

/// The names of the files in `app_dir` that may be backups, of any format, in the order of their
/// index.
pub fn names(app_dir: &Path) -> std::io::Result<Vec<String>> {
    let names = super::backup_names(app_dir)?;
    Ok((names.into_iter())
        .filter(|n| parse_name(n).is_some())
        .collect())
}

/// Removes the copy `name`, then what says whose it is.
fn remove_unfinished(app_dir: &Path, name: &str) -> eyre::Result<()> {
    std::fs::remove_file(app_dir.join(name))?;
    sync_dir(app_dir)?;
    super::uploads::remove(&aside(app_dir, &format!("{name}{MANIFEST_SUFFIX}")))?;
    super::uploads::remove(&manifest_path(app_dir, name))?;
    Ok(())
}

/// Deletes the copies of `app` that `node` wrote and a crash left without their manifest, which lies
/// aside then. For the start of a node that runs `own`: none is being written. One with a proof had
/// its manifest and lost it, and stays. Answers how many went.
pub(crate) fn drop_unfinished(
    dir: &Path,
    cluster_key: &[u8; 32],
    app: &str,
    node: NodeId,
    own: &str,
) -> eyre::Result<usize> {
    let app_dir = dir.join(app);
    let mut gone = 0;
    for name in names(&app_dir)? {
        let proof = app_dir.join(format!("{name}{PROOF_SUFFIX}"));
        if manifest_path(&app_dir, &name).try_exists()? || proof.try_exists()? {
            continue;
        }
        let aside = aside(&app_dir, &format!("{name}{MANIFEST_SUFFIX}"));
        let said = Copy::look_at(&aside, cluster_key, app, &name, own);
        if !matches!(said, Ok(Some(m)) if m.node == node) {
            continue;
        }
        remove_unfinished(&app_dir, &name)?;
        gone += 1;
    }
    Ok(gone)
}

/// Keeps `json` as the proof file of the copy `name` in `dir`, as a later release may write it.
#[cfg(test)]
pub(crate) fn write_proof_file(dir: &Path, key: &[u8; 32], name: &str, json: &serde_json::Value) {
    let file = format!("{name}{PROOF_SUFFIX}");
    let sealed = seal(key, "app", &file, json).unwrap();
    std::fs::write(dir.join("app").join(&file), sealed).unwrap();
}

/// Writes node 1's copy, in `dir`, of a state of one row at `last`.
#[cfg(test)]
pub(crate) fn write_one(
    dir: &Path,
    key: &[u8; 32],
    of: History,
    last: LogId,
    (k, v): (&[u8], &[u8]),
) -> String {
    let manifest = CopyManifest {
        format: COPY_FORMAT,
        merod: crate::RELEASE_VERSION.to_owned(),
        release: String::new(),
        node: 1,
        of,
        last,
        digest: StateDigest::of_row(k, v),
        digest_version: calimero_log::DIGEST_VERSION,
        state_bytes: 0,
        state_rows: 0,
        at: 1,
        guessed: false,
        confirmed_at: None,
        file_bytes: 0,
        sha256: String::new(),
        needed_to_read: Vec::new(),
    };
    write(dir, key, manifest, |out| out.row(k, v)).unwrap()
}

/// Seals the manifest of the copy `name` in `dir` anew, for the file as it is now, after `edit`.
#[cfg(test)]
pub(crate) fn reseal(dir: &Path, key: &[u8; 32], name: &str, edit: impl FnOnce(&mut CopyManifest)) {
    let looked = Copy::look(dir, key, "app", name, "99.0.0").unwrap();
    let mut m = looked.unwrap();
    let file = dir.join("app").join(name);
    m.file_bytes = file.metadata().unwrap().len();
    m.sha256 = file_sha256(&file).unwrap();
    edit(&mut m);
    let at = manifest_path(&dir.join("app"), name);
    std::fs::write(at, m.seal(key, name).unwrap()).unwrap();
}

#[cfg(test)]
pub(crate) mod tests {
    use calimero_log::machine::replay::REPLAY_MEMORY;
    use calimero_log::sealed_file::{Frame, FrameSource};
    use calimero_log::testing::entry;
    use calimero_log::{hidden_state_row, DigestAt, Replay, DIGEST_VERSION};

    use super::*;
    use crate::app::{rows as app_rows, AppMachine};

    const KEY: [u8; 32] = [8; 32];

    type Row = (Vec<u8>, Vec<u8>);

    fn state() -> Vec<Row> {
        (0..3_000_u32)
            .map(|n| (n.to_be_bytes().to_vec(), vec![7; 900]))
            .collect()
    }

    pub(crate) fn manifest(rows: &[Row]) -> CopyManifest {
        let each = |d: StateDigest, (k, v): &Row| d.plus(StateDigest::of_row(k, v));
        CopyManifest {
            format: COPY_FORMAT,
            merod: "1.0.0".into(),
            release: "test".into(),
            node: 1,
            of: History {
                app: "app".into(),
                group: 5,
                founding: "f0".into(),
            },
            last: entry(2, 42, None).log_id,
            digest: rows.iter().fold(StateDigest::default(), each),
            digest_version: DIGEST_VERSION,
            state_bytes: 0,
            state_rows: 0,
            at: 9,
            guessed: true,
            confirmed_at: Some(8),
            file_bytes: 0,
            sha256: String::new(),
            needed_to_read: Vec::new(),
        }
    }

    fn write_rows(dir: &Path, m: CopyManifest, rows: &[Row]) -> eyre::Result<String> {
        write(dir, &KEY, m, |out| {
            rows.iter().try_for_each(|(k, v)| out.row(k, v))
        })
    }

    fn files(dir: &Path) -> Vec<String> {
        let all = std::fs::read_dir(dir.join("app")).unwrap();
        let mut names: Vec<_> = all
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    fn refused(r: Result<Copy, BackupError>, why: &str) {
        let e = r.unwrap_err();
        assert!(e.to_string().contains(why), "{e}");
        assert_eq!(e.code(), "BAD_BACKUP");
    }

    /// The system state's secret values are never compressed with what others wrote beside them.
    #[test]
    fn a_copy_of_the_system_state_keeps_its_secret_rows_apart() {
        let dir = tempfile::tempdir().unwrap();
        let size = |table: &str| {
            use calimero_collections::encoding::key::{encode, KeyPart};
            let key = encode(&[KeyPart::Str(table.to_owned())]);
            let rows = [(key, vec![7; 40_000])];
            let mut manifest = manifest(&rows);
            manifest.of.app = SYSTEM.to_owned();
            let name = write_rows(dir.path(), manifest, &rows).unwrap();
            dir.path().join(SYSTEM).join(name).metadata().unwrap().len()
        };
        assert!(size("accounts") < 5_000);
        assert!(size("operator_secrets") > 40_000);
    }

    #[test]
    fn a_copy_of_the_system_state_whose_frames_do_not_open_is_not_good_and_written_again() {
        let (dir, rows) = (tempfile::tempdir().unwrap(), state());
        let mut manifest = manifest(&rows);
        manifest.of.app = SYSTEM.to_owned();
        let name = write_rows(dir.path(), manifest.clone(), &rows).unwrap();
        let app_dir = dir.path().join(SYSTEM);
        let opens = || super::super::opens_whole(&app_dir, &KEY, SYSTEM, &name, false);
        assert!(opens().unwrap().is_some());

        let file = app_dir.join(&name);
        let mut bytes = std::fs::read(&file).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        std::fs::write(&file, bytes).unwrap();
        let mut m = (Copy::look(dir.path(), &KEY, SYSTEM, &name, "1.0.0").unwrap()).unwrap();
        m.sha256 = file_sha256(&file).unwrap();
        std::fs::write(manifest_path(&app_dir, &name), m.seal(&KEY, &name).unwrap()).unwrap();
        assert!(opens().is_err());

        assert_eq!(write_rows(dir.path(), manifest, &rows).unwrap(), name);
        assert!(opens().unwrap().is_some());
    }

    /// Beside rows whose content others chose, as an app's idempotency records and tables are.
    #[test]
    fn an_app_s_own_secrets_are_alone_in_a_frame_that_is_not_compressed() {
        let dir = tempfile::tempdir().unwrap();
        let hidden = |tag, len| hidden_state_row(&KEY, 5, tag, b"all", &vec![7; len]);
        let mut rows = vec![hidden(app_rows::CIDEM, 9)];
        rows.push(hidden(app_rows::CSECRET, 40_000));
        rows.push(hidden(app_rows::TABLES, 9));
        let m = manifest(&rows);
        let name = write_rows(dir.path(), m.clone(), &rows).unwrap();
        let file = std::fs::File::open(dir.path().join("app").join(name)).unwrap();
        let mut from = FrameSource::open(file, &KEY, COPY_FORMAT, 4 << 20).unwrap();
        let mut frames = Vec::new();
        loop {
            let at = from.at().offset;
            let Frame::Of(_, plain) = from.next(&m.context().unwrap()).unwrap() else {
                break;
            };
            let holds = |key: &[u8]| plain.windows(key.len()).any(|w| w == key);
            let tags = Vec::from_iter(rows.iter().filter(|r| holds(&r.0)).map(|r| r.0[0]));
            frames.push((tags, (from.at().offset - at) / 1_024));
        }
        let tags = Vec::from_iter(frames.iter().map(|(tags, _)| &tags[..]));
        let alone = [app_rows::CIDEM, app_rows::CSECRET, app_rows::TABLES].map(|t| [t]);
        assert_eq!(tags, alone);
        // It would take three steps at most if it were.
        let steps = [frames[0].1, frames[1].1, frames[2].1];
        assert!(
            steps[0] <= 3 && steps[1] >= 39 && steps[2] <= 3,
            "{steps:?}"
        );
    }

    #[test]
    fn a_copy_of_more_than_its_manifest_says_is_refused_as_soon_as_it_is() {
        let (dir, rows) = (tempfile::tempdir().unwrap(), state());
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        reseal(dir.path(), &KEY, &name, |m| m.state_bytes -= 1);
        let copy = Copy::find(dir.path(), &KEY, "app", &name, "1.0.0").unwrap();
        let more = |e: String| assert!(e.contains("more than it is said to"), "{e}");
        more(copy.rows(&KEY, |_, _| Ok(())).unwrap_err().to_string());

        let machine = AppMachine::new("app".into());
        let to = dir.path().join("replay");
        let mut replay = Replay::new(&to, &KEY, 5, machine, REPLAY_MEMORY).unwrap();
        let file = std::fs::File::open(&copy.path).unwrap();
        more((copy.load_into(&mut replay, &KEY, file).unwrap_err()).to_string());
    }

    #[test]
    fn a_failed_write_keeps_an_earlier_copy_and_what_says_whose_a_left_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        let app_dir = dir.path().join("app");
        let named = format!("{name}{MANIFEST_SUFFIX}");
        // Its manifest does not read, so it is written again, and that fails before its rename.
        let sealed = std::fs::read(app_dir.join(&named)).unwrap();
        std::fs::write(app_dir.join(&named), b"x").unwrap();
        std::fs::create_dir(aside(&app_dir, &named)).unwrap();
        assert!(write_rows(dir.path(), manifest(&rows), &rows).is_err());
        std::fs::remove_dir(aside(&app_dir, &named)).unwrap();
        std::fs::write(app_dir.join(&named), &sealed).unwrap();
        let found = Copy::find(dir.path(), &KEY, "app", &name, "1.0.0");
        assert!(found.is_ok(), "the earlier copy stays as it was");

        // Only the last sync failed: its manifest goes too.
        remove_unfinished(&app_dir, &name).unwrap();
        assert_eq!(files(dir.path()), [""; 0]);
        // A copy that does not go keeps what says whose it is.
        std::fs::create_dir(app_dir.join(&name)).unwrap();
        std::fs::write(aside(&app_dir, &named), &sealed).unwrap();
        assert!(remove_unfinished(&app_dir, &name).is_err());
        assert!(aside(&app_dir, &named).exists());
    }

    #[test]
    fn a_start_deletes_the_copy_this_node_did_not_finish() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let whole = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        let node = manifest(&rows).node;
        let drop = |node| drop_unfinished(dir.path(), &KEY, "app", node, "1.0.0").unwrap();
        assert_eq!(drop(node), 0, "it has its manifest");
        let app_dir = dir.path().join("app");
        let aside = aside(&app_dir, &format!("{whole}{MANIFEST_SUFFIX}"));
        std::fs::rename(manifest_path(&app_dir, &whole), &aside).unwrap();
        assert_eq!(drop(node + 1), 0, "another node's");
        let sealed = std::fs::read(&aside).unwrap();
        std::fs::remove_file(&aside).unwrap();
        assert_eq!(drop(node), 0, "nothing says whose it is");
        std::fs::write(&aside, sealed).unwrap();
        let proof = app_dir.join(format!("{whole}{PROOF_SUFFIX}"));
        std::fs::write(&proof, b"x").unwrap();
        assert_eq!(drop(node), 0, "its manifest was there and got lost");
        std::fs::remove_file(&proof).unwrap();
        assert_eq!(drop(node), 1);
        assert_eq!(files(dir.path()), [""; 0]);
    }

    #[test]
    fn a_good_copy_is_not_written_again_and_a_damaged_one_is() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        let file = dir.path().join("app").join(&name);
        let first = std::fs::read(&file).unwrap();
        let later = || CopyManifest {
            at: 10,
            ..manifest(&rows)
        };
        let at = || {
            let found = Copy::find(dir.path(), &KEY, "app", &name, "1.0.0");
            found.map(|c| c.manifest.at)
        };
        assert_eq!(write_rows(dir.path(), later(), &rows).unwrap(), name);
        assert_eq!(at().unwrap(), 9);
        assert_eq!(std::fs::read(&file).unwrap(), first);
        std::fs::write(&file, &first[1..]).unwrap();
        assert_eq!(write_rows(dir.path(), later(), &rows).unwrap(), name);
        assert_eq!(at().unwrap(), 10);
    }

    #[test]
    fn a_copy_is_found_whole_with_what_it_says_of_itself() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        assert_eq!(
            files(dir.path()),
            [name.clone(), format!("{name}.manifest")]
        );
        assert_eq!(
            names(&dir.path().join("app")).unwrap(),
            std::slice::from_ref(&name)
        );
        let copy = Copy::find(dir.path(), &KEY, "app", &name, "1.0.0").unwrap();
        let expected = CopyManifest {
            state_rows: 3_000,
            state_bytes: 3_000 * 904,
            file_bytes: copy.path.metadata().unwrap().len(),
            sha256: copy.manifest.sha256.clone(),
            ..manifest(&rows)
        };
        assert_eq!(copy.manifest, expected);
        let mut read = Vec::new();
        copy.rows(&KEY, |k, v| {
            read.push((k.to_vec(), v));
            Ok(())
        })
        .unwrap();
        assert_eq!(read, rows);

        // It says its format in the words an older release looks for.
        let sealed = std::fs::read(dir.path().join(format!("app/{name}.manifest"))).unwrap();
        let e = super::super::open_manifest(&KEY, "app", &name, &sealed).unwrap_err();
        assert!(
            matches!(&e, BackupError::UnknownFormat { format: 2, merod, .. } if merod == "1.0.0"),
            "{e}"
        );
    }

    #[test]
    fn a_name_is_its_own_for_all_that_tells_two_copies_apart() {
        let base = manifest(&state());
        let name = |m: &CopyManifest| m.name(&KEY).unwrap();
        let mut others = vec![base.name(&[9; 32]).unwrap()];
        let mut with = |edit: fn(&mut CopyManifest)| {
            let mut m = base.clone();
            edit(&mut m);
            others.push(name(&m));
        };
        with(|m| m.node = 2);
        with(|m| m.of.app = "ap".into());
        with(|m| m.of.group = 6);
        with(|m| m.of.founding = "f1".into());
        with(|m| m.last = entry(3, 42, None).log_id);
        with(|m| m.last = entry(2, 43, None).log_id);
        with(|m| m.digest = StateDigest::default());
        with(|m| m.format = 3);
        // The same letters, split otherwise between two fields.
        with(|m| (m.of.app, m.of.founding) = ("appf".into(), "0".into()));
        others.push(name(&base));
        let all: std::collections::BTreeSet<_> = others.iter().collect();
        assert_eq!(all.len(), others.len());
        assert_eq!(
            parse_name(&name(&base)).map(|(i, g, _)| (i, g)),
            Some((42, 5))
        );
    }

    #[test]
    fn rows_that_are_not_the_state_leave_nothing_behind() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let e = write_rows(dir.path(), manifest(&rows), &rows[1..]).unwrap_err();
        assert!(e.to_string().contains("not the state"), "{e}");
        let failing = write(dir.path(), &KEY, manifest(&rows), |out| {
            out.row(b"k", b"v")?;
            eyre::bail!("the disk")
        });
        assert_eq!(failing.unwrap_err().to_string(), "the disk");
        assert_eq!(files(dir.path()), Vec::<String>::new());

        // The disk changes a byte written before: found when the copy is read back. Of rows that do
        // not compress, or none would be on the disk yet.
        let rows: Vec<Row> = (0..20_000_u32)
            .map(|n| {
                (
                    n.to_be_bytes().to_vec(),
                    calimero_identity::random::<64>().to_vec(),
                )
            })
            .collect();
        let name = manifest(&rows).name(&KEY).unwrap();
        let tmp = dir.path().join(format!("app/.{name}.tmp"));
        let changed = write(dir.path(), &KEY, manifest(&rows), |out| {
            rows.iter().try_for_each(|(k, v)| out.row(k, v))?;
            let mut file = std::fs::File::options().write(true).open(&tmp)?;
            file.seek(std::io::SeekFrom::Start(5_000))?;
            Ok(std::io::Write::write_all(&mut file, b"other")?)
        });
        assert!(changed.is_err());
        assert_eq!(files(dir.path()), Vec::<String>::new());

        // Its manifest is not written, as on a full disk, or does not get its name.
        for blocked in [
            format!("app/.{name}.manifest.tmp"),
            format!("app/{name}.manifest"),
        ] {
            let blocked = dir.path().join(blocked);
            std::fs::create_dir(&blocked).unwrap();
            assert!(write_rows(dir.path(), manifest(&rows), &rows).is_err());
            std::fs::remove_dir(&blocked).unwrap();
            assert_eq!(files(dir.path()), Vec::<String>::new());
        }
    }

    #[test]
    fn a_copy_that_is_not_the_one_named_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        let find =
            |key: &[u8; 32], app: &str, name: &str| Copy::find(dir.path(), key, app, name, "1.0.0");
        let at = |n: &str| dir.path().join("app").join(n);
        let sealed_at = format!("{name}.manifest");
        refused(find(&[9; 32], "app", &name), "does not open");
        refused(find(&KEY, "app", "none.snap"), "does not read");

        let (file, sealed) = (
            std::fs::read(at(&name)).unwrap(),
            std::fs::read(at(&sealed_at)).unwrap(),
        );
        std::fs::write(at(&name), &file[..file.len() - 1]).unwrap();
        refused(find(&KEY, "app", &name), "not the one its manifest names");
        std::fs::remove_file(at(&name)).unwrap();
        let e = find(&KEY, "app", &name).unwrap_err();
        assert_eq!(e.code(), "BACKUP_NOT_FOUND", "{e}");
        std::fs::write(at(&name), &file).unwrap();

        // Under another name, and beside another app.
        let other = file_name(42, 5, "42-other");
        std::fs::write(at(&other), &file).unwrap();
        std::fs::write(at(&format!("{other}.manifest")), &sealed).unwrap();
        refused(find(&KEY, "app", &other), "does not open");
        let resealed = |m: &CopyManifest, name: &str| {
            std::fs::write(at(&format!("{name}.manifest")), m.seal(&KEY, name).unwrap()).unwrap();
        };
        let m = find(&KEY, "app", &name).unwrap().manifest;
        resealed(&m, &other);
        refused(find(&KEY, "app", &other), "not the one its manifest names");

        resealed(
            &CopyManifest {
                needed_to_read: vec!["customer key".into()],
                ..m.clone()
            },
            &name,
        );
        refused(
            find(&KEY, "app", &name),
            "needs a later release to read it: \"customer key\"",
        );
        resealed(
            &CopyManifest {
                format: 1,
                ..m.clone()
            },
            &name,
        );
        refused(find(&KEY, "app", &name), "not a full copy");
        resealed(
            &CopyManifest {
                format: 3,
                ..m.clone()
            },
            &name,
        );
        let e = find(&KEY, "app", &name).unwrap_err();
        assert_eq!(e.code(), "UNKNOWN_BACKUP_FORMAT", "{e}");
        resealed(
            &CopyManifest {
                merod: "1.0.1".into(),
                ..m.clone()
            },
            &name,
        );
        let e = find(&KEY, "app", &name).unwrap_err();
        assert_eq!(e.code(), "BACKUP_FROM_NEWER_RELEASE", "{e}");
        // The same file said to be of another history: its frames are bound to their own.
        let moved = CopyManifest {
            of: History {
                founding: "f1".into(),
                ..m.of.clone()
            },
            ..m.clone()
        };
        let as_moved = moved.name(&KEY).unwrap();
        std::fs::write(at(&as_moved), &file).unwrap();
        resealed(&moved, &as_moved);
        let moved = find(&KEY, "app", &as_moved).unwrap();
        assert!(moved.rows(&KEY, |_, _| Ok(())).is_err());

        // Its counts are the writer's word until its rows are read.
        resealed(&CopyManifest { state_rows: 1, ..m }, &name);
        let copy = find(&KEY, "app", &name).unwrap();
        let e = copy.rows(&KEY, |_, _| Ok(())).unwrap_err();
        assert!(e.to_string().contains("not the one"), "{e}");
    }

    #[test]
    fn a_file_of_another_size_than_the_copy_s_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        let file = dir.path().join("app").join(&name);
        let file = std::fs::File::options().write(true).open(file).unwrap();
        let whole = file.metadata().unwrap().len();
        for bytes in [whole + 1, whole - 1] {
            file.set_len(bytes).unwrap();
            let read = |_: &Path| -> std::io::Result<&[u8]> { panic!("it was read") };
            let found = Copy::find_with(dir.path(), &KEY, "app", &name, "1.0.0", read);
            refused(found, "not the one its manifest names");
        }
    }

    #[test]
    fn a_proof_is_kept_beside_its_copy_alone() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let m = manifest(&rows);
        let name = write_rows(dir.path(), m.clone(), &rows).unwrap();
        let copy = Copy::find(dir.path(), &KEY, "app", &name, "1.0.0").unwrap();
        assert_eq!(copy.proof(&KEY).unwrap(), None);
        let at = DigestAt {
            index: 42,
            digest: m.digest,
        };
        let proof = Proof {
            at,
            digest_version: DIGEST_VERSION,
            agreed: [1, 2].into(),
            voters: vec![[1, 2, 3].into()],
            decided_at: None,
        };
        copy.put_proof(&KEY, &proof).unwrap();
        assert_eq!(copy.proof(&KEY).unwrap(), Some(proof));
        assert_eq!(
            names(&dir.path().join("app")).unwrap(),
            std::slice::from_ref(&name)
        );

        let nobody = Proof {
            voters: vec![],
            ..copy.proof(&KEY).unwrap().unwrap()
        };
        copy.put_proof(&KEY, &nobody).unwrap();
        let e = copy.proof(&KEY).unwrap_err().to_string();
        assert!(e.contains("names no voters"), "{e}");

        let second = CopyManifest { node: 2, ..m };
        let other = write_rows(dir.path(), second, &rows).unwrap();
        let app_dir = dir.path().join("app");
        let of = |n: &str| app_dir.join(format!("{n}{PROOF_SUFFIX}"));
        let _bytes = std::fs::copy(of(&name), of(&other)).unwrap();
        let other = Copy::find(dir.path(), &KEY, "app", &other, "1.0.0").unwrap();
        assert!(other.proof(&KEY).is_err(), "another copy's");
    }

    /// By its name in the JSON, as a later release writes it.
    #[test]
    fn a_manifest_with_more_to_know_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        let find = || Copy::find(dir.path(), &KEY, "app", &name, "1.0.0");
        let mut json = serde_json::to_value(&find().unwrap().manifest).unwrap();
        json["neededToRead"] = serde_json::json!(["customer key"]);
        let file = manifest_path(&dir.path().join("app"), &name);
        std::fs::write(file, seal(&KEY, "app", &name, &json).unwrap()).unwrap();
        let e = find().unwrap_err().to_string();
        assert!(
            e.contains("later release to read it: \"customer key\""),
            "{e}"
        );
    }

    #[test]
    fn a_proof_of_a_later_format_or_with_more_to_know_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let rows = state();
        let name = write_rows(dir.path(), manifest(&rows), &rows).unwrap();
        let copy = Copy::find(dir.path(), &KEY, "app", &name, "1.0.0").unwrap();
        let with = |json: serde_json::Value| {
            write_proof_file(dir.path(), &KEY, &name, &json);
            copy.proof(&KEY).unwrap_err().to_string()
        };
        // Neither holds a proof this release would read.
        let e = with(serde_json::json!({ "format": 2, "proven": true }));
        assert!(e.contains("format 2 is not one"), "{e}");
        let e = with(serde_json::json!({ "format": 1, "neededToRead": ["signed"] }));
        assert!(
            e.contains("needs a later release to read it: \"signed\""),
            "{e}"
        );
    }

    /// The state in the copy that every later release has to read.
    fn kept_state() -> Vec<Row> {
        let row = |k: &[u8], v: &[u8]| (k.to_vec(), v.to_vec());
        vec![row(b"a", b"1"), row(b"b", b""), row(b"c", &[7; 300])]
    }

    fn kept_proof() -> Proof {
        Proof {
            at: DigestAt {
                index: 42,
                digest: manifest(&kept_state()).digest,
            },
            digest_version: DIGEST_VERSION,
            agreed: [1, 3].into(),
            voters: vec![[1, 2, 3].into(), [1, 3, 4].into()],
            decided_at: None,
        }
    }

    /// The three files as a node keeps them, found by the name in it: the manifest's JSON and the
    /// proof's, the name, and what the frames are bound to.
    #[test]
    fn a_copy_written_by_this_release_is_read_by_every_later_one() {
        const NAME: &str = "00000000000000000042.5.42-ab15d6afe954cf5667598de2a7917765.snap";
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("app")).unwrap();
        for (suffix, kept) in [
            ("", include_str!("copy/v2.snap.hex")),
            (MANIFEST_SUFFIX, include_str!("copy/v2.manifest.hex")),
            (PROOF_SUFFIX, include_str!("copy/v2.proof.hex")),
        ] {
            let bytes = hex::decode(kept.trim()).unwrap();
            std::fs::write(dir.path().join(format!("app/{NAME}{suffix}")), bytes).unwrap();
        }
        let copy = Copy::find(dir.path(), &KEY, "app", NAME, "1.0.0").unwrap();
        let expected = CopyManifest {
            state_rows: 3,
            state_bytes: 304,
            file_bytes: copy.path.metadata().unwrap().len(),
            sha256: copy.manifest.sha256.clone(),
            ..manifest(&kept_state())
        };
        assert_eq!(copy.manifest, expected);
        assert_eq!(copy.proof(&KEY).unwrap(), Some(kept_proof()));
        let mut rows = Vec::new();
        copy.rows(&KEY, |k, v| {
            rows.push((k.to_vec(), v));
            Ok(())
        })
        .unwrap();
        assert_eq!(rows, kept_state());

        // And this release writes the same words.
        let opened = |of: &str| {
            let sealed = std::fs::read(dir.path().join(format!("app/{of}"))).unwrap();
            let plain = super::super::open_sealed(&KEY, "app", of, &sealed).unwrap();
            String::from_utf8(plain).unwrap()
        };
        let p = format!("{NAME}{PROOF_SUFFIX}");
        let sealed =
            std::fs::read(dir.path().join(format!("app/{NAME}{MANIFEST_SUFFIX}"))).unwrap();
        let plain = super::super::open_sealed(&KEY, "app", NAME, &sealed).unwrap();
        assert_eq!(
            String::from_utf8(plain).unwrap(),
            serde_json::to_string(&copy.manifest).unwrap()
        );
        let kept = opened(&p);
        copy.put_proof(&KEY, &kept_proof()).unwrap();
        assert_eq!(opened(&p), kept);
        assert_eq!(copy.manifest.name(&KEY).unwrap(), NAME);
    }
}
