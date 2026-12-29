//! The connections a node takes, kept within the files it may open, so that callers never use up
//! the files its store and its groups need.
//!
//! A connection says nothing about its caller until a request on it is opened: clients and peers
//! come through one listener, and through one proxy. So clients have a share of their own, and past
//! it a connection comes from a reserve on which only the cluster, the operator, health and the
//! attestation are served, one request each. A connection has to earn its place, on the reserve by
//! its caller proving to be a peer or the operator and else by asking something: until then, once
//! its share is full, a newcomer takes it.
//!
//! Spec: [Node limits](https://calimero-network.github.io/core/protocol/limits/#node-limits)

use std::collections::BTreeMap;
use std::convert::Infallible;
use std::future::{pending, Future as _};
use std::pin::{pin, Pin};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::IntoResponse as _;
use axum::response::Response;
use axum::serve::Listener;
use hyper::body::{Bytes, Frame, Incoming, SizeHint};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::time::Sleep;
use tokio_util::sync::CancellationToken;
use tower::Service;
use tracing::{debug, info, warn};

use crate::error::ApiError;
use crate::node::Node;
use crate::system::connection_caps::{
    MAX_CLIENT_CONNECTIONS_PER_NODE, MAX_RESERVED_CONNECTIONS_PER_NODE,
    MIN_RESERVED_CONNECTIONS_PER_NODE,
};
use crate::system::Quotas;

/// Files a node should be allowed: room for the shares, for as many connections to its peers, and
/// for the store and the snapshots of thousands of apps.
const WANTED_FILES: u64 = 131_072;

/// The longest request head sure to be served, ours being a public view's with a query of up to
/// 16 KiB. hyper checks it only between reads, so a somewhat longer one may pass.
const MAX_BUFFERED_BYTES: usize = 32 * 1024;

/// The usual hard limit of a process that names none; macOS refuses to raise to "unlimited".
const FILES_IF_UNLIMITED: u64 = 1_048_576;

const REFUSAL: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nretry-after: 1\r\n\
    connection: close\r\ncontent-length: 0\r\n\r\n";

/// How often a refused connection is logged at most.
const LOG_EVERY: Duration = Duration::from_secs(60);

static CLIENTS: Tally = Tally::new("clients");
static RESERVE: Tally = Tally::new("reserve");
static REFUSED: AtomicU64 = AtomicU64::new(0);

/// Raise this process's limit on open files to the most it may set itself, and log what it has.
pub fn raise_open_files() {
    let had = getrlimit(Resource::Nofile);
    let wanted = had.maximum.unwrap_or(FILES_IF_UNLIMITED);
    if had.current.is_some_and(|now| now < wanted) {
        let raised = Rlimit {
            current: Some(wanted),
            maximum: had.maximum,
        };
        if let Err(e) = setrlimit(Resource::Nofile, raised) {
            warn!(kind = %e.kind(), wanted, "could not raise the limit on open files");
        }
    }
    let files = open_files();
    if files < WANTED_FILES {
        warn!(
            files,
            wanted = WANTED_FILES,
            "this node may open few files, so it takes few connections"
        );
    } else {
        info!(files, "the limit on open files");
    }
}

/// The files this process may open.
pub(crate) fn open_files() -> u64 {
    getrlimit(Resource::Nofile).current.unwrap_or(u64::MAX)
}

/// How many connections a node takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shares {
    pub clients: usize,
    pub reserved: usize,
}

impl Shares {
    /// What `quotas` allow, a quarter of `files` each at most: the other half is the store's, the
    /// snapshots' and that of the connections this node opens to its peers. A quota out of its
    /// range counts as the nearest in it, so the cluster always has its reserve.
    #[must_use]
    pub(crate) fn of(files: u64, quotas: &Quotas) -> Self {
        let within = |cap: u32| {
            let places = u64::from(cap).min(files / 4).max(1);
            usize::try_from(places).unwrap_or(usize::MAX)
        };
        Self {
            clients: within(
                (quotas.max_client_connections_per_node).min(MAX_CLIENT_CONNECTIONS_PER_NODE),
            ),
            reserved: within(quotas.max_reserved_connections_per_node.clamp(
                MIN_RESERVED_CONNECTIONS_PER_NODE,
                MAX_RESERVED_CONNECTIONS_PER_NODE,
            )),
        }
    }
}

