//! Calls with a byte body, and the checks a file taken out of the node passes.

use calimero_sealed::file::{file_id, ARGS_HEADER, KEY_HEADER};
use reqwest::header::{HeaderName, HeaderValue};
use reqwest::Method;
use serde_json::Value;
use tokio::io::{AsyncWrite, AsyncWriteExt};

use super::{route, Client, Error, Result};
use crate::transport::Request;
use crate::types::MethodResult;

fn header_value(text: &str) -> Result<HeaderValue> {
    HeaderValue::from_str(text).map_err(|e| Error::Transport(e.into()))
}

/// What an export wrote, as proven against the file's mark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExportedFile {
    pub size: u64,
    /// SHA-256 of the plaintext.
    pub sha256: [u8; 32],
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
    /// Calls `method` of app `app` with `bytes` as the request's byte body (at most
    /// 16 MiB); the node holds them as a file and the method reads its ref.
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
        .header(HeaderName::from_static(ARGS_HEADER), header_value(&args)?)
        .header(HeaderName::from_static(KEY_HEADER), header_value(&key)?);
        route::json(self.transport(), req, None, None, true).await
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex};

    use axum::body::Bytes;
    use axum::extract::State;
    use axum::http::HeaderMap;
    use axum::response::{IntoResponse, Response};
    use axum::routing::any;
    use axum::Router;
    use calimero_sealed::file::stream_wire;
    use calimero_sealed::{intercept, SealedOptions, SealedTransport as Server};
    use serde_json::json;
    use sha2::{Digest, Sha256};
    use tokio::net::TcpListener;

    use super::names_requested_file;
    use crate::{Client, Policy};

    /// The node's side: the bytes `views` answers as a stream, or a status and body said once
    /// (`script`: one for each request, in order); `keys` are the idempotency keys it was sent.
    #[derive(Default)]
    struct Mock {
        stream: Mutex<Vec<u8>>,
        say: Mutex<Option<(u16, serde_json::Value)>>,
        script: Mutex<VecDeque<(u16, serde_json::Value)>>,
        keys: Mutex<Vec<String>>,
    }

    async fn handle(State(mock): State<Arc<Mock>>, headers: HeaderMap, _body: Bytes) -> Response {
        if let Some(key) = headers.get(calimero_sealed::file::KEY_HEADER) {
            mock.keys
                .lock()
                .unwrap()
                .push(key.to_str().unwrap().to_owned());
        }
        let said = mock.script.lock().unwrap().pop_front();
        if let Some((status, v)) = said.or_else(|| mock.say.lock().unwrap().take()) {
            return (
                axum::http::StatusCode::from_u16(status).unwrap(),
                axum::Json(v),
            )
                .into_response();
        }
        let bytes = mock.stream.lock().unwrap().clone();
        (
            [(
                axum::http::header::CONTENT_TYPE,
                calimero_sealed::file::STREAM_CONTENT_TYPE,
            )],
            bytes,
        )
            .into_response()
    }

    /// A client over the sealed channel to a mock node.
    async fn rig() -> (Client, Arc<Mock>) {
        let mock = Arc::new(Mock::default());
        let server = Arc::new(Server::generate(&SealedOptions::default()));
        let router = Router::new()
            .route("/{*rest}", any(handle))
            .with_state(Arc::clone(&mock));
        let app = tower::Layer::layer(
            &axum::middleware::from_fn_with_state(Arc::clone(&server), intercept),
            router,
        );
        let node = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base: url::Url = format!("http://{}/", node.local_addr().unwrap())
            .parse()
            .unwrap();
        drop(tokio::spawn(async move {
            axum::serve(
                node,
                axum::ServiceExt::<axum::extract::Request>::into_make_service(app),
            )
            .await
            .unwrap();
        }));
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

    fn data(len: u64) -> Vec<u8> {
        (0..len).map(|i| (i * 31 % 251) as u8).collect()
    }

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

    async fn view_stream(
        mock: &Mock,
        client: &Client,
        wire: Vec<u8>,
    ) -> (crate::Result<crate::StreamedView>, Vec<u8>) {
        *mock.stream.lock().unwrap() = wire;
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
        let (got, out) = view_stream(
            &mock,
            &client,
            stream_wire(&[(&bytes, 0, bytes.len() as u64)]),
        )
        .await;
        let done = got.unwrap();
        assert_eq!((out, done.size), (bytes.clone(), 5000));
        assert_eq!(done.sha256.as_slice(), Sha256::digest(&bytes).as_slice());
    }

    #[tokio::test]
    async fn a_corrupted_segment_and_a_truncated_stream_are_detected_and_nothing_unchecked_is_written(
    ) {
        let (client, mock) = rig().await;
        let wire = stream_wire(&[(&data(5000), 0, 5000)]);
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
        let wire = stream_wire(&[(&bytes, 100, 100)]);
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
            *mock.say.lock().unwrap() =
                Some((status, json!({ "error": "FORBIDDEN", "message": "no" })));
            let e = client
                .view_stream_to("app", "m", &json!({}), None, &mut out)
                .await
                .unwrap_err();
            assert!(format!("{e:?}").contains(want), "{e:?}");
        }
        assert!(out.is_empty());
    }

    /// A `429` the node answers with `Retry-After: secs`, as `details` says it too.
    fn cap(secs: u64) -> (u16, serde_json::Value) {
        let details = json!({ "retryAfter": secs });
        (
            429,
            json!({ "error": "TOO_MANY_BODIES", "message": "full", "details": details }),
        )
    }

    async fn call(client: &Client) -> crate::Result<crate::types::MethodResult> {
        client
            .call_with_body("app", "put", &json!({}), None, vec![1, 2, 3])
            .await
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_refused_at_a_cap_is_sent_again_with_the_same_key_and_ends_with_the_nodes_answer(
    ) {
        let (client, mock) = rig().await;
        let conflict = (409, json!({ "error": "KEY_BODY_MISMATCH", "message": "m" }));
        mock.script
            .lock()
            .unwrap()
            .extend([cap(1), cap(1), conflict]);
        let e = call(&client).await.unwrap_err();
        assert_eq!(e.code(), Some("KEY_BODY_MISMATCH"), "{e}");
        let keys = mock.keys.lock().unwrap();
        assert_eq!(keys.len(), 3);
        assert!(keys.iter().all(|k| *k == keys[0]), "{keys:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn a_body_refused_at_a_cap_for_good_gives_up_with_the_nodes_error() {
        let (client, mock) = rig().await;
        mock.script.lock().unwrap().extend((0..9).map(|_| cap(1)));
        let e = call(&client).await.unwrap_err();
        assert_eq!(e.code(), Some("TOO_MANY_BODIES"), "{e}");
        assert_eq!(mock.keys.lock().unwrap().len(), crate::CAP_TRIES as usize);
    }

    #[tokio::test(start_paused = true)]
    async fn a_quota_429_is_not_sent_again() {
        let (client, mock) = rig().await;
        let quota = (
            429,
            json!({ "error": "TOO_MANY_UNUSED_BODIES", "message": "m" }),
        );
        mock.script.lock().unwrap().extend([quota, cap(1)]);
        let e = call(&client).await.unwrap_err();
        assert_eq!(e.code(), Some("TOO_MANY_UNUSED_BODIES"), "{e}");
        assert_eq!(mock.keys.lock().unwrap().len(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_refused_at_a_share_is_opened_again_and_written_once() {
        let (client, mock) = rig().await;
        let bytes = data(5000);
        *mock.stream.lock().unwrap() = stream_wire(&[(&bytes, 0, bytes.len() as u64)]);
        mock.script.lock().unwrap().extend([cap(1), cap(1)]);
        let mut out = Vec::new();
        let done = client
            .view_stream_to("app", "m", &json!({}), None, &mut out)
            .await
            .unwrap();
        assert_eq!((out, done.size), (bytes, 5000));
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_refused_past_the_bound_or_by_a_quota_is_the_nodes_error() {
        let (client, mock) = rig().await;
        let mut out = Vec::new();
        mock.script.lock().unwrap().extend((0..9).map(|_| cap(1)));
        let e = client
            .view_stream_to("app", "m", &json!({}), None, &mut out)
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("TOO_MANY_BODIES"), "{e}");
        assert_eq!(
            mock.script.lock().unwrap().len(),
            9 - crate::CAP_TRIES as usize
        );
        mock.script.lock().unwrap().clear();
        let quota = (429, json!({ "error": "RATE_LIMITED", "message": "m" }));
        mock.script.lock().unwrap().extend([quota, cap(1)]);
        let e = client
            .view_stream_to("app", "m", &json!({}), None, &mut out)
            .await
            .unwrap_err();
        assert_eq!(e.code(), Some("RATE_LIMITED"), "{e}");
        assert_eq!(mock.script.lock().unwrap().len(), 1);
        assert!(out.is_empty());
    }
}
