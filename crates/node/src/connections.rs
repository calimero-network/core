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
use std::future::pending;
use std::pin::pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::Request;
use axum::middleware::Next;
use axum::response::IntoResponse as _;
use axum::response::Response;
use axum::serve::Listener;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use rustix::process::{getrlimit, setrlimit, Resource, Rlimit};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{watch, OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;
use tower::Service;
use tower_http::timeout::TimeoutBody;
use tracing::{info, warn};

use crate::error::ApiError;

/// The most connections clients hold at once, whatever the files allow: four times the event
/// streams a node serves, and few enough that idle ones take little memory.
pub const MAX_CLIENT_CONNECTIONS: usize = 16_384;

/// The most connections of the reserve: two for each of 8,192 apps, whose groups each have at most
/// one request in flight from either peer.
pub const MAX_RESERVED_CONNECTIONS: usize = 16_384;

/// Files a node should be allowed: the two shares above and as many again for its own use.
const WANTED_FILES: u64 = 65_536;

/// The usual hard limit of a process that names none; macOS refuses to raise to "unlimited".
const FILES_IF_UNLIMITED: u64 = 1_048_576;

const REFUSAL: &[u8] = b"HTTP/1.1 503 Service Unavailable\r\nretry-after: 1\r\n\
    connection: close\r\ncontent-length: 0\r\n\r\n";

/// How often a refused connection is logged at most.
const LOG_EVERY: Duration = Duration::from_secs(60);

static OPEN: AtomicU64 = AtomicU64::new(0);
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
            warn!(error = %e, wanted, "could not raise the limit on open files");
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
    /// A quarter of `files` each at most: the other half is the store's, the snapshots' and that
    /// of the connections this node opens to its peers.
    #[must_use]
    pub fn of(files: u64) -> Self {
        let quarter = usize::try_from(files / 4).unwrap_or(usize::MAX);
        Self {
            clients: quarter.clamp(1, MAX_CLIENT_CONNECTIONS),
            reserved: quarter.clamp(1, MAX_RESERVED_CONNECTIONS),
        }
    }

    /// The shares of the files this process may open.
    #[must_use]
    pub fn of_this_process() -> Self {
        Self::of(open_files())
    }
}

/// How long a connection may go without what is expected of it.
#[derive(Clone, Copy, Debug)]
pub struct Waits {
    /// For its first request's head.
    pub first: Duration,
    /// For the next request's head, or the next piece of a request's body. Longer than the 90 s a client keeps an idle connection, so
    /// the client closes it and never sends on one the node is closing.
    pub idle: Duration,
    /// For the whole of a reserved connection whose caller has not proven itself.
    pub unproven: Duration,
}