/// The shares `node`'s quotas give it now, kept current until `stop`. An apply holds the lock its
/// quotas are read under, so whoever takes connections only looks here.
pub(crate) fn live_shares(node: &Arc<Node>, stop: CancellationToken) -> watch::Receiver<Shares> {
    let files = open_files();
    let read = move |node: &Node| {
        // A test may give this node smaller ones (`testing::connection_shares`).
        #[cfg(feature = "testing")]
        if let Some(shares) = crate::testing::CONNECTION_SHARES.get(&node.config.data_dir) {
            return shares;
        }
        // The defaults until this node has the cluster's quotas.
        node.sys(|s| Shares::of(files, &s.fleet.quotas))
    };
    let mut applied = node.system.subscribe_applied();
    let (now, shares) = watch::channel(read(node));
    let weak = Arc::downgrade(node);
    drop(tokio::spawn(async move {
        loop {
            tokio::select! {
                () = stop.cancelled() => return,
                changed = applied.changed() => if changed.is_err() { return },
            }
            let Some(node) = weak.upgrade() else { return };
            let _previous = now.send_replace(read(&node));
        }
    }));
    shares
}

/// How long a connection may go without what is expected of it.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    /// For its first request's head. Longer than the 30 s the image's proxy keeps an idle
    /// connection.
    pub first: Duration,
    /// For the next request's head, the next piece of a request's body, or the caller to take
    /// more of an answer. Longer than the 90 s a client keeps an idle connection, so the client
    /// closes it and never sends on one the node is closing.
    pub idle: Duration,
    /// For the whole of a reserved connection whose caller has not proven itself: as long as a
    /// sealed request may take to arrive.
    pub unproven: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(45),
            idle: Duration::from_secs(120),
            unproven: Duration::from_secs(120),
        }
    }
}

/// On a request that came over a reserved connection.
#[derive(Clone)]
pub(crate) struct Reserved(Arc<Place>);

impl Reserved {
    /// The caller is a peer or the operator: its request may take as long as it needs.
    pub(crate) fn proven(&self) {
        self.0.keep();
    }
}

/// Whether a reserved connection serves `path`: the cluster's own calls, not the streams a node
/// relays for its clients, which last as long as a client likes.
fn reserve_serves(path: &str) -> bool {
    match path {
        "/internal/events" | "/internal/action-stream" => false,
        "/health"
        | "/attestation"
        | calimero_sealed::HANDSHAKE_PATH
        | calimero_sealed::SEALED_PATH => true,
        _ => path.starts_with("/internal/") || path.starts_with("/ops/"),
    }
}

/// Refuse on a reserved connection every route it does not serve; a sealed request is judged once
/// it is opened (`api::admit`).
pub(crate) async fn keep_reserve(req: Request, next: Next) -> Response {
    match turned_away(&req) {
        Some(refusal) => refusal,
        None => next.run(req).await,
    }
}

/// The answer to a request on a reserved connection that does not serve it.
pub(crate) fn turned_away(req: &Request) -> Option<Response> {
    if req.extensions().get::<Reserved>().is_none() || reserve_serves(req.uri().path()) {
        return None;
    }
    refused();
    Some(
        ApiError::unavailable_now("this node has as many connections as it takes; retry shortly")
            .into_response(),
    )
}

fn refused() {
    let _previous = REFUSED.fetch_add(1, Ordering::Relaxed);
}

/// What the metrics say of the connections.
pub(crate) struct Counts {
    pub(crate) share: &'static str,
    pub(crate) open: u64,
    pub(crate) evicted: u64,
    pub(crate) timed_out: u64,
}

/// Each share's counts, and the connections and requests refused since the start.
pub(crate) fn counts() -> ([Counts; 2], u64) {
    (
        [CLIENTS.counts(), RESERVE.counts()],
        REFUSED.load(Ordering::Relaxed),
    )
}

/// A share's connections, counted.
struct Tally {
    share: &'static str,
    open: AtomicU64,
    evicted: AtomicU64,
    timed_out: AtomicU64,
    logged: Mutex<Option<Instant>>,
}

impl Tally {
    const fn new(share: &'static str) -> Self {
        Self {
            share,
            open: AtomicU64::new(0),
            evicted: AtomicU64::new(0),
            timed_out: AtomicU64::new(0),
            logged: Mutex::new(None),
        }
    }

