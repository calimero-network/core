//! A view that answers a stream of byte parts, read as it arrives: core's
//! `StreamReader` verifies each piece in Rust and Python iterates the
//! verified bytes, so memory stays at one segment however long the answer.

use calimero_sealed::file::{StreamFault, StreamReader, STREAM_CONTENT_TYPE};
use pyo3::types::{PyBytes, PyIterator};

use super::prelude::*;
use super::sealed::{as_response, collect, header_pairs, recoverable, RawRequest, RawResponse};
use super::{credential, SealedNode};

/// What a request that may answer a stream came back with.
enum Opened {
    Stream(reqwest::Response),
    Whole(RawResponse),
}

/// Where a stream's bytes come from: the node's answer, or (for tests, which
/// have no node) any Python iterator of `bytes`.
enum Source {
    Body(reqwest::Response, Arc<Runtime>),
    Chunks(Py<PyIterator>),
}

/// A streamed answer being verified: `read()` answers each run of
/// authentic bytes as it is checked, then `None`, after which `size` and
/// `sha256` (hex) say what the record and trailer proved.
#[pyclass(name = "VerifiedStream", module = "calimero_client_py._native")]
pub struct PyVerifiedStream {
    source: Source,
    reader: Option<StreamReader>,
    plain: Vec<u8>,
    done: Option<(u64, String)>,
}

/// The `StreamError` (Python's, in `calimero_client_py.stream`) a refusal of
/// the reader stands for; any other failure is a transport error.
fn stream_err(py: Python<'_>, e: eyre::Report) -> PyErr {
    let (code, message) = match e.downcast_ref::<StreamFault>() {
        Some(StreamFault::BadAnswer(m)) => ("BAD_ANSWER", m.clone()),
        Some(StreamFault::Tampered(m)) => ("TAMPERED", m.clone()),
        None => return cloud_err(Error::Transport(e)),
    };
    py.import("calimero_client_py.stream")
        .and_then(|m| m.getattr("StreamError"))
        .and_then(|class| class.call1((code, message)))
        .map_or_else(|e| e, PyErr::from_value)
}

impl PyVerifiedStream {
    fn new(source: Source) -> Self {
        Self {
            source,
            reader: Some(StreamReader::new()),
            plain: Vec::new(),
            done: None,
        }
    }

    /// The next chunk of the answer, `None` at its end.
    fn next_chunk(&mut self, py: Python<'_>) -> PyResult<Option<Vec<u8>>> {
        match &mut self.source {
            Source::Body(resp, runtime) => {
                let runtime = Arc::clone(runtime);
                let chunk = py.detach(|| runtime.block_on(resp.chunk()));
                let chunk = chunk.map_err(|e| cloud_err(Error::Transport(e.into())))?;
                Ok(chunk.map(|b| b.to_vec()))
            }
            Source::Chunks(iter) => match iter.bind(py).clone().next() {
                None => Ok(None),
                Some(chunk) => Ok(Some(chunk?.cast::<PyBytes>()?.as_bytes().to_vec())),
            },
        }
    }
}

impl PyVerifiedStream {
    /// The answer ended: what the record and trailer proved, or the refusal.
    fn finish(&mut self, py: Python<'_>) -> PyResult<()> {
        let reader = self.reader.take().unwrap_or_default();
        let (size, sha256) = reader.finish().map_err(|e| stream_err(py, e))?;
        self.done = Some((size, hex::encode(sha256)));
        Ok(())
    }
}

#[pymethods]
impl PyVerifiedStream {
    /// A stream verified from any iterator of `bytes` chunks, as if each came
    /// off the wire.
    #[staticmethod]
    fn from_chunks(chunks: &Bound<'_, PyAny>) -> PyResult<Self> {
        let iter = chunks.try_iter()?.unbind();
        Ok(Self::new(Source::Chunks(iter)))
    }

    /// The next run of verified bytes, or `None` once the stream ended whole.
    /// Raises `StreamError` for an answer that fails a check or ends early.
    fn read<'py>(&mut self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyBytes>>> {
        loop {
            if !self.plain.is_empty() {
                let bytes = std::mem::take(&mut self.plain);
                return Ok(Some(PyBytes::new(py, &bytes)));
            }
            if self.reader.is_none() {
                return Ok(None);
            }
            let Some(chunk) = self.next_chunk(py)? else {
                self.finish(py)?;
                return Ok(None);
            };
            if let Some(Err(e)) = self
                .reader
                .as_mut()
                .map(|r| r.push(&chunk, &mut self.plain))
            {
                self.reader = None;
                return Err(stream_err(py, e));
            }
        }
    }

    /// The stream's total length, once it ended whole.
    #[getter]
    fn size(&self) -> Option<u64> {
        self.done.as_ref().map(|(size, _)| *size)
    }

    /// SHA-256 (hex) of the bytes streamed, once it ended whole.
    #[getter]
    fn sha256(&self) -> Option<String> {
        self.done.as_ref().map(|(_, sha256)| sha256.clone())
    }
}

