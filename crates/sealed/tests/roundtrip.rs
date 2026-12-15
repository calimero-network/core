//! The client and server halves against each other over real TCP.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};

use axum::body::Bytes;
use axum::extract::Request;
use axum::http::{HeaderMap, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::sse::{Event, Sse};
use axum::response::IntoResponse;
use axum::routing::{any, get};
use axum::Extension;
use axum::Router;
use calimero_sealed::client::{SealedTransport as Client, StaleTransportKey};
use calimero_sealed::{
    intercept, LowOrder, PeerKey, PeerProofKey, SealedOptions, SealedSession, SealedTransport,
};
use curve25519_dalek::montgomery::MontgomeryPoint;
use futures_util::StreamExt;
use ring::hkdf;
use url::Url;

async fn echo(method: Method, uri: Uri, headers: HeaderMap, body: Bytes) -> impl IntoResponse {
    let auth = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    axum::Json(serde_json::json!({
        "method": method.as_str(),
        "path": uri.path(),
        "auth": auth,
        "origin": headers.get("origin").and_then(|v| v.to_str().ok()),
        "forwardedHost": headers.get("x-forwarded-host").and_then(|v| v.to_str().ok()),
        "body": String::from_utf8_lossy(&body),
    }))
}

async fn events() -> impl IntoResponse {
    let stream = futures_util::stream::iter(
        (0..3).map(|i| Ok::<_, std::convert::Infallible>(Event::default().data(format!("e{i}")))),
    );
    Sse::new(stream)
}

/// Which node the opened request says is calling.
async fn caller(peer: Option<Extension<PeerKey>>) -> impl IntoResponse {
    axum::Json(serde_json::json!({
        "peer": peer.map(|Extension(PeerKey(key))| hex::encode(key)),
    }))
}

/// Which sealed session the opened request says it came in.
async fn session(session: Option<Extension<SealedSession>>) -> impl IntoResponse {
    axum::Json(serde_json::json!({
        "session": session.map(|Extension(SealedSession(id))| hex::encode(id)),
    }))
}

/// How many times `/once/{tag}` ran, by tag.
static ONCE_RUNS: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// A write that must run once: records each run under its tag.
async fn once(axum::extract::Path(tag): axum::extract::Path<String>) -> impl IntoResponse {
    ONCE_RUNS.lock().unwrap().push(tag);
    StatusCode::CREATED
}

fn runs_of(tag: &str) -> usize {
    ONCE_RUNS
        .lock()
        .unwrap()
        .iter()
        .filter(|t| *t == tag)
        .count()
}

/// Attests a key known in advance.
#[derive(Debug)]
struct Known([u8; 32]);

impl calimero_sealed::client::Attest for Known {
    fn attest_transport_key<'a>(
        &'a self,
        _http: &'a reqwest::Client,
        _api_url: &'a Url,
    ) -> futures_util::future::BoxFuture<'a, eyre::Result<[u8; 32]>> {
        Box::pin(async move { Ok(self.0) })
    }
}

/// The cluster's peer proof key, as every node of a test cluster derives it.
fn cluster_proof() -> PeerProofKey {
    PeerProofKey::new([9; 32])
}

/// A node of the test cluster: it knows the cluster's peer proof key.
fn cluster_node() -> SealedOptions {
    SealedOptions {
        peer_proof: Some(cluster_proof()),
        ..SealedOptions::default()
    }
}

/// The `x-calimero-peer-proof` header a node of the test cluster sends with
/// the identified handshake `body`, built from the wire format alone.
fn peer_proof(body: &[u8]) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let key = ring::hmac::Key::new(ring::hmac::HMAC_SHA256, &[9; 32]);
    let message = [
        &b"calimero.sealed.peer-proof.v1\0"[..],
        &secs.to_be_bytes(),
        body,
    ]
    .concat();
    format!("{secs}.{}", hex::encode(ring::hmac::sign(&key, &message)))
}

async fn serve(options: SealedOptions) -> (Url, Arc<SealedTransport>, tokio::task::JoinHandle<()>) {
    let (url, transport, _seen, handle) = serve_recorded(options, false).await;
    (url, transport, handle)
}

/// Every envelope request that reached the node: its path and the status it
/// was answered.
type Seen = Arc<Mutex<Vec<(String, u16)>>>;

