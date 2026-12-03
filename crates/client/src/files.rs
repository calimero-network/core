//! Uploading sealed files (one request for a file of up to one part, else a session of parts)
//! and taking them out again, one at a time or all of a pipeline run's.

use std::collections::HashMap;
use std::io::SeekFrom;
use std::time::Duration;

use calimero_sealed::file::{
    file_id, SegmentReader, StreamReader, SEGMENT_BYTES, STREAM_CONTENT_TYPE,
};
use eyre::WrapErr;
use futures_util::StreamExt;
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::Method;
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeek, AsyncSeekExt, AsyncWrite, AsyncWriteExt};

use super::{retry_unavailable, route, Client, Error, Result};
use crate::transport::Request;
use crate::types::{FileExport, FileStored, MethodResult};

/// The largest file sent as one request, and the part size a session is asked for.
pub const FILE_PART_BYTES: u64 = 16 * 1024 * 1024;
/// The header that carries a byte-body call's args.
const ARGS_HEADER: HeaderName = HeaderName::from_static("x-calimero-args");
/// The header that carries a byte-body call's idempotency key.
const KEY_HEADER: HeaderName = HeaderName::from_static("idempotency-key");
/// Times a part is sent again after a failed send before the node is asked where the session is.
const PART_RESENDS: u32 = 1;
/// Failed sends in a row, with no part accepted between them, before the upload gives up.
const MAX_FAILURES: u32 = 8;
/// `PART_OUT_OF_ORDER` answers followed in one session before the upload gives up.
const MAX_JUMPS: u32 = 16;
/// Times `complete` is sent again while the node is unavailable.
const COMPLETE_RETRIES: u32 = 8;
/// The wait before the first resend, doubling up to `BACKOFF_MAX`.
const BACKOFF_FIRST: Duration = Duration::from_millis(200);
const BACKOFF_MAX: Duration = Duration::from_secs(5);

fn header_value(text: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(text).map_err(|e| Error::Transport(e.into()))
}

fn backoff(failures: u32) -> Duration {
    (BACKOFF_FIRST * 2u32.saturating_pow(failures.saturating_sub(1))).min(BACKOFF_MAX)
}

/// Whether the same request may succeed if sent again: the node answered `503`,
/// or the connection failed or dropped before an answer came.
fn is_transient(e: &Error) -> bool {
    e.is_unavailable()
        || matches!(e, Error::Transport(r)
            if r.chain().any(|c| c.downcast_ref::<reqwest::Error>().is_some()))
}

/// The `next` an answer names, which cannot be past the last part.
fn next_part(next: u64, parts: u64) -> Result<u64> {
    if next > parts {
        return Err(eyre::eyre!("the node answered a bad next: {next} of {parts}").into());
    }
    Ok(next)
}

/// The `next` a refusal's `details` name (`409 PART_OUT_OF_ORDER`).
fn next_in(details: &Value, parts: u64) -> Option<u64> {
    details["next"].as_u64().filter(|n| *n <= parts)
}

/// Part `k` of a file of `size` bytes, read from `file`.
async fn read_part<R>(file: &mut R, k: u64, part_bytes: u64, size: u64) -> Result<bytes::Bytes>
where
    R: AsyncRead + AsyncSeek + Unpin,
{
    let start = k * part_bytes;
    let len = part_bytes.min(size - start);
    let mut buf = vec![0; usize::try_from(len).map_err(eyre::Report::from)?];
    let _pos = file
        .seek(SeekFrom::Start(start))
        .await
        .map_err(eyre::Report::from)?;
    let _read = file
        .read_exact(&mut buf)
        .await
        .wrap_err_with(|| format!("the file ended inside part {k}"))?;
    Ok(buf.into())
}

/// What an export wrote, as proven against the file's mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportedFile {
    pub size: u64,
    /// SHA-256 of the plaintext.
    pub sha256: [u8; 32],
}

/// What a streamed view delivered, as proven by its record and trailer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamedView {
    pub size: u64,
    /// SHA-256 of the bytes streamed.
    pub sha256: [u8; 32],
}

/// The outputs of an ended pipeline run, their records taken out of the node under one export.
pub struct RunExport<'a> {
    client: &'a Client,
    app: &'a str,
    /// By file id; `None` from a node without the route, which is then asked file by file.
    files: Option<HashMap<String, FileExport>>,
    /// The ids of the run's final outputs the app no longer holds.
    missing: Vec<String>,
}

impl RunExport<'_> {
    /// The run's final outputs the app no longer holds, which the export leaves out.
    #[must_use]
    pub fn missing(&self) -> &[String] {
        &self.missing
    }

    /// Whether the run's export names `id`; a node without the route is asked file by file.
    #[must_use]
    pub fn holds(&self, id: &str) -> bool {
        self.files.as_ref().is_none_or(|f| f.contains_key(id))
    }

    /// Writes the bytes of the run's output `id` to `out`, checked as
    /// [`Client::export_file_to`] checks a file.
    ///
    /// # Errors
    /// An id the run's export does not name, or as [`Client::export_file_to`].
    pub async fn file_to<W>(&self, id: &str, out: &mut W) -> Result<ExportedFile>
    where
        W: AsyncWrite + Unpin,
    {
        let Some(files) = &self.files else {
            return self.client.export_file_to(self.app, id, out).await;
        };
        let export = files
            .get(id)
            .ok_or_else(|| eyre::eyre!("the run's export does not hold the file {id}"))?;
        self.client
            .open_export(self.app, id, export, None, out)
            .await
    }
}

/// A 32-byte value an export answer names in hex.
pub(crate) fn hex32(text: &str, what: &str) -> eyre::Result<[u8; 32]> {
    hex::decode(text)
        .ok()
        .and_then(|b| <[u8; 32]>::try_from(b).ok())
        .ok_or_else(|| eyre::eyre!("the node answered a bad {what}"))
}

/// Whether `segments` is the segment list of the file the caller asked for: it hashes to the id
/// the node named, which must be the requested one, so a node cannot hand over another file.
pub(crate) fn names_requested_file(
    requested: &str,
    named: &[u8; 32],
    segments: &[[u8; 32]],
) -> bool {
    !segments.is_empty() && file_id(segments) == *named && hex::encode(named) == requested
}

pub(crate) async fn write_plaintext<W: AsyncWrite + Unpin>(
    out: &mut W,
    bytes: &[u8],
) -> Result<()> {
    out.write_all(bytes)
        .await
        .map_err(|e| eyre::Report::new(e).wrap_err("writing the exported file"))?;
    Ok(())
}