    fn counts(&self) -> Counts {
        Counts {
            share: self.share,
            open: self.open.load(Ordering::Relaxed),
            evicted: self.evicted.load(Ordering::Relaxed),
            timed_out: self.timed_out.load(Ordering::Relaxed),
        }
    }

    /// Say in the log that the share is full, at most once a minute.
    fn full(&self) {
        let mut logged = self.logged.lock().unwrap_or_else(PoisonError::into_inner);
        if logged.is_none_or(|at| at.elapsed() >= LOG_EVERY) {
            *logged = Some(Instant::now());
            let Counts {
                share,
                open,
                evicted,
                timed_out,
            } = self.counts();
            let refused = REFUSED.load(Ordering::Relaxed);
            warn!(
                share,
                open, evicted, timed_out, refused, "a share of this node's connections is full"
            );
        }
    }
}

/// Some of the connections a node takes. A full share gives a newcomer the place held longest
/// without being earned: a caller that means to earn it does so within milliseconds.
struct Share {
    tally: &'static Tally,
    held: Mutex<Held>,
}

#[derive(Default)]
struct Held {
    places: usize,
    /// The connections that have not earned their place, oldest first.
    unearned: BTreeMap<u64, CancellationToken>,
}

impl Share {
    fn new(tally: &'static Tally) -> Arc<Self> {
        Arc::new(Self {
            tally,
            held: Mutex::default(),
        })
    }

    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for connection `id` among at most `most`. Those that have not earned theirs give
    /// way, oldest first, until there is room; `None` if there is none even so.
    fn take(self: &Arc<Self>, id: u64, most: usize) -> Option<Place> {
        let mut held = self.held();
        if held.places >= most {
            self.tally.full();
        }
        while held.places >= most {
            let (_, oldest) = held.unearned.pop_first()?;
            let _previous = self.tally.evicted.fetch_add(1, Ordering::Relaxed);
            oldest.cancel();
            held.places -= 1;
        }
        held.places += 1;
        let evicted = CancellationToken::new();
        let _previous = held.unearned.insert(id, evicted.clone());
        let _previous = self.tally.open.fetch_add(1, Ordering::Relaxed);
        Some(Place {
            share: Arc::clone(self),
            id,
            evicted,
        })
    }
}

/// A connection's place in a share, given back as it drops.
struct Place {
    share: Arc<Share>,
    id: u64,
    /// Cancelled once this place is taken back, and no longer counted.
    evicted: CancellationToken,
}

impl Place {
    /// The place is earned, and nobody takes it any more.
    fn keep(&self) {
        drop(self.share.held().unearned.remove(&self.id));
    }

    fn timed_out(&self) {
        let _previous = self.share.tally.timed_out.fetch_add(1, Ordering::Relaxed);
    }