/// [`serve`], recording what reaches the envelope's paths, and answering the
/// current paths `404` as a node of 1.0.0-rc.24 or earlier (which served only
/// `/sealed/v2/handshake` and `/sealed/v2`) did when `predates` says so.
async fn serve_recorded(
    options: SealedOptions,
    predates: bool,
) -> (Url, Arc<SealedTransport>, Seen, tokio::task::JoinHandle<()>) {
    let transport = Arc::new(SealedTransport::generate(&options));
    let app = Router::new()
        .route("/events", get(events))
        .route("/caller", get(caller))
        .route("/session", get(session))
        .route("/once/{tag}", axum::routing::post(once))
        .route("/{*rest}", any(echo));
    // The envelope wraps the router from outside, so an opened request is routed afresh.
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&transport), intercept),
        app,
    );
    let seen = Seen::default();
    let record = Arc::clone(&seen);
    let app = tower::Layer::layer(
        &axum::middleware::from_fn(move |request: Request, next: Next| {
            let record = Arc::clone(&record);
            async move {
                let path = request.uri().path().to_owned();
                if !path.starts_with("/sealed") {
                    return next.run(request).await;
                }
                let response = if predates && (path == "/sealed/handshake" || path == "/sealed") {
                    StatusCode::NOT_FOUND.into_response()
                } else {
                    next.run(request).await
                };
                record
                    .lock()
                    .unwrap()
                    .push((path, response.status().as_u16()));
                response
            }
        }),
        app,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::ServiceExt::<axum::extract::Request>::into_make_service(app),
        )
        .await
        .unwrap();
    });
    (
        format!("http://{addr}/").parse().unwrap(),
        transport,
        seen,
        handle,
    )
}

/// Two requests through `client`, each answered by the node as sent.
async fn two_requests(client: &Client, http: &reqwest::Client, url: &Url) {
    for i in 0..2 {
        let req = http
            .post(url.join("apps/x/intents").unwrap())
            .body(format!("hello {i}"))
            .build()
            .unwrap();
        let resp = client.execute(req).await.unwrap();
        assert_eq!(resp.status(), 200);
        let v: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(
            (&v["path"], &v["body"]),
            (&"/apps/x/intents".into(), &format!("hello {i}").into())
        );
    }
}

fn seen(path: &str, status: u16) -> (String, u16) {
    (path.to_owned(), status)
}

#[tokio::test]
async fn a_session_opens_at_the_current_paths() {
    let (url, transport, record, _h) = serve_recorded(SealedOptions::default(), false).await;
    let http = reqwest::Client::new();
    let client = Client::with_key(url.clone(), http.clone(), transport.public_key());
    two_requests(&client, &http, &url).await;
    assert_eq!(
        *record.lock().unwrap(),
        [
            seen("/sealed/handshake", 200),
            seen("/sealed", 200),
            seen("/sealed", 200),
        ]
    );
}

/// A node of 1.0.0-rc.24 or earlier served only `/sealed/v2/handshake` and
/// `/sealed/v2`: the client no longer falls back to them, and says the node
/// refused the handshake.
#[tokio::test]
async fn a_client_does_not_fall_back_to_the_v2_paths() {
    let (url, transport, record, _h) = serve_recorded(SealedOptions::default(), true).await;
    let http = reqwest::Client::new();
    let client = Client::with_key(url.clone(), http.clone(), transport.public_key());
    let req = http
        .post(url.join("apps/x/intents").unwrap())
        .build()
        .unwrap();
    let err = client.execute(req).await.unwrap_err();
    assert_eq!(
        err.downcast_ref::<calimero_sealed::client::SealedRefusal>()
            .map(|refusal| refusal.status),
        Some(404),
        "{err:#}"
    );
    assert_eq!(*record.lock().unwrap(), [seen("/sealed/handshake", 404)]);
}

/// The envelope serves only `/sealed/handshake` and `/sealed`: the v2 paths of
/// 1.0.0-rc.29 and earlier pass by it to the router like any other path, and a
/// node that seals everything refuses them as unsealed requests.
#[tokio::test]
async fn the_v2_paths_are_not_the_envelopes() {
    let http = reqwest::Client::new();
    let (url, _transport, _h) = serve(SealedOptions::default()).await;
    for (path, status) in [
        ("sealed/handshake", 400),
        ("sealed", 400),
        // The test router echoes every other path.
        ("sealed/v2/handshake", 200),
        ("sealed/v2", 200),
    ] {
        // Malformed bodies: the envelope refuses them; the router echoes them.
        let r = http
            .post(url.join(path).unwrap())
            .body(vec![2u8])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), status, "{path}");
        assert!(!r.headers().contains_key("deprecation"), "{path}");
    }
    let (url, _transport, _h) = serve(SealedOptions {
        required: true,
        ..SealedOptions::default()
    })
    .await;
    for path in ["sealed/v2/handshake", "sealed/v2"] {
        let r = http
            .post(url.join(path).unwrap())
            .body(vec![2u8])
            .send()
            .await
            .unwrap();
        assert_eq!(r.status(), 403, "{path}");
    }
}

#[tokio::test]
async fn request_and_response_round_trip() {
    let (url, transport, _h) = serve(SealedOptions::default()).await;
    let http = reqwest::Client::new();
    let client = Client::with_key(url.clone(), http.clone(), transport.public_key());
    for i in 0..3 {
        let req = http
            .post(url.join("apps/x/intents").unwrap())
            .header("authorization", "Bearer secret-token")
            .body(format!("hello {i}"))
            .build()
            .unwrap();
        let resp = client.execute(req).await.unwrap();
        assert_eq!(resp.status(), 200);
        let v: serde_json::Value = resp.json().await.unwrap();
        assert_eq!(v["path"], "/apps/x/intents");
        assert_eq!(v["auth"], "Bearer secret-token");
        assert_eq!(v["body"], format!("hello {i}"));
    }
}