impl Client {
    /// The plaintext of sealed file `id` (64 hex characters) of component app `app`, in memory.
    /// Prefer [`Self::export_file_to`] for a file that may be large.
    ///
    /// # Errors
    /// As [`Self::export_file_to`].
    pub async fn export_file(&self, app: &str, id: &str) -> Result<Vec<u8>> {
        let mut plaintext = Vec::new();
        let _proof = self.export_file_to(app, id, &mut plaintext).await?;
        Ok(plaintext)
    }

    /// Writes the content of file `id` (64 hex characters) of component app `app` to `out`, one
    /// segment at a time, over the sealed channel. Each segment is checked against its hash before
    /// any of it is written, and the segment list, size and SHA-256 against the file's record at
    /// the end.
    /// Until this returns `Ok`, what `out` received is authentic but may be a prefix of the file.
    ///
    /// # Errors
    /// The node's refusal (`403`, `404`, `429 TOO_MANY_EXPORTS`, ...), an answer that does not
    /// check out, or a failed write to `out`.
    pub async fn export_file_to<W>(&self, app: &str, id: &str, out: &mut W) -> Result<ExportedFile>
    where
        W: AsyncWrite + Unpin,
    {
        self.export_to(app, id, None, out).await
    }

    /// [`Self::export_file`] with an export grant one of the app's runs made for this caller
    /// (`runs.grant-export`), for a caller who is not the app's owner or a member of its
    /// organization.
    ///
    /// # Errors
    /// As [`Self::export_file_to`]; a grant that does not hold (expired, for another caller,
    /// file or app) is `404`.
    pub async fn export_granted_file(&self, app: &str, id: &str, grant: &str) -> Result<Vec<u8>> {
        let mut plaintext = Vec::new();
        let _proof = self.export_to(app, id, Some(grant), &mut plaintext).await?;
        Ok(plaintext)
    }

    async fn export_to<W>(
        &self,
        app: &str,
        id: &str,
        grant: Option<&str>,
        out: &mut W,
    ) -> Result<ExportedFile>
    where
        W: AsyncWrite + Unpin,
    {
        let export = self.apps().exports_export(app, id, grant).await?;
        self.open_export(app, id, &export, grant, out).await
    }

    /// Asks once for the records of every file the ended pipeline run `run` of `app` made: one export
    /// of the account's budget, however many files. A node of a release without that route is
    /// asked for each file on its own instead.
    ///
    /// # Errors
    /// The node's refusal (`403`, `404`, `409 RUN_NOT_ENDED`, `429 TOO_MANY_EXPORTS`, ...).
    pub async fn export_run<'a>(&'a self, app: &'a str, run: &str) -> Result<RunExport<'a>> {
        let asked = self.apps().exports_export_run(app, run).await;
        let (files, missing) = match asked {
            Ok(answer) => (
                Some(
                    (answer.files.into_iter())
                        .map(|f| (f.id.clone(), f))
                        .collect(),
                ),
                answer.missing.unwrap_or_default(),
            ),
            // A node without the route answers a bare 404; a node with it names `NOT_FOUND`.
            Err(Error::Api {
                status: 404, code, ..
            }) if code != "NOT_FOUND" => (None, Vec::new()),
            Err(e) => return Err(e),
        };
        Ok(RunExport {
            client: self,
            app,
            files,
            missing,
        })
    }

    /// Fetches the segments of the file `id` the node answered the record of, checks each, and
    /// writes the file's bytes to `out`.
    async fn open_export<W>(
        &self,
        app: &str,
        id: &str,
        export: &FileExport,
        grant: Option<&str>,
        out: &mut W,
    ) -> Result<ExportedFile>
    where
        W: AsyncWrite + Unpin,
    {
        let segments = export
            .segments
            .iter()
            .map(|h| hex32(h, "segment hash"))
            .collect::<eyre::Result<Vec<_>>>()?;
        let named = hex32(&export.id, "file id")?;
        if !names_requested_file(id, &named, &segments) {
            return Err(
                eyre::eyre!("the node answered segments that are not the file {id}").into(),
            );
        }
        let mut reader = SegmentReader::new(segments.clone());
        let sha256 = hex32(&export.sha256, "sha256")?;
        for k in 0..segments.len() {
            let path = format!(
                "apps/{}/files/{}/segments/{k}",
                route::segment(app),
                route::segment(id)
            );
            let mut req = Request::new(Method::GET, path);
            if let Some(grant) = grant {
                req = req.query("grant", grant);
            }
            let segment = route::bytes_up_to(self.transport(), req, SEGMENT_BYTES).await?;
            reader.check(&segment)?;
            write_plaintext(out, &segment).await?;
        }
        reader.finish_expecting(export.size, &sha256)?;
        Ok(ExportedFile {
            size: export.size,
            sha256,
        })
    }