#[pymethods]
impl PyCloudClient {
    /// Send one request as `request` does, but leave a streamed answer
    /// (`200`, `application/vnd.calimero.stream`) to be read as it arrives:
    /// `(status, headers, body)` where `body` is a `VerifiedStream` for one,
    /// else the answer's bytes (empty for any other `200`, which is not read).
    #[pyo3(signature = (method, path, headers, body))]
    fn open_stream(
        &self,
        py: Python<'_>,
        method: String,
        path: String,
        headers: Vec<(String, String)>,
        body: Vec<u8>,
    ) -> PyResult<(u16, Vec<(String, String)>, Py<PyAny>)> {
        let req = RawRequest {
            method,
            path,
            headers,
            body,
        };
        let nodes = Arc::clone(&self.nodes);
        let op = async |node: Arc<SealedNode>| {
            let token = credential(nodes.credential(), &node).await;
            open(&node, &req, token.as_deref()).await
        };
        let (rt, n) = (Arc::clone(&self.runtime), Arc::clone(&self.nodes));
        let opened = py
            .detach(move || {
                rt.block_on(async {
                    n.run(op)
                        .await
                        .or_else(|e| as_response(e).map(Opened::Whole))
                })
            })
            .map_err(cloud_err)?;
        Ok(match opened {
            Opened::Stream(resp) => {
                let headers = header_pairs(&resp);
                let source = Source::Body(resp, Arc::clone(&self.runtime));
                let stream = Py::new(py, PyVerifiedStream::new(source))?;
                (200, headers, stream.into_any())
            }
            Opened::Whole(raw) => (
                raw.status,
                raw.headers,
                PyBytes::new(py, &raw.body).into_any().unbind(),
            ),
        })
    }
}

/// `req` sent on `node`'s streaming channel: a stream is left unread, any
/// other answer read whole (but a `200`'s, which is a value to refuse) and
/// held to the client's recovery.
async fn open(node: &SealedNode, req: &RawRequest, token: Option<&str>) -> Result<Opened, Error> {
    let resp = node.open(req, token).await?;
    let status = resp.status().as_u16();
    let streamed = resp
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .is_some_and(|t| t.as_bytes() == STREAM_CONTENT_TYPE.as_bytes());
    if status == 200 && streamed {
        return Ok(Opened::Stream(resp));
    }
    let raw = if status >= 400 {
        collect(resp).await?
    } else {
        RawResponse {
            status,
            headers: header_pairs(&resp),
            body: Vec::new(),
        }
    };
    match recoverable(&raw, false) {
        Some(e) => Err(e),
        None => Ok(Opened::Whole(raw)),
    }
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::body::{Body, Bytes};
    use axum::response::IntoResponse;
    use axum::routing::any;
    use axum::Router;
    use calimero_sealed::file::StreamRecord;
    use calimero_sealed::{intercept, SealedOptions, SealedTransport as Server};
    use tokio::net::TcpListener;

    use super::*;

    const SEGMENT: usize = 1 << 20;
    const PIECES: usize = 64;
    const CHUNK: usize = 64 * 1024;

    /// A node answering a stream of `PIECES` copies of one whole segment,
    /// counting the bytes it has produced; and the client's request for it.
    async fn node(produced: Arc<AtomicUsize>) -> SealedNode {
        let block = vec![7u8; SEGMENT];
        let piece = calimero_sealed::file::StreamPiece {
            segment: hex::encode(calimero_identity::sha256(&block)),
            segment_len: SEGMENT as u64,
            offset: 0,
            len: SEGMENT as u64,
        };
        let record = StreamRecord {
            size: (PIECES * SEGMENT) as u64,
            pieces: vec![piece; PIECES],
            manifest: None,
        };
        let trailer = calimero_identity::sha256(&block.repeat(PIECES));
        let mut parts = vec![Bytes::from(record.head().unwrap())];
        parts.extend((0..PIECES * SEGMENT / CHUNK).map(|_| Bytes::from(block[..CHUNK].to_vec())));
        parts.push(Bytes::copy_from_slice(&trailer));
        let handler = move || {
            let produced = Arc::clone(&produced);
            let body = futures_util::stream::iter(parts.clone()).map(move |part| {
                let _ = produced.fetch_add(part.len(), Ordering::SeqCst);
                Ok::<_, Infallible>(part)
            });
            std::future::ready(
                (
                    [(
                        axum::http::header::CONTENT_TYPE,
                        calimero_sealed::file::STREAM_CONTENT_TYPE,
                    )],
                    Body::from_stream(body),
                )
                    .into_response(),
            )
        };
        let server = Arc::new(Server::generate(&SealedOptions::default()));
        let router = Router::new().route("/{*rest}", any(handler));
        let app = tower::Layer::layer(
            &axum::middleware::from_fn_with_state(Arc::clone(&server), intercept),
            router,
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        drop(tokio::spawn(async move {
            axum::serve(
                listener,
                axum::ServiceExt::<axum::extract::Request>::into_make_service(app),
            )
            .await
            .unwrap();
        }));
        SealedNode::pinned(&url, server.public_key()).unwrap()
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_long_streamed_answer_is_verified_as_it_arrives_in_bounded_memory() {
        let produced = Arc::new(AtomicUsize::new(0));
        let node = node(Arc::clone(&produced)).await;
        let req = RawRequest {
            method: "POST".into(),
            path: "apps/a/views".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        let Ok(Opened::Stream(mut resp)) = open(&node, &req, None).await else {
            panic!("the view did not answer a stream");
        };
        let (mut reader, mut plain) = (StreamReader::new(), Vec::new());
        let (mut yielded, mut produced_at_first, mut peak) = (0, None, 0);
        while let Some(chunk) = resp.chunk().await.unwrap() {
            reader.push(&chunk, &mut plain).unwrap();
            peak = peak.max(plain.len());
            if !plain.is_empty() {
                produced_at_first.get_or_insert(produced.load(Ordering::SeqCst));
            }
            yielded += plain.len();
            plain.clear();
        }
        let (size, _) = reader.finish().unwrap();
        assert_eq!(
            (size as usize, yielded),
            (PIECES * SEGMENT, PIECES * SEGMENT)
        );
        // The first verified bytes arrived while the node had sent a small part of the answer.
        assert!(produced_at_first.unwrap() < PIECES * SEGMENT / 4);
        // And no step held more than a segment and a chunk.
        assert!(peak <= SEGMENT + CHUNK, "{peak}");
    }
}