    fn is_kept(&self) -> bool {
        !self.share.held().unearned.contains_key(&self.id)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        let mut held = self.share.held();
        drop(held.unearned.remove(&self.id));
        if !self.evicted.is_cancelled() {
            held.places -= 1;
        }
        let _previous = self.share.tally.open.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Serve `app` on `listener` until `stop`, then let the open requests finish. `shares` is read for
/// each connection: a smaller one closes only those that have not earned their place.
pub async fn serve<S>(
    mut listener: TcpListener,
    app: S,
    shares: watch::Receiver<Shares>,
    waits: Waits,
    stop: CancellationToken,
) where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send,
{
    let clients = Share::new(&CLIENTS);
    let reserve = Share::new(&RESERVE);
    let (open, _) = watch::channel(());
    for id in 0.. {
        let (io, _from) = tokio::select! {
            accepted = Listener::accept(&mut listener) => accepted,
            () = stop.cancelled() => break,
        };
        let most = *shares.borrow();
        let (place, reserved) = if let Some(place) = clients.take(id, most.clients) {
            (place, false)
        } else if let Some(place) = reserve.take(id, most.reserved) {
            (place, true)
        } else {
            refused();
            // What does not fit the socket's empty buffer is not worth waiting for.
            let _sent = io.try_write(REFUSAL);
            continue;
        };
        let (app, stop, open) = (app.clone(), stop.clone(), open.subscribe());
        drop(tokio::spawn(async move {
            connection(io, app, Arc::new(place), reserved, waits, stop).await;
            drop(open);
        }));
    }
    drop(listener);
    open.closed().await;
}

async fn connection<S>(
    io: TcpStream,
    app: S,
    place: Arc<Place>,
    reserved: bool,
    waits: Waits,
    stop: CancellationToken,
) where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send,
{
    let service = hyper::service::service_fn({
        let place = Arc::clone(&place);
        move |req: hyper::Request<Incoming>| {
            let mut req = req.map(|body| Body::new(Arriving::new(body, waits.idle)));
            if reserved {
                let _previous = req.extensions_mut().insert(Reserved(Arc::clone(&place)));
            } else {
                place.keep();
            }
            // Always ready: axum's services are, and this one is cloned for each request.
            app.clone().call(req)
        }
    });
    let mut conn = pin!(http1::Builder::new()
        .timer(TokioTimer::new())
        .header_read_timeout(waits.idle)
        .max_buf_size(MAX_BUFFERED_BYTES)
        .keep_alive(!reserved)
        .serve_connection(
            TokioIo::new(Taken::new(io, waits.idle, Arc::clone(&place))),
            service
        ));

    let too_long = async {
        tokio::time::sleep(if reserved {
            waits.unproven
        } else {
            waits.first
        })
        .await;
        if place.is_kept() {
            pending::<()>().await;
        }
    };
    let mut too_long = pin!(too_long);
    let mut stopping = false;
    loop {
        tokio::select! {
            _served = conn.as_mut() => return,
            () = place.evicted.cancelled() => return,
            () = &mut too_long => return place.timed_out(),
            () = stop.cancelled(), if !stopping => {
                stopping = true;
                conn.as_mut().graceful_shutdown();
            }
        }
    }
}

/// A request's body, each piece of which arrives within `wait` or ends it.
struct Arriving {
    body: Incoming,
    wait: Duration,
    late: Option<Pin<Box<Sleep>>>,
}

impl Arriving {
    const fn new(body: Incoming, wait: Duration) -> Self {
        Self {
            body,
            wait,
            late: None,
        }
    }
}

impl hyper::body::Body for Arriving {
    type Data = Bytes;
    type Error = axum::BoxError;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, Self::Error>>> {
        if let Poll::Ready(piece) = Pin::new(&mut self.body).poll_frame(cx) {
            self.late = None;
            return Poll::Ready(piece.map(|p| p.map_err(Into::into)));
        }
        let wait = self.wait;
        let late = self
            .late
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(wait)));
        late.as_mut()
            .poll(cx)
            .map(|()| Some(Err("the request's body stopped arriving".into())))
    }

    fn is_end_stream(&self) -> bool {
        self.body.is_end_stream()
    }

    fn size_hint(&self) -> SizeHint {
        self.body.size_hint()
    }
}

/// A connection whose caller takes some of what is written within `wait`, or it ends.
struct Taken {
    io: TcpStream,
    wait: Duration,
    late: Option<Pin<Box<Sleep>>>,
    place: Arc<Place>,
}

impl Taken {
    fn new(io: TcpStream, wait: Duration, place: Arc<Place>) -> Self {
        // Else the small end of an answer waits for the caller to acknowledge what came before it.
        if let Err(e) = io.set_nodelay(true) {
            debug!(kind = %e.kind(), "could not send small packets of a connection at once");
        }
        Self {
            io,
            wait,
            late: None,
            place,
        }
    }

    fn within<T>(
        &mut self,
        cx: &mut Context<'_>,
        written: Poll<std::io::Result<T>>,
    ) -> Poll<std::io::Result<T>> {
        if written.is_ready() {
            self.late = None;
            return written;
        }
        let wait = self.wait;
        let late = self
            .late
            .get_or_insert_with(|| Box::pin(tokio::time::sleep(wait)));
        late.as_mut().poll(cx).map(|()| {
            self.place.timed_out();
            Err(std::io::ErrorKind::TimedOut.into())
        })
    }
}

impl AsyncRead for Taken {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl AsyncWrite for Taken {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<std::io::Result<usize>> {
        let written = Pin::new(&mut self.io).poll_write(cx, buf);
        self.within(cx, written)
    }

    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[std::io::IoSlice<'_>],
    ) -> Poll<std::io::Result<usize>> {
        let written = Pin::new(&mut self.io).poll_write_vectored(cx, bufs);
        self.within(cx, written)
    }