#[tokio::test]
async fn event_stream_opens_frame_by_frame() {
    let (url, transport, _h) = serve(SealedOptions::default()).await;
    let http = reqwest::Client::new();
    let client = Client::with_key(url.clone(), http.clone(), transport.public_key());
    let req = http.get(url.join("events").unwrap()).build().unwrap();
    let resp = client.execute(req).await.unwrap();
    let mut body = String::new();
    let mut stream = resp.bytes_stream();
    while let Some(chunk) = stream.next().await {
        body.push_str(&String::from_utf8_lossy(&chunk.unwrap()));
    }
    assert!(
        body.contains("data: e0") && body.contains("data: e2"),
        "{body}"
    );
}

#[tokio::test]
async fn a_wrong_key_is_reported_stale() {
    let (url, _transport, _h) = serve(SealedOptions::default()).await;
    let http = reqwest::Client::new();
    let client = Client::with_key(url.clone(), http.clone(), [9; 32]);
    let req = http.get(url.join("x").unwrap()).build().unwrap();
    let err = client.execute(req).await.unwrap_err();
    assert!(err.downcast_ref::<StaleTransportKey>().is_some(), "{err:?}");
}

#[tokio::test]
async fn required_mode_refuses_plain_requests() {
    let options = SealedOptions {
        required: true,
        unsealed_paths: vec!["/attestation".into()],
        handshakes_per_second: None,
        peer_proof: None,
    };
    let (url, _transport, _h) = serve(options).await;
    let plain = reqwest::get(url.join("apps/x/intents").unwrap())
        .await
        .unwrap();
    assert_eq!(plain.status(), 403);
    let allowed = reqwest::get(url.join("attestation").unwrap())
        .await
        .unwrap();
    assert_eq!(allowed.status(), 200);
}

