//! Reading a view that answers a stream of byte parts, checked as it arrives.

use calimero_sealed::file::{StreamReader, StreamRecord, STREAM_CONTENT_TYPE};
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::Value;
use tokio::io::AsyncWrite;

use super::{retry_unavailable, route, Client, Result};
use crate::files::write_plaintext;
use crate::transport::{api_error, Request, Transport};

/// What a streamed view delivered, as proven by its record and trailer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StreamedView {
    pub size: u64,
    /// SHA-256 of the bytes streamed.
    pub sha256: [u8; 32],
}

impl Client {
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
        let resp = open(self.transport(), req).await?;
        let (size, sha256) = pump(
            resp,
            async |_| Ok(()),
            async |bytes| write_plaintext(&mut *out, bytes).await,
        )
        .await?;
        Ok(StreamedView { size, sha256 })
    }
}

/// The answer to `req` once it is not a refusal, sent again as [`retry_unavailable`] does: a
/// refusal comes before any byte of a stream, so nothing is written twice.
pub(crate) async fn open(t: &Transport, req: Request) -> Result<reqwest::Response> {
    retry_unavailable(|| async {
        let resp = t.send(req.clone()).await?;
        let status = resp.status().as_u16();
        if status >= 400 {
            let v: Value = resp.json().await.unwrap_or(Value::Null);
            return Err(api_error(status, &v));
        }
        Ok(resp)
    })
    .await
}

/// Reads a streamed answer to its end: `on_record` sees the record before any byte, then each run
/// of authentic plaintext goes to `on_bytes` as it is checked; the stream's total length and
/// SHA-256 once it ended whole.
///
/// # Errors
/// The node's refusal, an answer that is not a stream, one that does not check out or ends
/// early, or a failed `on_record` or `on_bytes`.
pub(crate) async fn pump(
    resp: reqwest::Response,
    mut on_record: impl AsyncFnMut(&StreamRecord) -> Result<()>,
    mut on_bytes: impl AsyncFnMut(&[u8]) -> Result<()>,
) -> Result<(u64, [u8; 32])> {
    let status = resp.status().as_u16();
    if status >= 400 {
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        return Err(api_error(status, &v));
    }
    let streamed = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes() == STREAM_CONTENT_TYPE.as_bytes());
    if !streamed {
        return Err(eyre::eyre!("the view answered a value, not a stream").into());
    }
    let (mut reader, mut plaintext, mut seen) = (StreamReader::new(), Vec::new(), false);
    let mut chunks = resp.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        reader.push(&chunk.map_err(eyre::Report::from)?, &mut plaintext)?;
        if let (false, Some(record)) = (seen, reader.record()) {
            on_record(record).await?;
            seen = true;
        }
        on_bytes(&plaintext).await?;
        plaintext.clear();
    }
    Ok(reader.finish()?)
}