    fn is_write_vectored(&self) -> bool {
        self.io.is_write_vectored()
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<std::io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddr;

    use axum::routing::get;
    use axum::{Extension, Router};
    use futures_util::StreamExt as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::time::{sleep, timeout};

    use super::*;

    const SHORT: Duration = Duration::from_millis(200);
    const LONG: Duration = Duration::from_secs(20);
    /// More than the sockets of both ends hold.
    const LARGE: usize = 32 * 1024 * 1024;
    /// Every wait far longer than a test.
    const PATIENT: Waits = Waits {
        first: LONG,
        idle: LONG,
        unproven: LONG,
    };

    /// Two pieces, `SHORT` times four apart.
    fn quiet_stream() -> Body {
        let late = futures_util::stream::once(async {
            sleep(SHORT * 4).await;
            Ok::<_, Infallible>("end")
        });
        Body::from_stream(futures_util::stream::iter([Ok("start")]).chain(late))
    }

    const ROOM: Shares = Shares {
        clients: 9,
        reserved: 1,
    };

    async fn panics() -> &'static str {
        panic!("a handler's own")
    }

    async fn start(shares: Shares, waits: Waits) -> (SocketAddr, CancellationToken) {
        start_with(watch::channel(shares).1, waits).await
    }

    async fn start_with(
        shares: watch::Receiver<Shares>,
        waits: Waits,
    ) -> (SocketAddr, CancellationToken) {
        let app = Router::new()
            .route("/client", get(|| async { "client" }))
            .route("/stream", get(|| async { quiet_stream() }))
            .route(
                "/body",
                axum::routing::post(|body: Body| async move {
                    let whole = axum::body::to_bytes(body, 99).await.is_ok();
                    if whole {
                        "whole"
                    } else {
                        "stalled"
                    }
                }),
            )
            .route(
                "/size",
                axum::routing::post(|body: Body| async move {
                    format!("{:?}", hyper::body::Body::size_hint(&body).exact())
                }),
            )
            .route("/large", get(|| async { vec![b'x'; LARGE] }))
            .route("/panic", get(panics))
            .route("/internal/events", get(|| async { quiet_stream() }))
            .route("/internal/action-stream", get(|| async { quiet_stream() }))
            .route("/internal/peer", get(|| async { "peer" }))
            .route("/internal/unproven", get(|| async { quiet_stream() }))
            .route(
                "/internal/proven",
                get(|Extension(reserved): Extension<Reserved>| async move {
                    reserved.proven();
                    quiet_stream()
                }),
            )
            .layer(axum::middleware::from_fn(keep_reserve));
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let at = listener.local_addr().unwrap();
        let stop = CancellationToken::new();
        drop(tokio::spawn(serve(
            listener,
            app,
            shares,
            waits,
            stop.clone(),
        )));
        (at, stop)
    }

    async fn send(io: &mut TcpStream, path: &str) {
        let head = format!("GET {path} HTTP/1.1\r\nhost: n\r\n\r\n");
        io.write_all(head.as_bytes()).await.unwrap();
    }

    /// All the node sends until it closes the connection, which must be soon.
    async fn rest(io: &mut TcpStream) -> String {
        let mut got = Vec::new();
        let _end = timeout(LONG / 4, io.read_to_end(&mut got))
            .await
            .expect("the node closes the connection");
        String::from_utf8(got).unwrap()
    }

    async fn ask(at: SocketAddr, path: &str) -> String {
        let mut io = TcpStream::connect(at).await.unwrap();
        send(&mut io, path).await;
        rest(&mut io).await
    }

    async fn ask_and_close(at: SocketAddr, path: &str) -> String {
        let mut io = TcpStream::connect(at).await.unwrap();
        let head = format!("GET {path} HTTP/1.1\r\nhost: n\r\nconnection: close\r\n\r\n");
        io.write_all(head.as_bytes()).await.unwrap();
        rest(&mut io).await
    }

    /// A connection that asked something and stays open.
    async fn client(at: SocketAddr) -> TcpStream {
        let mut io = TcpStream::connect(at).await.unwrap();
        send(&mut io, "/client").await;
        let mut got = [0; 12];
        let _n = io.read_exact(&mut got).await.unwrap();
        assert_eq!(&got, b"HTTP/1.1 200");
        io
    }

    /// `n` connections that send nothing, in the node's hands.
    async fn hold(at: SocketAddr, n: usize) -> Vec<TcpStream> {
        let mut held = Vec::new();
        for _ in 0..n {
            held.push(TcpStream::connect(at).await.unwrap());
        }
        sleep(SHORT).await;
        held
    }

