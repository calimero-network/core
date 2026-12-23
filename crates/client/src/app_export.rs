//! Taking an app's data out of the node: the whole app (its state and every file it holds) or one
//! file, as streams of the views' framing, each checked as it arrives.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use calimero_sealed::file::{file_id, pieces_of, ExportManifest, ExportRef, StreamRecord};
use reqwest::Method;
use ring::digest::{Context, SHA256};
use serde_json::{Map, Value};
use tokio::fs::{File, OpenOptions};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;

use super::files::{hex32, names_requested_file, write_plaintext};
use super::{route, Client, Error, ExportedFile, Passkey, Result};
use crate::transport::{confirmation, Request};
use crate::view_stream::{open, pump};

/// Where a whole-app export puts the state's rows, under the directory it is given.
pub const STATE_FILE: &str = "state.rows";
/// The directory of a whole-app export that holds each file, named by its id.
pub const REFS_DIR: &str = "refs";
/// The manifest, written last: its presence says every file was checked.
pub const MANIFEST_FILE: &str = "manifest.json";
const MANIFEST_TMP: &str = ".manifest.json.tmp"; // where the manifest is written before it takes its name

/// An export was asked to write into a directory that already holds something; it is the source
/// of the [`crate::Error::Transport`] such a call answers.
#[derive(Debug, thiserror::Error)]
#[error("{} is not empty; export into an empty directory", .0.display())]
pub struct DirNotEmpty(pub PathBuf);

/// The manifest's state and files, each named by its segment list, sent in the order they list.
fn check_manifest(record: &StreamRecord, manifest: &ExportManifest) -> eyre::Result<()> {
    let parts: Vec<&ExportRef> = std::iter::once(&manifest.state)
        .chain(&manifest.refs)
        .collect();
    let mut expected = Vec::new();
    for part in &parts {
        let segments = (part.segments.iter())
            .map(|h| hex32(h, "segment hash"))
            .collect::<eyre::Result<Vec<_>>>()?;
        hex32(&part.sha256, "sha256")?;
        if hex32(&part.id, "file id")? != file_id(&segments) {
            eyre::bail!("the node named a file that is not its segments");
        }
        expected.extend(pieces_of(part.size, &part.segments, None)?);
    }
    let size: u64 = parts.iter().map(|p| p.size).sum();
    if manifest.complete != manifest.missing.is_empty() {
        eyre::bail!("the node's manifest says it is complete when it lists what it left out");
    }
    if record.pieces != expected || record.size != size {
        eyre::bail!("the export's pieces are not the files its manifest lists");
    }
    Ok(())
}

/// The manifest names the app that was asked for: by its id, or by the SHA-256 of it that the node
/// also accepts for an app.
fn check_app(asked: &str, manifest: &ExportManifest) -> eyre::Result<()> {
    let hashed = hex::encode(calimero_identity::sha256(manifest.app.as_bytes()));
    if asked == manifest.app || asked.eq_ignore_ascii_case(&hashed) {
        return Ok(());
    }
    eyre::bail!(
        "the node exported app {}, not the one asked for ({asked})",
        manifest.app
    )
}

/// Writes `manifest` as `dir`'s `manifest.json` through a file renamed into place, so a crash
/// leaves no truncated marker.
async fn write_manifest(dir: &Path, manifest: &ExportManifest) -> eyre::Result<()> {
    let json = serde_json::to_vec_pretty(manifest)?;
    let tmp = dir.join(MANIFEST_TMP);
    let written = async {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp)
            .await?;
        file.write_all(&json).await?;
        file.sync_all().await?;
        tokio::fs::rename(&tmp, dir.join(MANIFEST_FILE)).await
    }
    .await;
    if written.is_err() {
        let _gone = tokio::fs::remove_file(&tmp).await;
    }
    Ok(written?)
}

/// A file being written and what it must hash to.
struct Open {
    file: File,
    left: u64,
    hash: Context,
    want: [u8; 32],
}

/// Cuts the export's bytes into the files its manifest lists, in order, checking each one's SHA-256.
struct Splitter {
    parts: VecDeque<(PathBuf, u64, [u8; 32])>,
    open: Option<Open>,
}

impl Splitter {
    async fn new(dir: &Path, manifest: &ExportManifest) -> eyre::Result<Self> {
        tokio::fs::create_dir_all(dir.join(REFS_DIR)).await?;
        let mut parts = VecDeque::from([(
            dir.join(STATE_FILE),
            manifest.state.size,
            hex32(&manifest.state.sha256, "sha256")?,
        )]);
        for r in &manifest.refs {
            let path = dir.join(REFS_DIR).join(&r.id);
            parts.push_back((path, r.size, hex32(&r.sha256, "sha256")?));
        }
        Ok(Self { parts, open: None })
    }

    async fn write(&mut self, mut data: &[u8]) -> eyre::Result<()> {
        loop {
            if self.open.is_none() {
                let Some((path, size, want)) = self.parts.pop_front() else {
                    if data.is_empty() {
                        return Ok(());
                    }
                    eyre::bail!("the export went on past its files");
                };
                let file = File::create(path).await?;
                self.open = Some(Open {
                    file,
                    left: size,
                    hash: Context::new(&SHA256),
                    want,
                });
            }
            let open = self.open.as_mut().expect("opened above");
            let n = usize::try_from(open.left)
                .unwrap_or(usize::MAX)
                .min(data.len());
            open.file.write_all(&data[..n]).await?;
            open.hash.update(&data[..n]);
            open.left -= n as u64;
            data = &data[n..];
            if open.left > 0 {
                return Ok(());
            }
            let open = self.open.take().expect("opened above");
            if open.hash.finish().as_ref() != open.want {
                eyre::bail!("a file of the export is not the SHA-256 its manifest lists");
            }
            open.file.sync_all().await?;
        }
    }