/// A relay between client and node may set the outer Origin and X-Forwarded-Host;
/// the node never reads them as the sealed request's.
#[tokio::test]
async fn a_relay_cannot_choose_the_origin_the_node_reads() {
    let (url, transport, _h) = serve(SealedOptions::default()).await;
    // A relay that forwards every request, adding its own outer headers.
    let upstream = url.clone();
    let relay = Router::new().route(
        "/{*rest}",
        any(
            move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
                let upstream = upstream.clone();
                async move {
                    let mut req = reqwest::Client::new()
                        .request(
                            method,
                            upstream.join(uri.path().trim_start_matches('/')).unwrap(),
                        )
                        .header("origin", "https://evil.example")
                        .header("x-forwarded-host", "evil.example")
                        .body(body);
                    for (name, value) in &headers {
                        if name != "host" && name != "content-length" {
                            req = req.header(name, value);
                        }
                    }
                    let resp = req.send().await.unwrap();
                    let status = resp.status();
                    let headers = resp.headers().clone();
                    let bytes = resp.bytes().await.unwrap();
                    let mut out = (status, bytes).into_response();
                    for (name, value) in &headers {
                        if name != "content-length" && name != "transfer-encoding" {
                            let _prev = out.headers_mut().insert(name, value.clone());
                        }
                    }
                    out
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let relay_url: Url = format!("http://{}/", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let _relay = tokio::spawn(async move { axum::serve(listener, relay).await.unwrap() });

    let http = reqwest::Client::new();
    let client = Client::with_key(relay_url.clone(), http.clone(), transport.public_key());
    let req = http
        .post(relay_url.join("apps/x/intents").unwrap())
        .body("hi")
        .build()
        .unwrap();
    let resp = client.execute(req).await.unwrap();
    assert_eq!(resp.status(), 200);
    let v: serde_json::Value = resp.json().await.unwrap();
    assert_eq!(v["origin"], serde_json::Value::Null, "{v}");
    assert_eq!(v["forwardedHost"], serde_json::Value::Null, "{v}");
}

/// POST `len` bytes to the envelope over a raw connection the way many clients
/// do (Python's, curl without `Expect`): the whole body first, and only then
/// read the answer. Answers the status line and the body, or the error that
/// sending or reading met.
async fn post_whole_then_read(url: &Url, len: usize, chunked: bool) -> std::io::Result<String> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let mut stream =
        tokio::net::TcpStream::connect((url.host_str().unwrap(), url.port().unwrap())).await?;
    let framing = if chunked {
        "transfer-encoding: chunked".to_owned()
    } else {
        format!("content-length: {len}")
    };
    let head = format!(
        "POST /sealed HTTP/1.1\r\nhost: node\r\n\
         content-type: application/vnd.calimero.sealed\r\n{framing}\r\n\r\n"
    );
    stream.write_all(head.as_bytes()).await?;
    // A version byte, then zeros: an envelope naming a session no node holds.
    let mut piece = vec![0u8; 1 << 20];
    piece[0] = 2;
    let mut sent = 0;
    while sent < len {
        let n = piece.len().min(len - sent);
        if chunked {
            stream.write_all(format!("{n:x}\r\n").as_bytes()).await?;
        }
        stream.write_all(&piece[..n]).await?;
        if chunked {
            stream.write_all(b"\r\n").await?;
        }
        piece[0] = 0;
        sent += n;
    }
    if chunked {
        stream.write_all(b"0\r\n\r\n").await?;
    }
    let mut answer = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = stream.read(&mut buf).await?;
        answer.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&answer);
        // One small JSON refusal: the answer is complete once its body closes.
        if n == 0 || text.contains("\r\n\r\n") && text.trim_end().ends_with('}') {
            return Ok(text.into_owned());
        }
    }
}

/// merobox's 100 and 250 MiB blob uploads met a closed connection instead of
/// the 413 the node had sent: it answered at once and closed with the body
/// unread, and that reset threw the answer away before the client, still
/// sending, read it.
#[tokio::test]
async fn a_request_past_the_cap_is_answered_after_it_is_sent() {
    let (url, _transport, _h) = serve(SealedOptions::default()).await;
    let cap = calimero_sealed::server::MAX_SEALED_BYTES;
    for len in [cap + 1, 100 << 20] {
        let answer = post_whole_then_read(&url, len, false)
            .await
            .unwrap_or_else(|e| panic!("{len} bytes declared: no answer: {e}"));
        assert!(answer.starts_with("HTTP/1.1 413"), "{answer}");
        assert!(
            answer.contains(r#""code":"too_large""#) && answer.contains("64 MiB"),
            "{answer}"
        );
    }
    // Chunked, the length is unknown up front; the session is refused at its
    // first bytes and the rest read past the cap all the same.
    let answer = post_whole_then_read(&url, 100 << 20, true)
        .await
        .unwrap_or_else(|e| panic!("chunked: no answer: {e}"));
    assert!(answer.starts_with("HTTP/1.1 4"), "{answer}");
}

/// A node calling a peer proves its own transport key (Noise IK), and every
/// request of that session names it; an anonymous session names nobody.
#[tokio::test]
async fn an_identified_session_names_its_caller() {
    let (url, transport, _h) = serve(cluster_node()).await;
    let http = reqwest::Client::new();
    let me = SealedTransport::generate(&SealedOptions::default());
    let peer = Client::identified_as(
        url.clone(),
        http.clone(),
        Arc::new(Known(transport.public_key())),
        me.static_key(),
        cluster_proof(),
    );
    for _ in 0..2 {
        let req = http.get(url.join("caller").unwrap()).build().unwrap();
        let v: serde_json::Value = peer.execute(req).await.unwrap().json().await.unwrap();
        assert_eq!(v["peer"], hex::encode(me.public_key()));
    }

    let anonymous = Client::with_key(url.clone(), http.clone(), transport.public_key());
    let req = http.get(url.join("caller").unwrap()).build().unwrap();
    let v: serde_json::Value = anonymous.execute(req).await.unwrap().json().await.unwrap();
    assert_eq!(v["peer"], serde_json::Value::Null);
}

/// A static key the caller does not hold cannot be claimed: the handshake
/// fails, so no session names it.
#[tokio::test]
async fn an_identified_handshake_with_another_nodes_key_is_refused() {
    let (url, transport, _h) = serve(SealedOptions::default()).await;
    let http = reqwest::Client::new();
    // An IK message 1 built with one static key, its sealed static key swapped
    // for another node's: the responder cannot open it.
    let other = SealedTransport::generate(&SealedOptions::default());
    let mut noise = snow::Builder::new("Noise_IK_25519_AESGCM_SHA256".parse().unwrap())
        .prologue(b"calimero/sealed-http/v2")
        .unwrap()
        .local_private_key(&[7; 32])
        .unwrap()
        .remote_public_key(&transport.public_key())
        .unwrap()
        .build_initiator()
        .unwrap();
    let mut message_1 = vec![0u8; 96];
    let len = noise.write_message(&[], &mut message_1).unwrap();
    message_1.truncate(len);
    message_1[32..64].copy_from_slice(&other.public_key());
    let body = [&[3u8][..], &transport.public_key(), &message_1].concat();
    let r = http
        .post(url.join("sealed/handshake").unwrap())
        .body(body)
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 400);
}

/// Anonymous handshakes past their limit are refused `503`, and a peer still
/// opens its identified session while they go on: the two draw on separate
/// budgets.
#[tokio::test]
async fn a_flood_of_anonymous_handshakes_leaves_peers_their_own() {
    let (url, transport, _h) = serve(cluster_node()).await;
    let http = reqwest::Client::new();
    let handshake = url.join("sealed/handshake").unwrap();
    // Well-formed NK requests whose ephemeral key is zero: charged, then refused.
    let flood = [&[2u8][..], &transport.public_key(), &[0u8; 48]].concat();
    let (refused_tx, mut refused) = tokio::sync::watch::channel(false);
    let flooders: Vec<_> = (0..8)
        .map(|_| {
            let (http, handshake, flood, refused_tx) = (
                http.clone(),
                handshake.clone(),
                flood.clone(),
                refused_tx.clone(),
            );
            tokio::spawn(async move {
                loop {
                    let r = http
                        .post(handshake.clone())
                        .body(flood.clone())
                        .send()
                        .await;
                    if r.is_ok_and(|r| r.status() == 503) {
                        let _sent = refused_tx.send(true);
                    }
                }
            })
        })
        .collect();
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        refused.wait_for(|refused| *refused),
    )
    .await
    .expect("anonymous handshakes are limited")
    .unwrap();

    // One identified handshake, sent once (the client would retry a `503`).
    let mut noise = snow::Builder::new("Noise_IK_25519_AESGCM_SHA256".parse().unwrap())
        .prologue(b"calimero/sealed-http/v2")
        .unwrap()
        .local_private_key(&[7; 32])
        .unwrap()
        .remote_public_key(&transport.public_key())
        .unwrap()
        .build_initiator()
        .unwrap();
    let mut message_1 = vec![0u8; 96];
    let len = noise.write_message(&[], &mut message_1).unwrap();
    message_1.truncate(len);
    let body = [&[3u8][..], &transport.public_key(), &message_1].concat();
    let r = http
        .post(handshake)
        .header("x-calimero-peer-proof", peer_proof(&body))
        .body(body)
        .send()
        .await
        .unwrap();
    for flooder in flooders {
        flooder.abort();
    }
    assert_eq!(r.status(), 200);
}