    #[test]
    fn a_share_is_its_quota_up_to_a_quarter_of_the_files() {
        let of = |files, clients, reserved| {
            let quotas = Quotas {
                max_client_connections_per_node: clients,
                max_reserved_connections_per_node: reserved,
                ..Quotas::default()
            };
            let s = Shares::of(files, &quotas);
            (s.clients, s.reserved)
        };
        assert_eq!(of(WANTED_FILES, 8_192, 8_192), (8_192, 8_192));
        assert_eq!(of(WANTED_FILES, 100, 2_048), (100, 2_048));
        assert_eq!(of(1024, 8_192, 8_192), (256, 256));
        assert_eq!(of(0, 8_192, 8_192), (1, 1));
        // Out of range, as no route lets a quota be.
        assert_eq!(of(u64::MAX, 0, 0), (1, 1_024));
        assert_eq!(of(u64::MAX, u32::MAX, u32::MAX), (12_288, 8_192));
        // A node that has no state of its cluster yet.
        let unknown = crate::system::SystemState::default().fleet.quotas;
        assert_eq!(Shares::of(WANTED_FILES, &unknown).clients, 8_192);
    }

    #[tokio::test]
    async fn a_smaller_share_keeps_who_asked_and_takes_no_more_until_enough_have_ended() {
        let (most, shares) = watch::channel(Shares {
            clients: 3,
            reserved: 1,
        });
        let (at, _stop) = start_with(shares, PATIENT).await;
        let mut held = vec![client(at).await, client(at).await, client(at).await];
        most.send_modify(|s| s.clients = 2);
        for io in &mut held {
            let mut asked = [0; 4096];
            let _rest_of_the_first = io.try_read(&mut asked);
            send(io, "/client").await;
            let n = timeout(LONG / 4, io.read(&mut asked)).await.unwrap();
            assert!(asked[..n.unwrap()].starts_with(b"HTTP/1.1 200"));
        }
        for left in [2, 1] {
            assert!(ask(at, "/client").await.starts_with("HTTP/1.1 503"));
            drop(held.pop());
            sleep(SHORT).await;
            assert_eq!(held.len(), left);
        }
        held.push(client(at).await);
        assert!(ask(at, "/client").await.starts_with("HTTP/1.1 503"));

        most.send_modify(|s| s.clients = 3);
        let _room_at_once = client(at).await;
    }

    #[test]
    fn a_soft_limit_is_raised_to_what_the_process_may_open() {
        let had = getrlimit(Resource::Nofile);
        let low = Rlimit {
            current: Some(4096),
            maximum: had.maximum,
        };
        setrlimit(Resource::Nofile, low).unwrap();
        raise_open_files();
        assert_eq!(open_files(), had.maximum.unwrap_or(FILES_IF_UNLIMITED));
    }

    #[tokio::test]
    async fn clients_that_fill_their_share_leave_the_cluster_its_connections() {
        let shares = Shares {
            clients: 2,
            reserved: 2,
        };
        let (at, _stop) = start(shares, PATIENT).await;
        let clients = [client(at).await, client(at).await];
        assert!(ask(at, "/internal/peer").await.ends_with("peer"));
        let refused = ask(at, "/client").await;
        assert!(refused.starts_with("HTTP/1.1 503"), "{refused}");
        assert!(refused.contains("UNAVAILABLE"), "{refused}");

        drop(clients);
        sleep(SHORT).await;
        let _served_again = client(at).await;
    }

    #[tokio::test]
    async fn a_connection_that_never_asked_gives_its_place_to_a_newcomer() {
        let shares = Shares {
            clients: 2,
            reserved: 1,
        };
        let (at, _stop) = start(shares, PATIENT).await;
        let _first = client(at).await;
        let mut silent = hold(at, 1).await;
        let _second = client(at).await;
        assert_eq!(rest(&mut silent[0]).await, "");

        // Both places are kept now; the reserve gives up its silent ones the same way.
        let mut silent = hold(at, 3).await;
        assert!(ask(at, "/internal/peer").await.ends_with("peer"));
        assert_eq!(rest(&mut silent[2]).await, "");
    }