impl Default for Waits {
    fn default() -> Self {
        Self {
            first: Duration::from_secs(30),
            idle: Duration::from_secs(120),
            unproven: Duration::from_secs(60),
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

/// Refuse on a reserved connection every route a client uses in the clear; a sealed request is
/// judged once it is opened (`api::admit`).
pub(crate) async fn keep_reserve(req: Request, next: Next) -> Response {
    let path = req.uri().path();
    let serves = matches!(
        path,
        "/health" | "/attestation" | calimero_sealed::HANDSHAKE_PATH | calimero_sealed::SEALED_PATH
    ) || path.starts_with("/internal/")
        || path.starts_with("/ops/");
    if serves || req.extensions().get::<Reserved>().is_none() {
        return next.run(req).await;
    }
    turned_away()
}

/// The answer to a client on a reserved connection.
pub(crate) fn turned_away() -> Response {
    refused();
    ApiError::unavailable("this node has as many connections as it takes; retry shortly")
        .into_response()
}

/// Count a client turned away because clients hold all the connections they may, and say so in
/// the log at most once a minute.
fn refused() {
    static LOGGED: Mutex<Option<Instant>> = Mutex::new(None);
    let total = REFUSED.fetch_add(1, Ordering::Relaxed) + 1;
    let mut logged = LOGGED.lock().unwrap_or_else(PoisonError::into_inner);
    if logged.is_none_or(|at| at.elapsed() >= LOG_EVERY) {
        *logged = Some(Instant::now());
        warn!(
            refused_since_start = total,
            open = OPEN.load(Ordering::Relaxed),
            "refusing connections: clients hold as many as this node takes"
        );
    }
}

/// The connections open now, and those refused since the start.
#[must_use]
pub fn counts() -> (u64, u64) {
    (
        OPEN.load(Ordering::Relaxed),
        REFUSED.load(Ordering::Relaxed),
    )
}

/// Some of the connections a node takes. A full share gives a newcomer the place held longest
/// without being earned: a caller that means to earn it does so within milliseconds.
struct Share {
    places: Arc<Semaphore>,
    /// The connections that have not earned their place, oldest first.
    unearned: Mutex<BTreeMap<u64, Unearned>>,
}

struct Unearned {
    place: OwnedSemaphorePermit,
    evicted: CancellationToken,
}

impl Share {
    fn new(places: usize) -> Arc<Self> {
        Arc::new(Self {
            places: Arc::new(Semaphore::new(places)),
            unearned: Mutex::default(),
        })
    }

    fn unearned(&self) -> MutexGuard<'_, BTreeMap<u64, Unearned>> {
        self.unearned.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A place for connection `id`, unless every one is held by a connection that earned it.
    fn take(self: &Arc<Self>, id: u64) -> Option<Place> {
        let mut unearned = self.unearned();
        let place = match Arc::clone(&self.places).try_acquire_owned() {
            Ok(free) => free,
            Err(_) => {
                let (_, oldest) = unearned.pop_first()?;
                oldest.evicted.cancel();
                oldest.place
            }
        };
        let evicted = CancellationToken::new();
        let _previous = unearned.insert(
            id,
            Unearned {
                place,
                evicted: evicted.clone(),
            },
        );
        let _previous = OPEN.fetch_add(1, Ordering::Relaxed);
        Some(Place {
            share: Arc::clone(self),
            id,
            evicted,
            kept: Mutex::default(),
        })
    }
}

/// A connection's place in a share, given back as it drops.
struct Place {
    share: Arc<Share>,
    id: u64,
    evicted: CancellationToken,
    /// The place once it is earned, and nobody takes it any more.
    kept: Mutex<Option<OwnedSemaphorePermit>>,
}

impl Place {
    fn keep(&self) {
        if let Some(earned) = self.share.unearned().remove(&self.id) {
            *self.kept.lock().unwrap_or_else(PoisonError::into_inner) = Some(earned.place);
        }
    }

    fn is_kept(&self) -> bool {
        !self.share.unearned().contains_key(&self.id)
    }
}

impl Drop for Place {
    fn drop(&mut self) {
        drop(self.share.unearned().remove(&self.id));
        let _previous = OPEN.fetch_sub(1, Ordering::Relaxed);
    }
}

/// Serve `app` on `listener` within `shares` until `stop`, then let the open requests finish.
pub async fn serve<S>(
    mut listener: TcpListener,
    app: S,
    shares: Shares,
    waits: Waits,
    stop: CancellationToken,
) where
    S: Service<Request, Response = Response, Error = Infallible> + Clone + Send + 'static,
    S::Future: Send,
{
    let clients = Share::new(shares.clients);
    let reserve = Share::new(shares.reserved);
    let (open, _) = watch::channel(());
    for id in 0.. {
        let (io, _from) = tokio::select! {
            accepted = Listener::accept(&mut listener) => accepted,
            () = stop.cancelled() => break,
        };
        let (place, reserved) = if let Some(place) = clients.take(id) {
            (place, false)
        } else if let Some(place) = reserve.take(id) {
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
            let mut req = req.map(|body| Body::new(TimeoutBody::new(waits.idle, body)));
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
        .keep_alive(!reserved)
        .serve_connection(TokioIo::new(io), service));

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
            () = &mut too_long => return,
            () = stop.cancelled(), if !stopping => {
                stopping = true;
                conn.as_mut().graceful_shutdown();
            }
        }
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

    async fn start(shares: Shares, waits: Waits) -> (SocketAddr, CancellationToken) {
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
    fn a_share_is_a_quarter_of_the_files_up_to_its_most() {
        let of = |files| {
            let s = Shares::of(files);
            (s.clients, s.reserved)
        };
        assert_eq!(of(1024), (256, 256));
        assert_eq!(of(0), (1, 1));
        assert_eq!(
            of(u64::MAX),
            (MAX_CLIENT_CONNECTIONS, MAX_RESERVED_CONNECTIONS)
        );
        assert_eq!(of(WANTED_FILES), of(u64::MAX));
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