/// Floods `handshake` with `body` from eight tasks until the node refuses
/// one `503`, and leaves them running.
async fn flood(
    http: &reqwest::Client,
    handshake: &Url,
    body: Vec<u8>,
) -> Vec<tokio::task::JoinHandle<()>> {
    let (refused_tx, mut refused) = tokio::sync::watch::channel(false);
    let flooders = (0..8)
        .map(|_| {
            let (http, handshake, body, refused_tx) = (
                http.clone(),
                handshake.clone(),
                body.clone(),
                refused_tx.clone(),
            );
            tokio::spawn(async move {
                loop {
                    let r = http.post(handshake.clone()).body(body.clone()).send().await;
                    if r.is_ok_and(|r| r.status() == 503) {
                        let _sent = refused_tx.send(true);
                    }
                }
            })
        })
        .collect();
    tokio::time::timeout(
        std::time::Duration::from_secs(30),
        refused.wait_for(|refused| *refused),
    )
    .await
    .expect("handshakes are limited")
    .unwrap();
    flooders
}

/// A stranger cannot spend the peers' handshake budget by sending the
/// identified version byte: without the cluster's peer proof its handshakes
/// draw on the anonymous budget, and a real peer still opens its session.
/// Regression for a stranger's `0x03` and 96 zero bytes draining the peers'
/// bucket, which broke every node-to-node channel within an hour.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_strangers_identified_handshakes_leaves_peers_their_own() {
    let (url, transport, _h) = serve(cluster_node()).await;
    let http = reqwest::Client::new();
    let handshake = url.join("sealed/handshake").unwrap();
    let body = [&[3u8][..], &transport.public_key(), &[0u8; 96]].concat();
    let flooders = flood(&http, &handshake, body).await;

    let me = SealedTransport::generate(&SealedOptions::default());
    let peer = Client::identified_as(
        url.clone(),
        http.clone(),
        Arc::new(Known(transport.public_key())),
        me.static_key(),
        cluster_proof(),
    );
    let req = http.get(url.join("caller").unwrap()).build().unwrap();
    // Without its own retries: a refused handshake is the failure under test.
    let outcome =
        tokio::time::timeout(std::time::Duration::from_millis(900), peer.execute(req)).await;
    for flooder in flooders {
        flooder.abort();
    }
    assert_eq!(
        outcome
            .expect("opened without waiting on a busy bucket")
            .unwrap()
            .status(),
        200
    );
}

/// One client flooding anonymous handshakes does not keep an honest
/// anonymous client from opening its session.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_flood_of_anonymous_handshakes_leaves_an_honest_client_its_session() {
    let (url, transport, _h) = serve(SealedOptions::default()).await;
    let http = reqwest::Client::new();
    let handshake = url.join("sealed/handshake").unwrap();
    let body = [&[2u8][..], &transport.public_key(), &[0u8; 48]].concat();
    let flooders = flood(&http, &handshake, body).await;

    let honest = Client::with_key(url.clone(), http.clone(), transport.public_key());
    let req = http.get(url.join("caller").unwrap()).build().unwrap();
    let outcome = honest.execute(req).await.map(|r| r.status());
    for flooder in flooders {
        flooder.abort();
    }
    assert_eq!(outcome.unwrap(), 200);
}

