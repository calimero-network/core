//! Taking an app's data out of the node: the whole app (its state and every file it holds) or one
//! file, as streams of the views' framing, each checked as it arrives.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};

use calimero_sealed::file::{
    file_id, ExportManifest, ExportRef, StreamPiece, StreamReader, StreamRecord, SEGMENT_BYTES,
};
use futures_util::StreamExt;
use reqwest::Method;
use ring::digest::{Context, SHA256};
use serde_json::{json, Value};
use tokio::fs::File;
use tokio::io::AsyncWriteExt;

use super::files::{hex32, names_requested_file, write_plaintext};
use super::{route, Client, ExportedFile, Passkey, Result};
use crate::transport::{confirmation, Request};

/// Where a whole-app export puts the state's rows, under the directory it is given.
pub const STATE_FILE: &str = "state.rows";
/// The directory of a whole-app export that holds each file, named by its id.
pub const REFS_DIR: &str = "refs";
/// The manifest, written last: its presence says every file was checked.
pub const MANIFEST_FILE: &str = "manifest.json";

/// An export was asked to write into a directory that already holds something; it is the source
/// of the [`crate::Error::Transport`] such a call answers.
#[derive(Debug, thiserror::Error)]
#[error("{} is not empty; export into an empty directory", .0.display())]
pub struct DirNotEmpty(pub PathBuf);