    #[tokio::test]
    async fn a_connection_that_asks_nothing_is_closed_and_a_quiet_stream_is_not() {
        let waits = Waits {
            first: SHORT,
            idle: SHORT * 2,
            ..PATIENT
        };
        let shares = Shares {
            clients: 9,
            reserved: 1,
        };
        let (at, _stop) = start(shares, waits).await;
        let mut silent = TcpStream::connect(at).await.unwrap();
        let mut half = TcpStream::connect(at).await.unwrap();
        half.write_all(b"GET /client HTTP/1.1\r\n").await.unwrap();
        assert_eq!(rest(&mut silent).await, "");
        assert_eq!(rest(&mut half).await, "");
        // The answer is whole, and the connection then closed as idle.
        assert!(ask(at, "/stream").await.contains("end"));
    }

    #[tokio::test]
    async fn a_request_whose_body_stops_arriving_ends() {
        let waits = Waits {
            idle: SHORT,
            ..PATIENT
        };
        let shares = Shares {
            clients: 1,
            reserved: 1,
        };
        let (at, _stop) = start(shares, waits).await;
        let mut io = TcpStream::connect(at).await.unwrap();
        let part = b"POST /body HTTP/1.1\r\nhost: n\r\ncontent-length: 9\r\n\r\npart";
        io.write_all(part).await.unwrap();
        assert!(rest(&mut io).await.contains("stalled"));
    }

    #[tokio::test]
    async fn only_a_proven_caller_keeps_a_reserved_connection() {
        let waits = Waits {
            unproven: SHORT * 2,
            ..PATIENT
        };
        let shares = Shares {
            clients: 1,
            reserved: 3,
        };
        let (at, _stop) = start(shares, waits).await;
        let _client = client(at).await;
        let cut = ask(at, "/internal/unproven").await;
        assert!(cut.contains("start") && !cut.contains("end"), "{cut}");
        let whole = ask(at, "/internal/proven").await;
        assert!(whole.contains("end"), "{whole}");
    }

    #[tokio::test]
    async fn an_unproven_request_gives_its_reserved_place_up_and_a_proven_one_does_not() {
        let shares = Shares {
            clients: 1,
            reserved: 1,
        };
        let (at, _stop) = start(shares, PATIENT).await;
        let _client = client(at).await;
        let mut unproven = TcpStream::connect(at).await.unwrap();
        send(&mut unproven, "/internal/unproven").await;
        sleep(SHORT).await;
        assert!(ask(at, "/internal/peer").await.ends_with("peer"));
        assert!(!rest(&mut unproven).await.contains("end"));

        let mut proven = TcpStream::connect(at).await.unwrap();
        send(&mut proven, "/internal/proven").await;
        sleep(SHORT).await;
        let mut refused = TcpStream::connect(at).await.unwrap();
        assert_eq!(rest(&mut refused).await.as_bytes(), REFUSAL);
        assert!(rest(&mut proven).await.contains("end"));
    }

    #[tokio::test]
    async fn the_reserve_serves_no_stream_relayed_for_a_client() {
        let shares = Shares {
            clients: 1,
            reserved: 1,
        };
        let (at, _stop) = start(shares, PATIENT).await;
        assert!(ask_and_close(at, "/internal/events").await.contains("end"));
        let _client = client(at).await;
        for path in ["/internal/events?app=a", "/internal/action-stream"] {
            let refused = ask(at, path).await;
            assert!(refused.starts_with("HTTP/1.1 503"), "{path}: {refused}");
            assert!(refused.contains("retry-after: 1"), "{path}: {refused}");
        }
    }

    #[test]
    fn a_peer_has_time_to_send_the_largest_sealed_request() {
        let longest = calimero_sealed::server::SEALED_READ_TIME;
        assert!(Waits::default().unproven >= longest);
    }

    #[tokio::test]
    async fn a_request_head_of_32_kib_is_served_and_a_far_longer_one_refused() {
        let (at, _stop) = start(ROOM, PATIENT).await;
        for (bytes, status) in [(32 * 1024 - 99, "200"), (256 * 1024, "431")] {
            let mut io = TcpStream::connect(at).await.unwrap();
            let head = format!(
                "GET /client HTTP/1.1\r\nhost: n\r\nconnection: close\r\nx-long: {}\r\n\r\n",
                "a".repeat(bytes)
            );
            let _cut_short = io.write_all(head.as_bytes()).await;
            let mut got = [0; 12];
            let _n = io.read_exact(&mut got).await.unwrap();
            assert_eq!(&got[9..], status.as_bytes(), "{bytes} bytes");
        }
    }