/// An anonymous handshake whose key is zero: the node charges it, then refuses
/// it `400` once it does the work, so `400` means admitted and `503` refused.
fn garbage_handshake(transport: &SealedTransport) -> Vec<u8> {
    [&[2u8][..], &transport.public_key(), &[0u8; 48]].concat()
}

/// Posts `body` to `handshake`, with `cookie` if given: the status and the
/// cookie the answer carries.
async fn post_handshake(
    http: &reqwest::Client,
    handshake: &Url,
    body: &[u8],
    cookie: Option<&str>,
) -> (u16, Option<String>) {
    let mut request = http.post(handshake.clone()).body(body.to_vec());
    if let Some(cookie) = cookie {
        request = request.header("x-calimero-handshake-cookie", cookie);
    }
    let response = request.send().await.unwrap();
    let cookie = response
        .headers()
        .get("x-calimero-handshake-cookie")
        .map(|value| value.to_str().unwrap().to_owned());
    (response.status().as_u16(), cookie)
}

/// The status of `body` sent as a client does: answered with a cookie if the
/// node asks for one.
async fn post_answering_cookie(http: &reqwest::Client, handshake: &Url, body: &[u8]) -> u16 {
    match post_handshake(http, handshake, body, None).await {
        (_, Some(cookie)) => post_handshake(http, handshake, body, Some(&cookie)).await.0,
        (status, None) => status,
    }
}

/// A node whose anonymous budget is 20 a second, burst 40, and 38
/// handshakes already past it: under half its burst by nine tenths of a
/// second of refill, with two tokens left, which each test below spends at
/// most one of. Where the refill itself is the point, the unit tests in
/// `server.rs` set the clock.
async fn node_under_load() -> (Url, Arc<SealedTransport>, reqwest::Client, Url) {
    let (url, transport, _h) = serve(SealedOptions {
        handshakes_per_second: Some(20),
        ..SealedOptions::default()
    })
    .await;
    let http = reqwest::Client::new();
    let handshake = url.join("sealed/handshake").unwrap();
    for i in 0..38u8 {
        let mut body = garbage_handshake(&transport);
        body.push(i);
        assert_eq!(post_answering_cookie(&http, &handshake, &body).await, 400);
    }
    (url, transport, http, handshake)
}

/// Below its load threshold a node answers a handshake as it always did: no
/// cookie, no second round trip.
#[tokio::test]
async fn below_its_load_threshold_a_node_asks_for_no_cookie() {
    let (url, transport, _h) = serve(SealedOptions::default()).await;
    let http = reqwest::Client::new();
    let handshake = url.join("sealed/handshake").unwrap();
    for i in 0..50u8 {
        let mut body = garbage_handshake(&transport);
        body.push(i);
        assert_eq!(
            post_handshake(&http, &handshake, &body, None).await,
            (400, None)
        );
    }
}

/// Under load a handshake with no cookie is answered with one, and spends
/// nothing: a spray of them leaves the budget for the clients that answer.
#[tokio::test]
async fn under_load_a_handshake_without_a_cookie_is_answered_with_one_and_costs_nothing() {
    let (_url, transport, http, handshake) = node_under_load().await;
    let body = garbage_handshake(&transport);
    let (status, cookie) = post_handshake(&http, &handshake, &body, None).await;
    assert_eq!(status, 503);
    let cookie = cookie.expect("a cookie");

    for i in 0..30u8 {
        let mut other = body.clone();
        other.push(i);
        assert_eq!(post_handshake(&http, &handshake, &other, None).await.0, 503);
    }
    let (status, _) = post_handshake(&http, &handshake, &body, Some(&cookie)).await;
    assert_eq!(status, 400, "admitted: the spray spent no tokens");
}

/// A cookie answers the handshake it was issued for, once.
#[tokio::test]
async fn a_cookie_is_bound_to_its_handshake_and_spent_by_it() {
    let (_url, transport, http, handshake) = node_under_load().await;
    let body = garbage_handshake(&transport);
    let mut other = body.clone();
    other.push(1);

    let cookie = post_handshake(&http, &handshake, &body, None)
        .await
        .1
        .unwrap();
    let (status, fresh) = post_handshake(&http, &handshake, &other, Some(&cookie)).await;
    assert_eq!(
        (status, fresh.is_some()),
        (503, true),
        "another handshake's cookie"
    );

    assert_eq!(
        post_handshake(&http, &handshake, &body, Some(&cookie))
            .await
            .0,
        400
    );
    let (status, fresh) = post_handshake(&http, &handshake, &body, Some(&cookie)).await;
    assert_eq!(
        (status, fresh.is_some()),
        (503, true),
        "a cookie sent again"
    );
}