    /// Sends `req` and answers its stream: a refusal as the node's error, a value as an error.
    pub(crate) async fn stream_response(&self, req: Request) -> Result<reqwest::Response> {
        let resp = self.transport().send(req).await?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            return Err(crate::transport::api_error(status, &v));
        }
        let streamed = resp
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .is_some_and(|t| t.as_bytes() == STREAM_CONTENT_TYPE.as_bytes());
        if !streamed {
            return Err(eyre::eyre!("the node answered a value, not a stream").into());
        }
        Ok(resp)
    }

    /// Calls the view `method` of `app`, which answers byte parts (`app::stream`), and writes them to `out`: whole segments are checked against their stored hash, ranged bytes only by the closing hash.
    /// `out` may hold unconfirmed bytes until this returns `Ok`; the node's attested channel authenticates the record. `min_index` reads on a node that applied it, else `503 NOT_CAUGHT_UP`.
    ///
    /// # Errors
    /// The node's refusal (`403`, `404`, `422`, `503 BUSY`, ...), a view that answered a value,
    /// an answer that does not check out or ends early, or a failed write to `out`.
    pub async fn view_stream_to<W>(
        &self,
        app: &str,
        method: &str,
        args: &Value,
        min_index: Option<u64>,
        out: &mut W,
    ) -> Result<StreamedView>
    where
        W: AsyncWrite + Unpin,
    {
        let mut body = serde_json::json!({ "method": method, "args": args });
        if let Some(index) = min_index {
            body["minIndex"] = index.into();
            body["consistency"] = "stale".into();
        }
        let req =
            Request::new(Method::POST, format!("apps/{}/views", route::segment(app))).json(body);
        let resp = self.stream_response(req).await?;
        let (mut reader, mut plaintext) = (StreamReader::new(), Vec::new());
        let mut chunks = resp.bytes_stream();
        while let Some(chunk) = chunks.next().await {
            reader.push(&chunk.map_err(eyre::Report::from)?, &mut plaintext)?;
            write_plaintext(out, &plaintext).await?;
            plaintext.clear();
        }
        let (size, sha256) = reader.finish()?;
        Ok(StreamedView { size, sha256 })
    }

    /// Upload a sealed file of `size` bytes for component app `app`; answers `{ blobId, id, size, sha256, index }`.
    /// Up to `FILE_PART_BYTES` it is one request, else a session of parts, each resent after a `503`.
    ///
    /// # Errors
    /// The node's refusal (`413`, `429` over quota, ...), or a transport failure that outlasted the retries.
    pub async fn upload_file<R>(&self, app: &str, file: R, size: u64) -> Result<Value>
    where
        R: AsyncRead + AsyncSeek + Unpin + Send,
    {
        self.upload_typed_file(app, file, size, None).await
    }

    /// [`Self::upload_file`] for a file of `content_type` (printable ASCII, at most 127 bytes),
    /// which a public read answers with; none for none. A typed file of any size goes as a
    /// session, whose begin names the type.
    ///
    /// # Errors
    /// As [`Self::upload_file`], and `400 BAD_CONTENT_TYPE` for a malformed type.
    pub async fn upload_typed_file<R>(
        &self,
        app: &str,
        mut file: R,
        size: u64,
        content_type: Option<&str>,
    ) -> Result<Value>
    where
        R: AsyncRead + AsyncSeek + Unpin + Send,
    {
        // One request sends its bytes as `application/octet-stream`: a typed file begins a
        // session, which names its type.
        if size <= FILE_PART_BYTES && content_type.is_none() {
            let body = read_part(&mut file, 0, FILE_PART_BYTES, size).await?;
            return self.upload_once(app, body.to_vec()).await;
        }
        let done = match self
            .upload_session(app, &mut file, size, content_type)
            .await
        {
            Err(e) if e.code() == Some("UPLOAD_UNKNOWN") => {
                self.upload_session(app, &mut file, size, content_type)
                    .await
            }
            done => done,
        }?;
        route::value(&done)
    }

    /// Calls `method` of app `app` with `bytes` as the request's byte body (at most
    /// `FILE_PART_BYTES`); the node holds them as a file and the method reads its ref.
    /// `args` travel in the `X-Calimero-Args` header, base64url JSON.
    ///
    /// # Errors
    /// The node's refusal (`400 NO_BODY_EXPECTED`, `413`, `503 BYTES_UNAVAILABLE`, ...); a `503` is
    /// sent again with the same key.
    pub async fn call_with_body(
        &self,
        app: &str,
        method: &str,
        args: &Value,
        idempotency_key: Option<&str>,
        bytes: Vec<u8>,
    ) -> Result<MethodResult> {
        let key = idempotency_key.map_or_else(route::new_key, str::to_owned);
        let args = calimero_identity::b64url(args.to_string().as_bytes());
        let req = Request::new(
            Method::POST,
            format!(
                "apps/{}/methods/{}",
                route::segment(app),
                route::segment(method)
            ),
        )
        .bytes("application/octet-stream", bytes)
        .header(ARGS_HEADER, header_value(&args)?)
        .header(KEY_HEADER, header_value(&key)?);
        route::json(self.transport(), req, None, None, true).await
    }

    /// The single request: the node mints a new key for each, so one that may have reached it is
    /// never sent again; only a failed connect is.
    async fn upload_once(&self, app: &str, body: Vec<u8>) -> Result<Value> {
        let mut failures = 0;
        loop {
            let sent = self.apps().files_upload(app, body.clone()).await;
            match sent {
                Err(Error::Transport(e))
                    if failures < MAX_FAILURES
                        && e.chain().any(|c| {
                            c.downcast_ref::<reqwest::Error>()
                                .is_some_and(reqwest::Error::is_connect)
                        }) =>
                {
                    failures += 1;
                    tokio::time::sleep(backoff(failures)).await;
                }
                done => return route::value(&done?),
            }
        }
    }

    async fn upload_session<R>(
        &self,
        app: &str,
        file: &mut R,
        size: u64,
        content_type: Option<&str>,
    ) -> Result<FileStored>
    where
        R: AsyncRead + AsyncSeek + Unpin,
    {
        let begin = retry_unavailable(|| self.apps().upload_begin(app, size, content_type)).await?;
        let id = begin.upload_id.as_str();
        let part_bytes = begin.part_bytes;
        if id.is_empty() || part_bytes == 0 || begin.parts != size.div_ceil(part_bytes) {
            return Err(eyre::eyre!(
                "the node began an upload it cannot take: {} parts of {part_bytes} bytes",
                begin.parts
            )
            .into());
        }
        let done = self.send_parts(app, id, file, size, part_bytes).await;
        if done
            .as_ref()
            .is_err_and(|e| e.code() != Some("UPLOAD_UNKNOWN"))
        {
            let _aborted = self.apps().upload_abort(app, id).await;
        }
        done
    }

    async fn send_parts<R>(
        &self,
        app: &str,
        upload: &str,
        file: &mut R,
        size: u64,
        part_bytes: u64,
    ) -> Result<FileStored>
    where
        R: AsyncRead + AsyncSeek + Unpin,
    {
        let parts = size.div_ceil(part_bytes);
        let (mut next, mut failures, mut jumps) = (0, 0, 0);
        while next < parts {
            let body = read_part(file, next, part_bytes, size).await?;
            let sent = self
                .apps()
                .upload_part(app, upload, &next.to_string(), body.to_vec())
                .await;
            let failed = match sent {
                Ok(v) => {
                    next = next_part(v.next, parts)?;
                    failures = 0;
                    continue;
                }
                Err(e) if e.code() == Some("PART_OUT_OF_ORDER") => {
                    jumps += 1;
                    let named = e.details().and_then(|d| next_in(d, parts));
                    next = named.filter(|_| jumps <= MAX_JUMPS).ok_or(e)?;
                    continue;
                }
                Err(e) if is_transient(&e) => e,
                Err(e) => return Err(e),
            };
            failures += 1;
            if failures > MAX_FAILURES {
                return Err(failed);
            }
            tokio::time::sleep(backoff(failures)).await;
            if failures > PART_RESENDS {
                match self.apps().upload_status(app, upload).await {
                    Ok(v) => {
                        let node_next = next_part(v.next, parts)?;
                        if node_next > next {
                            failures = 0;
                        }
                        next = node_next;
                    }
                    Err(e) if is_transient(&e) => {}
                    Err(e) => return Err(e),
                }
            }
        }
        self.complete(app, upload).await
    }

    /// `complete`, sent again while the node is unavailable: a retried one resumes.
    async fn complete(&self, app: &str, upload: &str) -> Result<FileStored> {
        let mut failures = 0;
        loop {
            match self.apps().upload_complete(app, upload).await {
                Err(e) if is_transient(&e) && failures < COMPLETE_RETRIES => {
                    failures += 1;
                    tokio::time::sleep(backoff(failures)).await;
                }
                done => return done,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::io::{Cursor, SeekFrom};
    use std::net::SocketAddr;
    use std::pin::Pin;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};
    use std::task::{Context, Poll};

    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::{Method, StatusCode, Uri};
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use axum::{Json, Router};
    use calimero_sealed::file::{file_id, SegmentWriter, SEGMENT_BYTES};
    use calimero_sealed::{intercept, SealedOptions, SealedTransport as Server};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};
    use tokio::io::{AsyncRead, AsyncSeek, ReadBuf};
    use tokio::net::{TcpListener, TcpStream};
    use tokio::sync::Notify;

    use super::FILE_PART_BYTES;
    use super::{names_requested_file, ExportedFile};
    use crate::{Client, Error, Policy};

    /// What a scripted fault does to the request it matches, once.
    enum Reply {
        /// Answer this status and body instead of handling the request.
        Say(u16, Value),
        /// Forget the live session, then handle the request as usual.
        Forget,
        /// Cut every connection to the node while the request is open;
        /// `stored` says whether the node handled the request first.
        Cut { stored: bool },
    }

    struct Fault {
        method: &'static str,
        /// The request path after `apps/app/files/`; empty is the single-request route.
        tail: &'static str,
        reply: Reply,
    }

    enum Outcome {
        Say(u16, Value),
        Bytes(Vec<u8>),
        Stream(Vec<u8>),
        Cut,
    }

    /// The node's side of the files API, as far as the client sees it.
    #[derive(Default)]
    struct Node {
        log: Vec<String>,
        faults: Vec<Fault>,
        session: Option<String>,
        begun: u32,
        size: u64,
        parts: u64,
        next: u64,
        hashes: Vec<Option<[u8; 32]>>,
        /// Where a new session starts: a node already ahead of the client.
        begin_next: u64,
        file: Option<Stored>,
        /// What `views` answers: a streamed view, as bytes.
        stream: Vec<u8>,
    }

    /// A file cut by the real writer, as the node would hold and answer it.
    struct Stored {
        segments: Vec<Vec<u8>>,
        /// The list the export answer names; tests change it to cut or reorder the file.
        listed: Vec<[u8; 32]>,
        size: u64,
        sha256: [u8; 32],
    }

    fn seal(data: &[u8]) -> Stored {
        let mut writer = SegmentWriter::new();
        let mut done = writer.write(data).unwrap();
        let file = writer.finish().unwrap();
        done.push(file.last);
        Stored {
            listed: file.segments,
            segments: done.into_iter().map(|s| s.bytes).collect(),
            size: file.size,
            sha256: file.sha256,
        }
    }

    impl Stored {
        fn export(&self) -> Value {
            json!({
                "id": hex::encode(file_id(&self.listed)),
                "app": "app",
                "size": self.size,
                "sha256": hex::encode(self.sha256),
                "segments": self.listed.iter().map(hex::encode).collect::<Vec<_>>(),
            })
        }
    }

    impl Node {
        fn step(&mut self, method: &str, path: &str, body: &[u8]) -> Outcome {
            let shown = if path.is_empty() { "files" } else { path };
            self.log.push(format!("{method} {shown}"));
            let mut cut = false;
            let hit = self.faults.iter().position(|f| {
                f.method == method
                    && if f.tail.is_empty() {
                        path.is_empty()
                    } else {
                        path.ends_with(f.tail)
                    }
            });
            if let Some(i) = hit {
                match self.faults.remove(i).reply {
                    Reply::Say(status, v) => return Outcome::Say(status, v),
                    Reply::Forget => self.session = None,
                    Reply::Cut { stored } => {
                        if !stored {
                            return Outcome::Cut;
                        }
                        cut = true;
                    }
                }
            }
            let out = self.route(method, path, body);
            if cut {
                Outcome::Cut
            } else {
                out
            }
        }

        fn route(&mut self, method: &str, path: &str, body: &[u8]) -> Outcome {
            let segs: Vec<&str> = path.split('/').collect();
            match (method, segs.as_slice()) {
                ("POST", [""]) => Outcome::Say(
                    200,
                    json!({
                        "blobId": "b1",
                        "id": "f1",
                        "size": body.len(),
                        "sha256": hex::encode(Sha256::digest(body)),
                        "index": 1,
                    }),
                ),
                ("POST", ["views"]) => Outcome::Stream(self.stream.clone()),
                ("POST", [_, "export"]) => Outcome::Say(200, self.file.as_ref().unwrap().export()),
                // The run `r` made the one file the node holds.
                ("POST", ["pipeline-runs", "r", "export"]) => {
                    let file = self.file.as_ref().unwrap();
                    Outcome::Say(
                        200,
                        json!({ "files": [file.export()], "missing": ["gone"] }),
                    )
                }
                ("GET", [_, "segments", k]) => Outcome::Bytes(
                    self.file.as_ref().unwrap().segments[k.parse::<usize>().unwrap()].clone(),
                ),
                ("POST", ["uploads"]) => {
                    let size = serde_json::from_slice::<Value>(body).unwrap()["size"]
                        .as_u64()
                        .unwrap();
                    self.begun += 1;
                    self.session = Some(format!("u{}", self.begun));
                    self.size = size;
                    self.parts = size.div_ceil(FILE_PART_BYTES);
                    self.next = self.begin_next;
                    self.hashes = vec![None; self.parts as usize];
                    Outcome::Say(
                        200,
                        json!({
                            "uploadId": self.session,
                            "partBytes": FILE_PART_BYTES,
                            "parts": self.parts,
                            "expiresAt": 0,
                        }),
                    )
                }
                (_, ["uploads", id, ..]) if self.session.as_deref() != Some(*id) => {
                    Outcome::Say(404, json!({ "error": "UPLOAD_UNKNOWN", "message": "gone" }))
                }
                ("PUT", ["uploads", _, "parts", k]) => self.put_part(k.parse().unwrap(), body),
                ("GET", ["uploads", _]) => Outcome::Say(
                    200,
                    json!({
                        "uploadId": self.session,
                        "partBytes": FILE_PART_BYTES,
                        "parts": self.parts,
                        "expiresAt": 0,
                        "size": self.size,
                        "next": self.next,
                    }),
                ),
                ("POST", ["uploads", _, "complete"]) => {
                    assert_eq!(self.next, self.parts, "complete before every part");
                    let mut all = Sha256::new();
                    for h in self.hashes.iter().flatten() {
                        all.update(h);
                    }
                    Outcome::Say(
                        200,
                        json!({ "blobId": "b1", "id": "f1", "size": 0, "sha256": hex::encode(all.finalize()), "index": 7 }),
                    )
                }
                ("DELETE", ["uploads", _]) => {
                    self.session = None;
                    Outcome::Say(200, json!({}))
                }
                _ => panic!("unexpected request {method} {path}"),
            }
        }

        fn put_part(&mut self, k: u64, body: &[u8]) -> Outcome {
            let hash: [u8; 32] = Sha256::digest(body).into();
            let ahead = || {
                Outcome::Say(
                    409,
                    json!({
                        "error": "PART_OUT_OF_ORDER",
                        "message": "ahead",
                        "details": { "next": self.next },
                    }),
                )
            };
            if k > self.next {
                return ahead();
            }
            if k < self.next {
                return match self.hashes[k as usize] {
                    Some(old) if old == hash => Outcome::Say(200, json!({ "next": k + 1 })),
                    Some(_) => {
                        Outcome::Say(409, json!({ "error": "PART_CONFLICT", "message": "" }))
                    }
                    None => ahead(),
                };
            }
            self.hashes[k as usize] = Some(hash);
            self.next += 1;
            Outcome::Say(200, json!({ "next": self.next }))
        }
    }

    struct Mock {
        node: Mutex<Node>,
        cut: Notify,
    }

    async fn handle(
        State(mock): State<Arc<Mock>>,
        method: Method,
        uri: Uri,
        body: Bytes,
    ) -> Response {
        // File routes are named from `files/`, run routes from the app.
        let rest = uri
            .path()
            .strip_prefix("/apps/app/")
            .unwrap_or_else(|| panic!("unexpected path {}", uri.path()));
        let path = rest
            .strip_prefix("files")
            .unwrap_or(rest)
            .trim_start_matches('/')
            .to_owned();
        let out = mock
            .node
            .lock()
            .unwrap()
            .step(method.as_str(), &path, &body);
        match out {
            Outcome::Say(status, v) => {
                (StatusCode::from_u16(status).unwrap(), Json(v)).into_response()
            }
            Outcome::Bytes(bytes) => bytes.into_response(),
            Outcome::Stream(bytes) => (
                [(
                    axum::http::header::CONTENT_TYPE,
                    calimero_sealed::file::STREAM_CONTENT_TYPE,
                )],
                bytes,
            )
                .into_response(),
            Outcome::Cut => {
                mock.cut.notify_waiters();
                std::future::pending().await
            }
        }
    }

    /// Forwards to `upstream` until the mock asks for the connections to be cut.
    async fn proxy(listener: TcpListener, upstream: SocketAddr, mock: Arc<Mock>) {
        loop {
            let (mut a, _) = listener.accept().await.unwrap();
            let mock = Arc::clone(&mock);
            drop(tokio::spawn(async move {
                let mut b = TcpStream::connect(upstream).await.unwrap();
                tokio::select! {
                    _ = tokio::io::copy_bidirectional(&mut a, &mut b) => {}
                    () = mock.cut.notified() => {}
                }
            }));
        }
    }

    /// A client over the sealed channel to a mock node, through a proxy that can cut it.
    async fn rig() -> (Client, Arc<Mock>) {
        let mock = Arc::new(Mock {
            node: Mutex::default(),
            cut: Notify::new(),
        });
        let server = Arc::new(Server::generate(&SealedOptions::default()));
        let router = Router::new()
            .route("/{*rest}", any(handle))
            .layer(axum::extract::DefaultBodyLimit::disable())
            .with_state(Arc::clone(&mock));
        let app = tower::Layer::layer(
            &axum::middleware::from_fn_with_state(Arc::clone(&server), intercept),
            router,
        );
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let node_addr = node.local_addr().unwrap();
        drop(tokio::spawn(async move {
            axum::serve(
                node,
                axum::ServiceExt::<axum::extract::Request>::into_make_service(app),
            )
            .await
            .unwrap();
        }));
        let front = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base: url::Url = format!("http://{}/", front.local_addr().unwrap())
            .parse()
            .unwrap();
        drop(tokio::spawn(proxy(front, node_addr, Arc::clone(&mock))));
        let http = reqwest::Client::new();
        let sealed = Arc::new(calimero_sealed::client::SealedTransport::with_key(
            base.clone(),
            http.clone(),
            server.public_key(),
        ));
        let client = Client {
            transport: crate::Transport::from_parts(base, http, sealed),
            policy: Policy::default(),
        };
        (client, mock)
    }

    impl Mock {
        fn fault(&self, method: &'static str, tail: &'static str, reply: Reply) {
            self.node.lock().unwrap().faults.push(Fault {
                method,
                tail,
                reply,
            });
        }

        fn log(&self) -> Vec<String> {
            self.node.lock().unwrap().log.clone()
        }
    }

    fn data(len: u64) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

    /// What `complete` answers for `data` when every part arrived intact.
    fn sha_of_parts(data: &[u8]) -> String {
        let mut all = Sha256::new();
        for part in data.chunks(FILE_PART_BYTES as usize) {
            all.update(Sha256::digest(part));
        }
        hex::encode(all.finalize())
    }

    /// Three parts: two whole and a last of one byte.
    const THREE_PARTS: u64 = 2 * FILE_PART_BYTES + 1;

    fn put(k: u64) -> String {
        format!("PUT uploads/u1/parts/{k}")
    }

    const BEGIN: &str = "POST uploads";
    const COMPLETE: &str = "POST uploads/u1/complete";

    /// A reader that remembers the most it was asked for in one read.
    struct Counting {
        inner: Cursor<Vec<u8>>,
        widest: Arc<AtomicU64>,
    }

    impl AsyncRead for Counting {
        fn poll_read(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
            buf: &mut ReadBuf<'_>,
        ) -> Poll<std::io::Result<()>> {
            let _prev = self
                .widest
                .fetch_max(buf.remaining() as u64, Ordering::Relaxed);
            Pin::new(&mut self.inner).poll_read(cx, buf)
        }
    }

    impl AsyncSeek for Counting {
        fn start_seek(mut self: Pin<&mut Self>, position: SeekFrom) -> std::io::Result<()> {
            Pin::new(&mut self.inner).start_seek(position)
        }

        fn poll_complete(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<std::io::Result<u64>> {
            Pin::new(&mut self.inner).poll_complete(cx)
        }
    }

    #[tokio::test]
    async fn a_small_file_is_one_request() {
        let (client, mock) = rig().await;
        let bytes = data(1000);
        let done = client
            .upload_file("app", Cursor::new(bytes.clone()), 1000)
            .await
            .unwrap();
        assert_eq!(mock.log(), ["POST files"]);
        assert_eq!(done["sha256"], hex::encode(Sha256::digest(&bytes)));
        assert_eq!(done["size"], 1000);
    }

    #[tokio::test]
    async fn a_file_of_one_part_is_one_request() {
        let (client, mock) = rig().await;
        let bytes = data(FILE_PART_BYTES);
        let _done = client
            .upload_file("app", Cursor::new(bytes), FILE_PART_BYTES)
            .await
            .unwrap();
        assert_eq!(mock.log(), ["POST files"]);
    }

    #[tokio::test]
    async fn a_large_file_goes_up_in_three_parts_read_one_at_a_time() {
        let (client, mock) = rig().await;
        let bytes = data(THREE_PARTS);
        let widest = Arc::new(AtomicU64::new(0));
        let reader = Counting {
            inner: Cursor::new(bytes.clone()),
            widest: Arc::clone(&widest),
        };
        let done = client
            .upload_file("app", reader, THREE_PARTS)
            .await
            .unwrap();
        assert_eq!(
            mock.log(),
            [BEGIN, &put(0), &put(1), &put(2), COMPLETE].map(String::from)
        );
        assert_eq!(done["sha256"], sha_of_parts(&bytes));
        assert_eq!(done["index"], 7);
        assert!(widest.load(Ordering::Relaxed) <= FILE_PART_BYTES);
    }

    #[tokio::test]
    async fn a_connection_dropped_mid_part_resends_the_part() {
        let (client, mock) = rig().await;
        mock.fault("PUT", "parts/1", Reply::Cut { stored: false });
        let bytes = data(THREE_PARTS);
        let done = client
            .upload_file("app", Cursor::new(bytes.clone()), THREE_PARTS)
            .await
            .unwrap();
        assert_eq!(
            mock.log(),
            [BEGIN, &put(0), &put(1), &put(1), &put(2), COMPLETE].map(String::from)
        );
        assert_eq!(done["sha256"], sha_of_parts(&bytes));
    }

    #[tokio::test]
    async fn a_part_the_node_kept_but_never_acked_resumes_from_next() {
        let (client, mock) = rig().await;
        mock.fault("PUT", "parts/1", Reply::Cut { stored: true });
        mock.fault("PUT", "parts/1", Reply::Cut { stored: false });
        let bytes = data(THREE_PARTS);
        let done = client
            .upload_file("app", Cursor::new(bytes.clone()), THREE_PARTS)
            .await
            .unwrap();
        assert_eq!(
            mock.log(),
            [
                BEGIN,
                &put(0),
                &put(1),
                &put(1),
                "GET uploads/u1",
                &put(2),
                COMPLETE
            ]
            .map(String::from)
        );
        assert_eq!(done["sha256"], sha_of_parts(&bytes));
    }

    #[tokio::test]
    async fn a_503_on_a_part_resends_it() {
        let (client, mock) = rig().await;
        let busy = json!({ "error": "FILES_UNAVAILABLE", "message": "" });
        mock.fault("PUT", "parts/1", Reply::Say(503, busy));
        let bytes = data(THREE_PARTS);
        let done = client
            .upload_file("app", Cursor::new(bytes.clone()), THREE_PARTS)
            .await
            .unwrap();
        assert_eq!(
            mock.log(),
            [BEGIN, &put(0), &put(1), &put(1), &put(2), COMPLETE].map(String::from)
        );
        assert_eq!(done["sha256"], sha_of_parts(&bytes));
    }

    #[tokio::test]
    async fn part_out_of_order_jumps_to_the_named_next() {
        let (client, mock) = rig().await;
        mock.node.lock().unwrap().begin_next = 2;
        let _done = client
            .upload_file("app", Cursor::new(data(THREE_PARTS)), THREE_PARTS)
            .await
            .unwrap();
        assert_eq!(
            mock.log(),
            [BEGIN, &put(0), &put(2), COMPLETE].map(String::from)
        );
    }

    #[tokio::test]
    async fn an_unknown_session_restarts_once_from_the_beginning() {
        let (client, mock) = rig().await;
        mock.fault("PUT", "parts/1", Reply::Forget);
        let bytes = data(THREE_PARTS);
        let done = client
            .upload_file("app", Cursor::new(bytes.clone()), THREE_PARTS)
            .await
            .unwrap();
        let put2 = |k: u64| format!("PUT uploads/u2/parts/{k}");
        assert_eq!(
            mock.log(),
            [
                BEGIN.to_owned(),
                put(0),
                put(1),
                BEGIN.to_owned(),
                put2(0),
                put2(1),
                put2(2),
                "POST uploads/u2/complete".to_owned()
            ]
        );
        assert_eq!(done["sha256"], sha_of_parts(&bytes));
    }

    #[tokio::test]
    async fn a_second_unknown_session_is_an_error() {
        let (client, mock) = rig().await;
        mock.fault("PUT", "parts/0", Reply::Forget);
        mock.fault("PUT", "parts/0", Reply::Forget);
        let err = client
            .upload_file("app", Cursor::new(data(THREE_PARTS)), THREE_PARTS)
            .await
            .unwrap_err();
        assert_eq!(err.code(), Some("UPLOAD_UNKNOWN"));
        assert_eq!(mock.log().iter().filter(|l| *l == BEGIN).count(), 2);
    }

    #[tokio::test]
    async fn complete_is_sent_again_on_503() {
        let (client, mock) = rig().await;
        let busy = json!({ "error": "FILES_UNAVAILABLE", "message": "" });
        mock.fault("POST", "complete", Reply::Say(503, busy.clone()));
        mock.fault("POST", "complete", Reply::Say(503, busy));
        let bytes = data(THREE_PARTS);
        let done = client
            .upload_file("app", Cursor::new(bytes.clone()), THREE_PARTS)
            .await
            .unwrap();
        assert_eq!(
            mock.log(),
            [
                BEGIN,
                &put(0),
                &put(1),
                &put(2),
                COMPLETE,
                COMPLETE,
                COMPLETE
            ]
            .map(String::from)
        );
        assert_eq!(done["sha256"], sha_of_parts(&bytes));
    }

    #[tokio::test]
    async fn a_413_stops_the_upload() {
        let (client, mock) = rig().await;
        let body = json!({ "error": "TOO_LARGE", "message": "over the limit" });
        mock.fault("POST", "uploads", Reply::Say(413, body));
        let err = client
            .upload_file("app", Cursor::new(data(THREE_PARTS)), THREE_PARTS)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Api { status: 413, .. }), "{err:?}");
        assert_eq!(err.code(), Some("TOO_LARGE"));
        assert_eq!(mock.log(), [BEGIN]);
    }

    #[tokio::test]
    async fn a_429_stops_the_upload_and_aborts_the_session() {
        let (client, mock) = rig().await;
        let body = json!({ "error": "QUOTA_EXCEEDED", "message": "over quota" });
        mock.fault("PUT", "parts/1", Reply::Say(429, body));
        let err = client
            .upload_file("app", Cursor::new(data(THREE_PARTS)), THREE_PARTS)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Api { status: 429, .. }), "{err:?}");
        assert_eq!(
            mock.log(),
            [BEGIN, &put(0), &put(1), "DELETE uploads/u1"].map(String::from)
        );
    }

    #[tokio::test]
    async fn a_429_on_a_small_file_is_not_sent_again() {
        let (client, mock) = rig().await;
        let body = json!({ "error": "QUOTA_EXCEEDED", "message": "over quota" });
        mock.fault("POST", "", Reply::Say(429, body));
        let err = client
            .upload_file("app", Cursor::new(data(10)), 10)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Api { status: 429, .. }), "{err:?}");
        assert_eq!(mock.log(), ["POST files"]);
    }

    #[tokio::test]
    async fn a_503_on_a_small_file_is_not_sent_again() {
        let (client, mock) = rig().await;
        let busy = json!({ "error": "FILES_UNAVAILABLE", "message": "" });
        mock.fault("POST", "", Reply::Say(503, busy));
        let err = client
            .upload_file("app", Cursor::new(data(10)), 10)
            .await
            .unwrap_err();
        assert!(matches!(err, Error::Api { status: 503, .. }), "{err:?}");
        assert_eq!(mock.log(), ["POST files"]);
    }

    /// More than one segment: the first is a whole 16 MiB, the second is one byte.
    const TWO_SEGMENTS: u64 = FILE_PART_BYTES + 1;

    async fn exporting(data: &[u8]) -> (Client, Arc<Mock>, String) {
        let (client, mock) = rig().await;
        let stored = seal(data);
        let id = hex::encode(file_id(&stored.listed));
        mock.node.lock().unwrap().file = Some(stored);
        (client, mock, id)
    }

    fn stored(mock: &Mock, change: impl FnOnce(&mut Stored)) {
        change(mock.node.lock().unwrap().file.as_mut().unwrap());
    }

    #[tokio::test]
    async fn export_streams_every_segment_to_the_writer() {
        let plain = data(TWO_SEGMENTS);
        let (client, mock, id) = exporting(&plain).await;
        let mut out = Vec::new();
        let done = client.export_file_to("app", &id, &mut out).await.unwrap();
        assert!(out == plain, "the plaintext, byte for byte");
        let sha256: [u8; 32] = Sha256::digest(&plain).into();
        assert_eq!(
            done,
            ExportedFile {
                size: TWO_SEGMENTS,
                sha256
            }
        );
        assert_eq!(
            mock.log(),
            [
                format!("POST {id}/export"),
                format!("GET {id}/segments/0"),
                format!("GET {id}/segments/1")
            ]
        );
        assert!(
            client.export_file("app", &id).await.unwrap() == plain,
            "the in-memory wrapper"
        );
    }

    const RUN_EXPORT: &str = "pipeline-runs/r/export";

    #[tokio::test]
    async fn a_runs_files_are_taken_out_under_one_export() {
        let plain = data(TWO_SEGMENTS);
        let (client, mock, id) = exporting(&plain).await;
        let run = client.export_run("app", "r").await.unwrap();
        assert_eq!(run.missing(), ["gone"]);
        for _ in 0..2 {
            let mut out = Vec::new();
            let done = run.file_to(&id, &mut out).await.unwrap();
            assert!(out == plain, "the plaintext, byte for byte");
            assert_eq!(done.size, TWO_SEGMENTS);
        }
        let segments = [0, 1].map(|k| format!("GET {id}/segments/{k}"));
        let mut want = vec![format!("POST {RUN_EXPORT}")];
        want.extend(segments.iter().chain(&segments).cloned());
        assert_eq!(mock.log(), want);
    }

    #[tokio::test]
    async fn a_node_without_the_run_export_is_asked_file_by_file() {
        let plain = data(10);
        let (client, mock, id) = exporting(&plain).await;
        mock.fault("POST", RUN_EXPORT, Reply::Say(404, Value::Null));
        let run = client.export_run("app", "r").await.unwrap();
        let mut out = Vec::new();
        run.file_to(&id, &mut out).await.unwrap();
        assert_eq!(out, plain);
        assert_eq!(
            mock.log(),
            [
                format!("POST {RUN_EXPORT}"),
                format!("POST {id}/export"),
                format!("GET {id}/segments/0")
            ]
        );
    }

    #[tokio::test]
    async fn a_refused_run_export_is_not_retried_file_by_file() {
        let (client, mock, _id) = exporting(&data(10)).await;
        for (status, code) in [
            (404, "NOT_FOUND"),
            (403, "FORBIDDEN"),
            (409, "RUN_NOT_ENDED"),
            (429, "TOO_MANY_EXPORTS"),
        ] {
            let body = json!({ "error": code, "message": "no" });
            mock.fault("POST", RUN_EXPORT, Reply::Say(status, body));
            let err = client.export_run("app", "r").await.err().unwrap();
            assert_eq!(err.code(), Some(code), "{err}");
        }
        assert_eq!(mock.log(), [(); 4].map(|()| format!("POST {RUN_EXPORT}")));
    }

    #[tokio::test]
    async fn a_file_outside_the_runs_export_is_not_asked_for() {
        let (client, mock, _id) = exporting(&data(10)).await;
        let run = client.export_run("app", "r").await.unwrap();
        let other = "11".repeat(32);
        let mut out = Vec::new();
        let err = run.file_to(&other, &mut out).await.unwrap_err();
        assert!(err.to_string().contains("does not hold"), "{err}");
        assert!(out.is_empty());
        assert_eq!(mock.log(), [format!("POST {RUN_EXPORT}")]);
    }

    #[tokio::test]
    async fn a_tampered_segment_fails_before_any_of_its_bytes_are_written() {
        let plain = data(TWO_SEGMENTS);
        let (client, mock, id) = exporting(&plain).await;
        stored(&mock, |f| f.segments[1][0] ^= 1);
        let mut out = Vec::new();
        client
            .export_file_to("app", &id, &mut out)
            .await
            .unwrap_err();
        assert!(
            out == plain[..FILE_PART_BYTES as usize],
            "only the first segment, which checked out"
        );
        stored(&mock, |f| f.segments[0][0] ^= 1);
        let mut out = Vec::new();
        client
            .export_file_to("app", &id, &mut out)
            .await
            .unwrap_err();
        assert!(out.is_empty(), "nothing of a segment that fails its hash");
    }

    #[tokio::test]
    async fn a_segment_longer_than_the_bound_is_refused_unread() {
        let (client, mock, id) = exporting(&data(TWO_SEGMENTS)).await;
        stored(&mock, |f| f.segments[1] = vec![0; SEGMENT_BYTES + 1]);
        let mut out = Vec::new();
        let err = client
            .export_file_to("app", &id, &mut out)
            .await
            .unwrap_err();
        assert!(err.to_string().contains("longer than"), "{err}");
    }

    #[tokio::test]
    async fn a_wrong_final_hash_fails() {
        let (client, mock, id) = exporting(&data(TWO_SEGMENTS)).await;
        stored(&mock, |f| f.sha256[0] ^= 1);
        let err = client
            .export_file_to("app", &id, &mut Vec::new())
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("not the size and hash it was recorded with"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_wrong_size_fails() {
        let (client, mock, id) = exporting(&data(TWO_SEGMENTS)).await;
        stored(&mock, |f| f.size -= 1);
        client
            .export_file_to("app", &id, &mut Vec::new())
            .await
            .unwrap_err();
    }

    #[tokio::test]
    async fn a_truncated_or_reordered_segment_list_fails() {
        let (client, mock, id) = exporting(&data(TWO_SEGMENTS)).await;
        stored(&mock, |f| f.listed.truncate(1));
        client
            .export_file_to("app", &id, &mut Vec::new())
            .await
            .unwrap_err();
        let (client, mock, id) = exporting(&data(TWO_SEGMENTS)).await;
        stored(&mock, |f| f.listed.reverse());
        let mut out = Vec::new();
        client
            .export_file_to("app", &id, &mut out)
            .await
            .unwrap_err();
        assert!(out.is_empty());
    }

    /// The client trusts no list the node answers: it must hash to the id the caller asked for.
    #[test]
    fn only_the_requested_files_segment_list_is_accepted() {
        let segments = [[1u8; 32], [2u8; 32]];
        let id = calimero_sealed::file::file_id(&segments);
        let requested = hex::encode(id);
        assert!(names_requested_file(&requested, &id, &segments));
        let other = [[3u8; 32]];
        let other_id = calimero_sealed::file::file_id(&other);
        assert!(
            !names_requested_file(&requested, &other_id, &other),
            "another file"
        );
        assert!(
            !names_requested_file(&requested, &id, &segments[..1]),
            "a list that is not the id's"
        );
        assert!(
            !names_requested_file(&hex::encode(other_id), &id, &segments),
            "an id not asked for"
        );
        assert!(!names_requested_file(&requested, &id, &[]), "no segments");
    }

    /// A streamed answer of the whole of `bytes` as one segment, as a node sends it.
    fn streamed_answer(bytes: &[u8]) -> Vec<u8> {
        let piece = calimero_sealed::file::StreamPiece {
            segment: hex::encode(Sha256::digest(bytes)),
            segment_len: bytes.len() as u64,
            offset: 0,
            len: bytes.len() as u64,
        };
        let record = calimero_sealed::file::StreamRecord {
            size: piece.len,
            pieces: vec![piece],
            manifest: None,
        };
        let mut wire = record.head().unwrap();
        wire.extend_from_slice(bytes);
        wire.extend_from_slice(&Sha256::digest(bytes));
        wire
    }

    /// A streamed answer of `bytes[from..to]` of a one-segment file, as a node sends it.
    fn ranged_answer(bytes: &[u8], from: usize, to: usize) -> Vec<u8> {
        let piece = calimero_sealed::file::StreamPiece {
            segment: hex::encode(Sha256::digest(bytes)),
            segment_len: bytes.len() as u64,
            offset: from as u64,
            len: (to - from) as u64,
        };
        let record = calimero_sealed::file::StreamRecord {
            size: piece.len,
            pieces: vec![piece],
            manifest: None,
        };
        let mut wire = record.head().unwrap();
        wire.extend_from_slice(&bytes[from..to]);
        wire.extend_from_slice(&Sha256::digest(&bytes[from..to]));
        wire
    }

    async fn view_stream(
        mock: &Mock,
        client: &Client,
        wire: Vec<u8>,
    ) -> (crate::Result<super::StreamedView>, Vec<u8>) {
        mock.node.lock().unwrap().stream = wire;
        let mut out = Vec::new();
        let got = client
            .view_stream_to("app", "m", &json!({}), None, &mut out)
            .await;
        (got, out)
    }

    #[tokio::test]
    async fn a_streamed_view_is_written_checked_and_proven() {
        let (client, mock) = rig().await;
        let bytes = data(5000);
        let (got, out) = view_stream(&mock, &client, streamed_answer(&bytes)).await;
        let done = got.unwrap();
        assert_eq!((out, done.size), (bytes.clone(), 5000));
        assert_eq!(done.sha256.as_slice(), Sha256::digest(&bytes).as_slice());
    }

    #[tokio::test]
    async fn a_corrupted_segment_and_a_truncated_stream_are_detected_and_nothing_unchecked_is_written(
    ) {
        let (client, mock) = rig().await;
        let wire = streamed_answer(&data(5000));
        let mut corrupt = wire.clone();
        let at = wire.len() - 32 - 100;
        corrupt[at] ^= 1;
        let (got, out) = view_stream(&mock, &client, corrupt).await;
        assert!(got
            .unwrap_err()
            .to_string()
            .contains("not the one the stream lists"));
        assert!(out.is_empty());
        for cut in [10, wire.len() - 33, wire.len() - 1] {
            let (got, out) = view_stream(&mock, &client, wire[..cut].to_vec()).await;
            assert!(
                got.unwrap_err().to_string().contains("before its trailer"),
                "{cut}"
            );
            // A piece is written once checked, so a cut in the trailer leaves the authentic
            // bytes, with the error that says they may not be all.
            let checked = if cut == wire.len() - 1 { 5000 } else { 0 };
            assert_eq!(out.len(), checked, "{cut}");
        }
    }

    #[tokio::test]
    async fn a_corrupted_ranged_piece_is_an_error_not_an_ok() {
        let (client, mock) = rig().await;
        let bytes = data(5000);
        let wire = ranged_answer(&bytes, 100, 200);
        let (got, out) = view_stream(&mock, &client, wire.clone()).await;
        assert_eq!((got.unwrap().size, out), (100, bytes[100..200].to_vec()));
        let mut corrupt = wire.clone();
        let at = wire.len() - 32 - 50;
        corrupt[at] ^= 1;
        let (got, _out) = view_stream(&mock, &client, corrupt).await;
        assert!(got.unwrap_err().to_string().contains("trailer"));
    }

    #[tokio::test]
    async fn a_view_that_answers_a_value_or_is_refused_is_not_a_stream() {
        let (client, mock) = rig().await;
        let mut out = Vec::new();
        for (status, want) in [(200, "a value, not a stream"), (403, "FORBIDDEN")] {
            mock.fault(
                "POST",
                "views",
                Reply::Say(status, json!({ "error": "FORBIDDEN", "message": "no" })),
            );
            let e = client
                .view_stream_to("app", "m", &json!({}), None, &mut out)
                .await
                .unwrap_err();
            assert!(format!("{e:?}").contains(want), "{e:?}");
        }
        assert!(out.is_empty());
    }
}