    #[tokio::test]
    async fn a_body_keeps_the_length_it_declared() {
        let (at, _stop) = start(ROOM, PATIENT).await;
        let mut io = TcpStream::connect(at).await.unwrap();
        let sent = b"POST /size HTTP/1.1\r\nhost: n\r\nconnection: close\r\n\
            content-length: 4\r\n\r\nbody";
        io.write_all(sent).await.unwrap();
        assert!(rest(&mut io).await.ends_with("Some(4)"));
    }

    #[tokio::test]
    async fn the_end_of_an_answer_does_not_wait_for_an_acknowledgement() {
        static TALLY: Tally = Tally::new("test");
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _caller = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (io, _from) = listener.accept().await.unwrap();
        let place = Share::new(&TALLY).take(0, 1).unwrap();
        let taken = Taken::new(io, LONG, Arc::new(place));
        assert!(taken.io.nodelay().unwrap());
    }

    #[tokio::test]
    async fn a_caller_that_stops_reading_is_cut_and_a_slow_one_is_not() {
        let waits = Waits {
            idle: SHORT * 4,
            ..PATIENT
        };
        let (at, _stop) = start(ROOM, waits).await;
        let mut stalled = TcpStream::connect(at).await.unwrap();
        send(&mut stalled, "/large").await;
        let mut slow = TcpStream::connect(at).await.unwrap();
        send(&mut slow, "/large").await;

        // The slow one takes longer than the wait in all, never as long between two reads.
        let (mut got, mut piece) = (0, vec![0; LARGE / 16]);
        while got < LARGE {
            sleep(SHORT / 2).await;
            let read = slow.read_exact(&mut piece).await;
            got += read.unwrap_or_else(|e| panic!("cut after {got} bytes: {e}"));
        }
        let mut late = Vec::new();
        let _cut = timeout(LONG / 4, stalled.read_to_end(&mut late))
            .await
            .expect("the node closes the connection");
        assert!(late.len() < LARGE, "the whole answer was sent");
    }

    #[tokio::test]
    async fn a_handler_that_panics_gives_its_place_back() {
        let shares = Shares {
            clients: 1,
            reserved: 1,
        };
        let (at, _stop) = start(shares, PATIENT).await;
        assert_eq!(ask(at, "/panic").await, "");
        sleep(SHORT).await;
        let _served = client(at).await;
    }

    #[test]
    fn a_smaller_share_takes_back_every_place_past_it_that_was_not_earned() {
        static TALLY: Tally = Tally::new("smaller");
        let share = Share::new(&TALLY);
        let held = [0, 1, 2].map(|id| share.take(id, 3).unwrap());
        let newcomer = share.take(3, 1).unwrap();
        assert!(held.iter().all(|p| p.evicted.is_cancelled()));
        assert_eq!(share.held().places, 1);
        drop(held);
        assert_eq!(share.held().places, 1, "each was counted off once");

        newcomer.keep();
        let _silent = share.take(4, 2).unwrap();
        assert!(share.take(5, 1).is_none(), "the one place is earned");
        assert_eq!(share.held().places, 1);
        drop(newcomer);
        assert_eq!(share.held().places, 0);
        assert_eq!(TALLY.counts().evicted, 4);
    }

    #[test]
    fn a_share_counts_what_it_holds_and_what_it_took_back() {
        static TALLY: Tally = Tally::new("test");
        let share = Share::new(&TALLY);
        let first = share.take(0, 2).unwrap();
        let kept = share.take(1, 2).unwrap();
        kept.keep();
        let third = share.take(2, 2).unwrap();
        assert!(first.evicted.is_cancelled() && !third.evicted.is_cancelled());
        third.keep();
        assert!(share.take(3, 2).is_none(), "both places are kept");
        drop(first);
        third.timed_out();
        let c = TALLY.counts();
        assert_eq!((c.share, c.open, c.evicted, c.timed_out), ("test", 2, 1, 1));
        drop((kept, third));
        assert_eq!(TALLY.counts().open, 0);
        assert_eq!(share.held().places, 0, "the places are free again");
    }

    #[tokio::test]
    async fn a_stop_lets_an_open_request_finish() {
        let shares = Shares {
            clients: 2,
            reserved: 1,
        };
        let (at, stop) = start(shares, PATIENT).await;
        let mut io = TcpStream::connect(at).await.unwrap();
        send(&mut io, "/stream").await;
        sleep(SHORT).await;
        stop.cancel();
        assert!(rest(&mut io).await.contains("end"));
        assert!(TcpStream::connect(at).await.is_err());
    }
}