/// The pieces a part of `size` bytes with `segments` is sent as.
fn pieces_of(size: u64, segments: &[String]) -> Vec<StreamPiece> {
    let segment_bytes = SEGMENT_BYTES as u64;
    (0..)
        .zip(segments)
        .map(|(k, segment): (u64, _)| {
            let len = segment_bytes.min(size.saturating_sub(k * segment_bytes));
            StreamPiece {
                segment: segment.clone(),
                segment_len: len,
                offset: 0,
                len,
            }
        })
        .filter(|_| size > 0)
        .collect()
}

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
        if part.size > 0 && segments.len() as u64 != part.size.div_ceil(SEGMENT_BYTES as u64) {
            eyre::bail!("the node listed segments that do not fit a file's size");
        }
        expected.extend(pieces_of(part.size, &part.segments));
    }
    let size: u64 = parts.iter().map(|p| p.size).sum();
    if manifest.complete != (manifest.missing.is_empty() && manifest.plain_blobs.is_empty()) {
        eyre::bail!("the node's manifest says it is complete when it lists what it left out");
    }
    if record.pieces != expected || record.size != size {
        eyre::bail!("the export's pieces are not the files its manifest lists");
    }
    Ok(())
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
    /// Writes the content of file `reference` (64 hex characters) of component app `app` to `out`:
    /// the owner and the organization's members take any file the app holds, whatever the app's
    /// code does. Whole segments are checked against their hashes as they arrive, the segment
    /// list against `reference`, and the bytes against the trailer; until this returns `Ok`,
    /// `out` holds authentic bytes that may be a prefix of the file.
    ///
    /// # Errors
    /// The node's refusal (`401`, `404`, `429 TOO_MANY_EXPORTS`, `503 BUSY`, ...), an answer that
    /// does not check out or ends early, or a failed write to `out`.
    pub async fn export_ref<W>(
        &self,
        app: &str,
        reference: &str,
        out: &mut W,
    ) -> Result<ExportedFile>
    where
        W: tokio::io::AsyncWrite + Unpin,
    {
        let path = format!(
            "apps/{}/export/{}",
            route::segment(app),
            route::segment(reference)
        );
        let resp = self
            .stream_response(Request::new(Method::POST, path))
            .await?;
        let (mut reader, mut plaintext, mut checked) = (StreamReader::new(), Vec::new(), false);
        let mut chunks = resp.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            reader.push(&chunk.map_err(eyre::Report::from)?, &mut plaintext)?;
            if let (false, Some(record)) = (checked, reader.record()) {
                check_ref(record, reference)?;
                checked = true;
            }
            write_plaintext(out, &plaintext).await?;
            plaintext.clear();
        }
        let (size, sha256) = reader.finish()?;
        Ok(ExportedFile { size, sha256 })
    }

    /// Writes the whole of component app `app` under `dir`, which must be empty: `state.rows` (the
    /// app's state as the node holds it at the log index the manifest names), `refs/<id>` for each
    /// file it holds, and `manifest.json` last. Only the app's owner or an admin of its
    /// organization exports the whole app, with `passkey` answering the node's step-up. Every
    /// file is checked against the manifest's SHA-256 and segment hashes, so a directory with a
    /// `manifest.json` has every file the manifest lists, authentic; the manifest's `complete`
    /// says whether it also lists nothing the app holds but the export lacks.
    ///
    /// # Errors
    /// [`DirNotEmpty`], the node's refusal (`401`, `403`, `404`, `412`, `429
    /// TOO_MANY_EXPORTS`, `503 BUSY`, ...), an answer that does not check out or ends early (a
    /// file collected during the export), or a failed write.
    pub async fn export_app(
        &self,
        app: &str,
        dir: &Path,
        passkey: Option<&mut dyn Passkey>,
    ) -> Result<ExportManifest> {
        if std::fs::read_dir(dir).is_ok_and(|mut d| d.next().is_some()) {
            return Err(eyre::Report::new(DirNotEmpty(dir.to_path_buf())).into());
        }
        let path = format!("apps/{}/export", route::segment(app));
        let req = Request::new(Method::POST, path).json(json!({}));
        let resp = match (self.stream_response(req.clone()).await, passkey) {
            (Err(e), Some(pk)) if e.code() == Some("CONFIRM_REQUIRED") => {
                let confirm = confirmation(e.details().unwrap_or(&Value::Null), pk)?;
                self.stream_response(req.json(json!({ "confirm": confirm })))
                    .await?
            }
            (done, _) => done?,
        };
        let (mut reader, mut plaintext) = (StreamReader::new(), Vec::new());
        let mut split: Option<(Splitter, ExportManifest)> = None;
        let mut chunks = resp.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            reader.push(&chunk.map_err(eyre::Report::from)?, &mut plaintext)?;
            if let (None, Some(record)) = (&split, reader.record()) {
                let manifest = (record.manifest.clone())
                    .ok_or_else(|| eyre::eyre!("the node answered no manifest"))?;
                check_manifest(record, &manifest)?;
                split = Some((Splitter::new(dir, &manifest).await?, manifest));
            }
            if let Some((splitter, _)) = &mut split {
                splitter.write(&plaintext).await?;
            }
            plaintext.clear();
        }
        let _proof = reader.finish()?;
        let Some((splitter, manifest)) = split.filter(|(s, _)| s.done()) else {
            return Err(eyre::eyre!("the export ended before its files").into());
        };
        let _ = splitter;
        let json = serde_json::to_vec_pretty(&manifest).map_err(eyre::Report::from)?;
        tokio::fs::write(dir.join(MANIFEST_FILE), json)
            .await
            .map_err(eyre::Report::from)?;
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
mod tests {
    use super::*;

    fn empty_part() -> ExportRef {
        ExportRef {
            id: hex::encode(file_id(&[])),
            size: 0,
            sha256: "00".repeat(32),
            content_type: None,
            segments: Vec::new(),
        }
    }

    fn manifest(missing: &[&str], complete: bool) -> (StreamRecord, ExportManifest) {
        let manifest = ExportManifest {
            app: "app".to_owned(),
            index: 1,
            at_ms: 1,
            state: empty_part(),
            refs: Vec::new(),
            missing: missing.iter().map(|m| (*m).to_owned()).collect(),
            plain_blobs: Vec::new(),
            complete,
        };
        let record = StreamRecord {
            size: 0,
            pieces: Vec::new(),
            manifest: Some(manifest.clone()),
        };
        (record, manifest)
    }

    #[test]
    fn a_manifest_that_says_complete_while_listing_what_is_missing_is_refused() {
        let (record, honest) = manifest(&["ab"], false);
        check_manifest(&record, &honest).unwrap();
        let (record, lying) = manifest(&["ab"], true);
        assert!(check_manifest(&record, &lying).is_err());
        let (record, wrong) = manifest(&[], false);
        assert!(check_manifest(&record, &wrong).is_err());
    }
}