/// A client that is asked for a cookie sends it at once with the same
/// handshake, so it opens its session without the pause a `busy` costs.
#[tokio::test]
async fn a_client_answers_a_cookie_at_once() {
    let (url, transport, http, _handshake) = node_under_load().await;
    let asked = transport.metrics().cookie_replies.load(Ordering::Relaxed);
    let client = Client::with_key(url.clone(), http.clone(), transport.public_key());
    let req = http.get(url.join("caller").unwrap()).build().unwrap();
    let outcome = tokio::time::timeout(std::time::Duration::from_millis(900), client.execute(req))
        .await
        .expect("opened without waiting out a busy");
    assert_eq!(outcome.unwrap().status(), 200);
    let after = transport.metrics().cookie_replies.load(Ordering::Relaxed);
    assert_eq!(
        after,
        asked + 1,
        "the node asked for a cookie and got it back"
    );
}

/// A cookie is spent by a handshake the node admits, not by one it refuses
/// `busy` for want of a token: sent again once a token is back it still works.
#[tokio::test]
async fn a_cookie_refused_for_want_of_a_token_is_not_spent() {
    let (url, transport, _h) = serve(SealedOptions {
        handshakes_per_second: Some(2),
        ..SealedOptions::default()
    })
    .await;
    let http = reqwest::Client::new();
    let handshake = url.join("sealed/handshake").unwrap();
    for i in 0..4u8 {
        let mut body = garbage_handshake(&transport);
        body.push(i);
        let status = post_answering_cookie(&http, &handshake, &body).await;
        assert_eq!(status, 400);
    }
    let body = garbage_handshake(&transport);
    let cookie = post_handshake(&http, &handshake, &body, None)
        .await
        .1
        .unwrap();
    let (status, fresh) = post_handshake(&http, &handshake, &body, Some(&cookie)).await;
    assert_eq!((status, fresh), (503, None), "no token left");

    tokio::time::sleep(std::time::Duration::from_millis(600)).await;
    assert_eq!(
        post_handshake(&http, &handshake, &body, Some(&cookie))
            .await
            .0,
        400
    );
}

/// An identified handshake without the cluster's peer proof is anonymous
/// whatever its version byte says: under load it is asked for a cookie.
#[tokio::test]
async fn an_unproven_identified_handshake_is_asked_for_a_cookie_under_load() {
    let (_url, transport, http, handshake) = node_under_load().await;
    let body = [&[3u8][..], &transport.public_key(), &[0u8; 96]].concat();
    let (status, cookie) = post_handshake(&http, &handshake, &body, None).await;
    assert_eq!((status, cookie.is_some()), (503, true));
}

/// A cookie from a window gone by, or one that is no cookie at all, is
/// answered with a fresh one.
#[tokio::test]
async fn an_expired_or_forged_cookie_is_answered_with_a_fresh_one() {
    let (_url, transport, http, handshake) = node_under_load().await;
    let body = garbage_handshake(&transport);
    let cookie = post_handshake(&http, &handshake, &body, None)
        .await
        .1
        .unwrap();
    let (_, mac) = cookie.split_once('.').unwrap();
    for forged in [format!("1.{mac}"), format!("garbage.{mac}"), "x".to_owned()] {
        let (status, fresh) = post_handshake(&http, &handshake, &body, Some(&forged)).await;
        assert_eq!((status, fresh.is_some()), (503, true), "{forged}");
    }
}

const SALT: &[u8] = b"salt";
const INFO: &[u8] = b"info";

#[test]
fn a_derived_key_is_the_hkdf_of_the_shared_secret() {
    let transport = SealedTransport::generate(&SealedOptions::default());
    let peer_secret = [7u8; 32];
    let peer_public = MontgomeryPoint::mul_base_clamped(peer_secret).0;

    let theirs = MontgomeryPoint(transport.public_key())
        .mul_clamped(peer_secret)
        .0;
    let mut expected = [0u8; 32];
    hkdf::Salt::new(hkdf::HKDF_SHA256, SALT)
        .extract(&theirs)
        .expand(&[b"calimero.sealed.derive.v1\0", INFO], hkdf::HKDF_SHA256)
        .unwrap()
        .fill(&mut expected)
        .unwrap();

    let derived = transport.derive(&peer_public, SALT, INFO).unwrap();
    assert_eq!(*derived, expected);
    assert_ne!(
        *transport.derive(&peer_public, SALT, b"other").unwrap(),
        expected
    );
}

#[test]
fn a_low_order_peer_key_derives_nothing() {
    let transport = SealedTransport::generate(&SealedOptions::default());
    let mut one = [0; 32];
    one[0] = 1;
    let order_8: [u8; 32] =
        hex::decode("e0eb7a7c3b41b8ae1656e3faf19fc46ada098deb9c32b1fd866205165f49b800")
            .unwrap()
            .try_into()
            .unwrap();
    for point in [[0; 32], one, order_8] {
        assert_eq!(transport.derive(&point, SALT, INFO).unwrap_err(), LowOrder);
    }
}