    fn done(&self) -> bool {
        self.open.is_none() && self.parts.is_empty()
    }
}

impl Client {
    /// Writes file `reference` (64 hex characters) of component app `app` to `out`, checking its segments against their hashes, the segment list against `reference` and the bytes against the trailer.
    /// Until this returns `Ok`, `out` holds authentic bytes that may be a prefix of the file.
    ///
    /// # Errors
    /// The node's refusal (`401`, `404`, `429 TOO_MANY_EXPORTS`, `503 BUSY`, ...), an answer that does not check out or ends early,
    /// or a failed write to `out`.
    pub async fn export_ref<W>(
        &self,
        app: &str,
        reference: &str,
        out: &mut W,
    ) -> Result<ExportedFile>
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        self.export_ref_with(app, reference, out, None).await
    }

    /// [`Self::export_ref`], sending `body`.
    pub(crate) async fn export_ref_with<W>(
        &self,
        app: &str,
        reference: &str,
        out: &mut W,
        body: Option<Map<String, Value>>,
    ) -> Result<ExportedFile>
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        let path = format!(
            "apps/{}/export/{}",
            route::segment(app),
            route::segment(reference)
        );
        let mut req = Request::new(Method::POST, path);
        if let Some(body) = body {
            req = req.json(Value::Object(body));
        }
        let resp = open(self.transport(), req).await?;
        let (size, sha256) = pump(
            resp,
            async |record| Ok(check_ref(record, reference)?),
            async |bytes| write_plaintext(out, bytes).await,
        )
        .await?;
        Ok(ExportedFile { size, sha256 })
    }

    /// Writes component app `app` under `dir`, which must be empty: `state.rows`, `refs/<id>` for each file and `manifest.json` last, each file checked against the manifest; only the owner or an admin exports it, `passkey` answering the step-up.
    /// A directory with a `manifest.json` has every file it lists, authentic; the manifest's `complete` says whether it lists all the app holds.
    ///
    /// # Errors
    /// [`DirNotEmpty`], the node's refusal (`401`, `403`, `404`, `412`, `429 TOO_MANY_EXPORTS`, `503 BUSY`, ...),
    /// an answer that does not check out or ends early, or a failed write.
    pub async fn export_app(
        &self,
        app: &str,
        dir: &Path,
        mut passkey: Option<&mut dyn Passkey>,
    ) -> Result<ExportManifest> {
        self.export_app_with(app, dir, Map::new(), async |e| match &mut passkey {
            Some(pk) if e.code() == Some("CONFIRM_REQUIRED") => {
                let confirm = confirmation(e.details().unwrap_or(&Value::Null), &mut **pk)?;
                Ok(Some(("confirm", confirm)))
            }
            _ => Ok(None),
        })
        .await
    }

    /// [`Self::export_app`], sending `body`; `answer` gives the field and value that answer a
    /// refusal, which the request is then sent again with, once.
    pub(crate) async fn export_app_with(
        &self,
        app: &str,
        dir: &Path,
        mut body: Map<String, Value>,
        mut answer: impl AsyncFnMut(&Error) -> Result<Option<(&'static str, Value)>>,
    ) -> Result<ExportManifest> {
        if std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some()) {
            return Err(eyre::Report::new(DirNotEmpty(dir.to_path_buf())).into());
        }
        let path = format!("apps/{}/export", route::segment(app));
        let req = Request::new(Method::POST, path);
        let first = req.clone().json(Value::Object(body.clone()));
        let split: Mutex<Option<(Splitter, ExportManifest)>> = Mutex::new(None);
        let mut on_record = async |record: &StreamRecord| {
            let manifest = (record.manifest.clone())
                .ok_or_else(|| eyre::eyre!("the node answered no manifest"))?;
            check_app(app, &manifest)?;
            check_manifest(record, &manifest)?;
            *split.lock().await = Some((Splitter::new(dir, &manifest).await?, manifest));
            Ok(())
        };
        let mut on_bytes = async |bytes: &[u8]| match &mut *split.lock().await {
            Some((splitter, _)) => Ok(splitter.write(bytes).await?),
            None => Ok(()),
        };
        let resp = self.transport().send(first).await?;
        if let Err(e) = pump(resp, &mut on_record, &mut on_bytes).await {
            let Some((field, value)) = answer(&e).await? else {
                return Err(e);
            };
            let _prev = body.insert(field.into(), value);
            let resp = (self.transport())
                .send(req.json(Value::Object(body)))
                .await?;
            let _proof = pump(resp, &mut on_record, &mut on_bytes).await?;
        }
        let Some((_, manifest)) = split.into_inner().filter(|(s, _)| s.done()) else {
            return Err(eyre::eyre!("the export ended before its files").into());
        };
        write_manifest(dir, &manifest).await?;
        Ok(manifest)
    }
}

/// `record` is whole segments that make up the file `reference`.
fn check_ref(record: &StreamRecord, reference: &str) -> eyre::Result<()> {
    let segments = record
        .pieces
        .iter()
        .filter(|p| p.offset == 0 && p.len == p.segment_len)
        .map(|p| hex32(&p.segment, "segment hash"))
        .collect::<eyre::Result<Vec<_>>>()?;
    if segments.len() != record.pieces.len()
        || !names_requested_file(reference, &file_id(&segments), &segments)
    {
        eyre::bail!("the node answered segments that are not the file {reference}");
    }
    Ok(())
}

#[cfg(test)]
mod tests;