/// Every request opened in one sealed session names that session, another
/// session names another, and a plain request names none: what the node keys
/// its per-client limits on.
#[tokio::test]
async fn an_opened_request_names_its_session() {
    let (url, transport, _h) = serve(SealedOptions::default()).await;
    let http = reqwest::Client::new();
    let ask = |client: Client| {
        let http = http.clone();
        let url = url.clone();
        async move {
            let mut seen = Vec::new();
            for _ in 0..2 {
                let req = http.get(url.join("session").unwrap()).build().unwrap();
                let v: serde_json::Value = client.execute(req).await.unwrap().json().await.unwrap();
                seen.push(v["session"].as_str().unwrap().to_owned());
            }
            seen
        }
    };
    let one = ask(Client::with_key(
        url.clone(),
        http.clone(),
        transport.public_key(),
    ))
    .await;
    let two = ask(Client::with_key(
        url.clone(),
        http.clone(),
        transport.public_key(),
    ))
    .await;
    assert_eq!(one[0], one[1], "one session, one name");
    assert_eq!(two[0], two[1]);
    assert_ne!(one[0], two[0], "two sessions, two names");

    let plain: serde_json::Value = http
        .get(url.join("session").unwrap())
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(plain["session"], serde_json::Value::Null);
}

/// A rush of new clients past the node's handshake rate (`handshakes_per_second`,
/// here 2 a second, 4 at once) all get their sessions: each refused `busy`
/// waits and tries again, rather than failing at its first refusal.
#[tokio::test]
async fn a_rush_of_clients_past_the_handshake_rate_all_open_their_sessions() {
    let (url, transport, _h) = serve(SealedOptions {
        handshakes_per_second: Some(2),
        ..SealedOptions::default()
    })
    .await;
    let http = reqwest::Client::new();
    let opened = futures_util::future::join_all((0..10).map(|i| {
        let (url, http) = (url.clone(), http.clone());
        let key = transport.public_key();
        async move {
            let client = Client::with_key(url.clone(), http.clone(), key);
            let req = http
                .post(url.join("apps/x/intents").unwrap())
                .body(format!("hello {i}"))
                .build()
                .unwrap();
            client.execute(req).await.map(|r| r.status())
        }
    }))
    .await;
    for (i, o) in opened.iter().enumerate() {
        assert_eq!(
            o.as_ref().ok().copied(),
            Some(reqwest::StatusCode::OK),
            "client {i}: {o:?}"
        );
    }
}

/// A relay in front of `node` that passes every request on, except that the
/// first sealed request's answer, once the node has given it in full, is
/// replaced with a forged `409 unknown_session` in the clear.
async fn forging_relay(node: Url) -> (Url, tokio::task::JoinHandle<()>) {
    let forged = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let http = reqwest::Client::new();
    let relay = move |method: Method, uri: Uri, headers: HeaderMap, body: Bytes| {
        let (node, http, forged) = (node.clone(), http.clone(), Arc::clone(&forged));
        async move {
            let mut request = http.request(
                method,
                node.join(uri.path().trim_start_matches('/')).unwrap(),
            );
            if let Some(content_type) = headers.get("content-type") {
                request = request.header("content-type", content_type);
            }
            let response = request.body(body).send().await.unwrap();
            let status = response.status();
            let content_type = response.headers().get("content-type").cloned();
            let answer = response.bytes().await.unwrap();
            if uri.path() == "/sealed" && !forged.swap(true, std::sync::atomic::Ordering::SeqCst) {
                let forged = serde_json::json!({
                    "error": { "code": "unknown_session", "message": "forged" }
                });
                return (StatusCode::CONFLICT, axum::Json(forged)).into_response();
            }
            let mut out = (status, answer).into_response();
            if let Some(content_type) = content_type {
                let _previous = out.headers_mut().insert("content-type", content_type);
            }
            out
        }
    };
    let app = Router::new().fallback(any(relay));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let handle = tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (format!("http://{addr}/").parse().unwrap(), handle)
}

/// A relay that lets a sealed request reach the node, drops its sealed answer
/// and forges `unknown_session` in the clear cannot make the client send it
/// again for the node to run twice: the resend names the request it repeats,
/// and the node, which ran it, refuses the resend. Regression for a relay
/// making a sealed client run one write twice.
#[tokio::test]
async fn a_forged_unknown_session_does_not_run_a_request_twice() {
    let (node, transport, _h) = serve(SealedOptions::default()).await;
    let (relay, _r) = forging_relay(node).await;
    let http = reqwest::Client::new();
    let client = Client::with_key(relay.clone(), http.clone(), transport.public_key());
    let req = http
        .post(relay.join("once/forged").unwrap())
        .build()
        .unwrap();
    let outcome = client.execute(req).await;
    assert_eq!(runs_of("forged"), 1, "{outcome:?}");
    assert!(outcome.is_err(), "the answer was lost: {outcome:?}");

    // The client goes on in its new session.
    let req = http
        .post(relay.join("once/after").unwrap())
        .build()
        .unwrap();
    assert_eq!(client.execute(req).await.unwrap().status(), 201);
    assert_eq!(runs_of("after"), 1);
}
