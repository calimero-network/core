//! A session renews itself inside itself, on its own budget.

use core::time::Duration;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::Request;
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::IntoResponse;
use axum::routing::any;
use axum::Router;
use url::Url;

use super::{intercept, renew, HandshakeLimit, SealedOptions, SealedTransport};
use crate::client::SealedTransport as Client;
use crate::session::{SessionKeys, Sessions, NOISE_PARAMS, PROLOGUE};

/// Short enough that an unused session is not idle-expired before its end.
const LIFETIME: Duration = Duration::from_secs(8 * 60);

/// Outer requests that reached the node, by path.
#[derive(Default)]
struct Wire {
    handshakes: AtomicUsize,
    exchanges: AtomicUsize,
    other: AtomicUsize,
}

async fn ok() -> impl IntoResponse {
    "ok"
}

/// What a node does with the renewal route.
#[derive(Clone, Copy, PartialEq)]
enum Renewal {
    Known,
    /// An older node: the router has no such route.
    Unknown,
    /// A node whose router answers the route `200` with something else.
    Garbage,
}

/// A node whose sessions live `lifetime`.
async fn serve(lifetime: Duration, renewal: Renewal) -> (Url, Arc<SealedTransport>, Arc<Wire>) {
    let mut transport = SealedTransport::generate(&SealedOptions::default());
    *transport.sessions.get_mut().unwrap() = Sessions::with_lifetime(lifetime);
    transport.without_renewal = renewal != Renewal::Known;
    let transport = Arc::new(transport);
    let mut app = Router::new().route("/ok", any(ok));
    if renewal == Renewal::Garbage {
        app = app.route("/sealed/renew", any(ok));
    }
    let app = tower::Layer::layer(
        &axum::middleware::from_fn_with_state(Arc::clone(&transport), intercept),
        app,
    );
    let wire = Arc::new(Wire::default());
    let count = Arc::clone(&wire);
    let app = tower::Layer::layer(
        &axum::middleware::from_fn(move |request: Request, next: Next| {
            let count = Arc::clone(&count);
            async move {
                let counter = match request.uri().path() {
                    "/sealed/handshake" => &count.handshakes,
                    "/sealed" => &count.exchanges,
                    _ => &count.other,
                };
                let _previous = counter.fetch_add(1, Ordering::SeqCst);
                next.run(request).await
            }
        }),
        app,
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let _server = tokio::spawn(async move {
        axum::serve(
            listener,
            axum::ServiceExt::<axum::extract::Request>::into_make_service(app),
        )
        .await
        .unwrap();
    });
    (format!("http://{addr}/").parse().unwrap(), transport, wire)
}

async fn get(client: &Client, url: &Url) -> StatusCode {
    let request = reqwest::Client::new()
        .get(url.join("ok").unwrap())
        .build()
        .unwrap();
    client.execute(request).await.unwrap().status()
}

/// A client message 1 (NK) to `transport`, as a handshake request body, and the
/// state to finish it with.
fn handshake_body(transport: &SealedTransport) -> (Vec<u8>, snow::HandshakeState) {
    let public = transport.public_key();
    let mut noise = snow::Builder::new(NOISE_PARAMS.parse().unwrap())
        .prologue(PROLOGUE)
        .unwrap()
        .remote_public_key(&public)
        .unwrap()
        .build_initiator()
        .unwrap();
    let mut message_1 = vec![0u8; 48];
    let len = noise.write_message(&[], &mut message_1).unwrap();
    ([&[2u8][..], &public, &message_1[..len]].concat(), noise)
}

fn keys() -> SessionKeys {
    SessionKeys {
        request: zeroize::Zeroizing::new([7; 32]),
        response: zeroize::Zeroizing::new([8; 32]),
    }
}

fn id(n: u8) -> [u8; 16] {
    [n; 16]
}

/// A session `age` into its life, in a node whose sessions live [`LIFETIME`].
fn session_aged(transport: &SealedTransport, n: u8, age: Duration) {
    let now = Instant::now().checked_sub(age).unwrap();
    transport.sessions().insert(id(n), keys(), None, false, now);
}

/// Empty a bucket and stop it refilling, so a slow runner cannot earn a token back.
fn drain(bucket: &Mutex<HandshakeLimit>) {
    let mut bucket = bucket.lock().unwrap();
    bucket.tokens = 0.0;
    bucket.per_second = 0.0;
}

fn refusal_code(outcome: Result<Vec<u8>, crate::server::Refusal>) -> &'static str {
    outcome.err().map_or("ok", |refusal| refusal.code)
}

/// A session near its end renews inside itself: the node sees ordinary sealed
/// requests only and no further handshake, and the client goes on in the new
/// session. The session lives 3 s, so it is always within its renewal window.
#[tokio::test]
async fn a_session_renews_inside_itself() {
    let (url, transport, wire) = serve(Duration::from_secs(3), Renewal::Known).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    for _ in 0..3 {
        assert_eq!(get(&client, &url).await, 200);
    }
    assert_eq!(wire.handshakes.load(Ordering::SeqCst), 1);
    // Three requests and two renewals, all the same outer request.
    assert_eq!(wire.exchanges.load(Ordering::SeqCst), 5);
    assert_eq!(wire.other.load(Ordering::SeqCst), 0);
}

/// A node that does not know the renewal route (an older one) answers it as
/// any unknown route, and the client opens a session the usual way.
#[tokio::test]
async fn a_node_that_does_not_know_renewal_gets_a_handshake() {
    let (url, transport, wire) = serve(Duration::from_secs(3), Renewal::Unknown).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    for _ in 0..3 {
        assert_eq!(get(&client, &url).await, 200);
    }
    assert_eq!(wire.handshakes.load(Ordering::SeqCst), 3);
}

/// A refused renewal (the renewal budget is spent) falls back to a handshake.
#[tokio::test]
async fn a_refused_renewal_falls_back_to_a_handshake() {
    let (url, transport, wire) = serve(Duration::from_secs(3), Renewal::Known).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    assert_eq!(get(&client, &url).await, 200);
    drain(&transport.renewals);
    assert_eq!(get(&client, &url).await, 200);
    assert_eq!(wire.handshakes.load(Ordering::SeqCst), 2);
}

/// Renewals draw on a budget of their own: with the anonymous handshake
/// bucket empty, a session still renews, and no handshake is attempted.
#[tokio::test]
async fn a_renewal_is_not_charged_to_the_handshake_bucket() {
    let (url, transport, wire) = serve(Duration::from_secs(3), Renewal::Known).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    assert_eq!(get(&client, &url).await, 200);
    drain(&transport.handshakes);
    assert_eq!(get(&client, &url).await, 200);
    assert_eq!(wire.handshakes.load(Ordering::SeqCst), 1);
}

/// The renewal lane is spent by renewals only: handshakes leave it alone.
#[tokio::test]
async fn a_handshake_does_not_spend_the_renewal_budget() {
    let (url, transport, _wire) = serve(Duration::from_secs(3), Renewal::Known).await;
    let before = transport.renewals.lock().unwrap().tokens;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    assert_eq!(get(&client, &url).await, 200);
    assert_eq!(transport.renewals.lock().unwrap().tokens, before);
}

/// One live session yields one renewal, and only near its end.
#[tokio::test]
async fn a_session_renews_once_and_only_near_its_end() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    let (body, _noise) = handshake_body(&transport);

    session_aged(&transport, 1, Duration::ZERO);
    let early = renew(&transport, &id(1), &body);
    assert_eq!(refusal_code(early), "renewal_too_early");

    let near = LIFETIME - Duration::from_secs(5 * 60) + Duration::from_secs(5);
    session_aged(&transport, 2, near);
    let (body, _noise) = handshake_body(&transport);
    assert_eq!(refusal_code(renew(&transport, &id(2), &body)), "ok");
    let (body, _noise) = handshake_body(&transport);
    assert_eq!(
        refusal_code(renew(&transport, &id(2), &body)),
        "already_renewed"
    );
}

/// A stranger with no live session cannot renew: an unknown, an expired and a
/// forgotten session are refused before any work, and spend none of the budget.
#[tokio::test]
async fn no_live_session_no_renewal() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    let (body, _noise) = handshake_body(&transport);
    let budget = transport.renewals.lock().unwrap().tokens;

    assert_eq!(
        refusal_code(renew(&transport, &id(9), &body)),
        "unknown_session"
    );
    session_aged(&transport, 3, LIFETIME + Duration::from_secs(1));
    assert_eq!(
        refusal_code(renew(&transport, &id(3), &body)),
        "unknown_session"
    );
    assert_eq!(transport.renewals.lock().unwrap().tokens, budget);
}

/// A peer's identified session does not renew itself: peers keep their own lane.
#[tokio::test]
async fn an_identified_session_does_not_renew() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    let near = LIFETIME - Duration::from_secs(10);
    let now = Instant::now().checked_sub(near).unwrap();
    transport
        .sessions()
        .insert(id(4), keys(), Some([5; 32]), true, now);
    let (body, _noise) = handshake_body(&transport);
    assert_eq!(
        refusal_code(renew(&transport, &id(4), &body)),
        "not_renewable"
    );
}

/// The new session's keys come from a fresh handshake alone: two sessions that
/// hold the very same keys renew into different ones, neither of which is
/// theirs, and the client ends up with the keys the node holds.
#[tokio::test]
async fn a_renewed_session_shares_no_key_with_the_one_it_came_from() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    let near = LIFETIME - Duration::from_secs(10);
    session_aged(&transport, 1, near);
    session_aged(&transport, 2, near);

    let mut renewed = Vec::new();
    for n in [1, 2] {
        let (body, mut noise) = handshake_body(&transport);
        let reply = renew(&transport, &id(n), &body).unwrap();
        let mut payload = [0u8; 64];
        noise.read_message(&reply[1..], &mut payload).unwrap();
        let new_id: [u8; 16] = payload[..16].try_into().unwrap();
        let (request, response) = noise.dangerously_get_raw_split();
        let held = transport
            .sessions()
            .keys(&new_id, Instant::now())
            .unwrap()
            .0;
        assert_eq!((*held.request, *held.response), (request, response));
        renewed.push((request, response));
    }
    let old = (*keys().request, *keys().response);
    assert_ne!(renewed[0], renewed[1]);
    for (request, response) in renewed {
        assert_ne!(request, old.0);
        assert_ne!(response, old.1);
        assert_ne!(request, old.1);
        assert_ne!(response, old.0);
    }
}

/// A renewal request carries an id its session accepts once: sent again, it is
/// refused as replayed, and does not renew another session.
#[tokio::test]
async fn a_replayed_renewal_is_refused() {
    let (url, transport, wire) = serve(Duration::from_secs(3), Renewal::Known).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    let (body, _noise) = handshake_body(&transport);
    let envelope = client
        .envelopes_for_test(&[("POST", "/sealed/renew", &body)])
        .await
        .remove(0);
    let http = reqwest::Client::new();
    let post = |envelope: Vec<u8>| {
        http.post(url.join("sealed").unwrap())
            .header("content-type", "application/vnd.calimero.sealed")
            .body(envelope)
            .send()
    };
    let first = post(envelope.clone()).await.unwrap();
    assert_eq!(first.status(), 200);
    let _body = first.bytes().await.unwrap();
    let again = post(envelope).await.unwrap();
    assert_eq!(again.status(), 400);
    assert!(again.text().await.unwrap().contains("replayed_request"));
    assert_eq!(wire.handshakes.load(Ordering::SeqCst), 1);
}

/// A renewal that is not a well-formed handshake request for this node (a
/// wrong transport key, a wrong version byte, a wrong length)
/// is refused before anything is spent: no token, and the session keeps its
/// renewal.
#[tokio::test]
async fn a_malformed_renewal_spends_nothing() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    session_aged(&transport, 1, LIFETIME - Duration::from_secs(120));
    let good = handshake_body(&transport).0;
    let mut stale = good.clone();
    stale[1] ^= 1;
    let mut version = good.clone();
    version[0] = 3;
    let mut unknown = good.clone();
    unknown[0] = 9;
    let short = good[..good.len() - 1].to_vec();
    let budget = transport.renewals.lock().unwrap().tokens;

    for (body, expected) in [
        (stale, "stale_transport_key"),
        (version, "malformed"),
        (unknown, "unsupported_version"),
        (short, "malformed"),
    ] {
        assert_eq!(refusal_code(renew(&transport, &id(1), &body)), expected);
    }
    assert_eq!(transport.renewals.lock().unwrap().tokens, budget);
    assert_eq!(refusal_code(renew(&transport, &id(1), &good)), "ok");
}

/// Renewals of one session racing each other mint one session and spend one
/// token between them.
#[tokio::test]
async fn parallel_renewals_of_one_session_spend_one_token() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    session_aged(&transport, 1, LIFETIME - Duration::from_secs(120));
    let bodies: Vec<_> = (0..8).map(|_| handshake_body(&transport).0).collect();
    let before = transport.renewals.lock().unwrap().tokens;
    let sessions_before = transport.sessions().len();

    let granted = std::thread::scope(|scope| {
        let handles: Vec<_> = bodies
            .iter()
            .map(|body| scope.spawn(|| renew(&transport, &id(1), body).is_ok()))
            .collect();
        handles
            .into_iter()
            .map(|handle| handle.join().unwrap())
            .filter(|granted| *granted)
            .count()
    });
    assert_eq!(granted, 1);
    assert_eq!(transport.sessions().len(), sessions_before + 1);
    let spent = before - transport.renewals.lock().unwrap().tokens;
    assert!((0.9..1.1).contains(&spent), "spent {spent}");
}

/// A session whose handshake does not open spends one token and loses its
/// renewal: it cannot drain the budget with bad handshakes.
#[tokio::test]
async fn a_session_cannot_drain_the_renewal_budget_with_bad_handshakes() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    session_aged(&transport, 1, LIFETIME - Duration::from_secs(120));
    let before = transport.renewals.lock().unwrap().tokens;
    let mut codes = Vec::new();
    for _ in 0..10 {
        let mut body = handshake_body(&transport).0;
        let last = body.len() - 1;
        body[last] ^= 1;
        codes.push(refusal_code(renew(&transport, &id(1), &body)));
    }
    assert_eq!(
        codes
            .iter()
            .filter(|code| **code == "undecryptable")
            .count(),
        1
    );
    assert_eq!(codes.last(), Some(&"already_renewed"));
    assert!(before - transport.renewals.lock().unwrap().tokens < 1.1);
}

/// A renewal refused for want of budget leaves the session its renewal.
#[tokio::test]
async fn a_renewal_refused_for_budget_leaves_the_session_its_renewal() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    session_aged(&transport, 1, LIFETIME - Duration::from_secs(120));
    drain(&transport.renewals);
    let (body, _noise) = handshake_body(&transport);
    assert_eq!(refusal_code(renew(&transport, &id(1), &body)), "busy");

    transport.renewals.lock().unwrap().tokens = 5.0;
    assert_eq!(refusal_code(renew(&transport, &id(1), &body)), "ok");
}

/// A renewal not yet due is refused before the node does any Diffie-Hellman:
/// a low-order key, which that check refuses, is not reached.
#[tokio::test]
async fn a_renewal_not_yet_due_costs_no_diffie_hellman() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    session_aged(&transport, 1, Duration::ZERO);
    let mut body = handshake_body(&transport).0;
    body[33..65].fill(0);
    assert_eq!(
        refusal_code(renew(&transport, &id(1), &body)),
        "renewal_too_early"
    );
}

/// A renewal racing its session's end finds no session.
#[tokio::test]
async fn a_renewal_after_its_session_ended_is_refused() {
    let (_url, transport, _wire) = serve(Duration::from_millis(200), Renewal::Known).await;
    let now = Instant::now();
    transport.sessions().insert(id(1), keys(), None, false, now);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let budget = transport.renewals.lock().unwrap().tokens;
    let body = handshake_body(&transport).0;
    assert_eq!(
        refusal_code(renew(&transport, &id(1), &body)),
        "unknown_session"
    );
    assert_eq!(transport.renewals.lock().unwrap().tokens, budget);
}

/// A renewal ends nothing: the session it came from answers until its own end.
#[tokio::test]
async fn the_old_session_answers_until_its_end() {
    let (url, transport, _wire) = serve(Duration::from_secs(3), Renewal::Known).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    let (body, _noise) = handshake_body(&transport);
    let envelopes = client
        .envelopes_for_test(&[("POST", "/sealed/renew", &body), ("GET", "/ok", &[])])
        .await;
    let http = reqwest::Client::new();
    for envelope in envelopes {
        let response = http
            .post(url.join("sealed").unwrap())
            .header("content-type", "application/vnd.calimero.sealed")
            .body(envelope)
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), 200);
        let _body = response.bytes().await.unwrap();
    }
    assert_eq!(transport.metrics.renewals.load(Ordering::Relaxed), 1);
}

/// A renewal refused inside the session is counted as a refusal, and one
/// that succeeds as a renewal and not a handshake.
#[tokio::test]
async fn renewals_and_their_refusals_are_counted() {
    let (url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    let (body, _noise) = handshake_body(&transport);
    let envelope = client
        .envelopes_for_test(&[("POST", "/sealed/renew", &body)])
        .await
        .remove(0);
    let response = reqwest::Client::new()
        .post(url.join("sealed").unwrap())
        .header("content-type", "application/vnd.calimero.sealed")
        .body(envelope)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200, "refused inside the session");
    let _body = response.bytes().await.unwrap();
    assert_eq!(transport.metrics.refusals.load(Ordering::Relaxed), 1);
    assert_eq!(transport.metrics.renewals.load(Ordering::Relaxed), 0);
    assert_eq!(transport.metrics.handshakes.load(Ordering::Relaxed), 1);
}

/// A session that is already over is not renewed from: the client goes
/// straight to a handshake, without a renewal request.
#[tokio::test]
async fn a_lapsed_session_goes_straight_to_a_handshake() {
    let (url, transport, wire) = serve(Duration::from_secs(1), Renewal::Known).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    assert_eq!(get(&client, &url).await, 200);
    tokio::time::sleep(Duration::from_millis(1200)).await;
    assert_eq!(get(&client, &url).await, 200);
    assert_eq!(wire.handshakes.load(Ordering::SeqCst), 2);
    assert_eq!(wire.exchanges.load(Ordering::SeqCst), 2);
}

/// A renewal answered `200` with something that is not a handshake reply
/// falls back to a handshake.
#[tokio::test]
async fn a_garbage_renewal_reply_falls_back_to_a_handshake() {
    let (url, transport, wire) = serve(Duration::from_secs(3), Renewal::Garbage).await;
    let client = Client::with_key(url.clone(), reqwest::Client::new(), transport.public_key());
    assert_eq!(get(&client, &url).await, 200);
    assert_eq!(get(&client, &url).await, 200);
    assert_eq!(wire.handshakes.load(Ordering::SeqCst), 2);
}

/// Low-order renewals of one live session cost the node one token and one
/// refusal, not a Diffie-Hellman each: the first claims the session's renewal
/// and is refused `malformed`, and the rest never reach the check.
#[tokio::test]
async fn low_order_renewals_cannot_be_repeated_for_free() {
    let (_url, transport, _wire) = serve(LIFETIME, Renewal::Known).await;
    session_aged(&transport, 1, LIFETIME - Duration::from_secs(120));
    let before = transport.renewals.lock().unwrap().tokens;
    let mut body = handshake_body(&transport).0;
    body[33..65].fill(0);

    let codes: Vec<_> = (0..2000)
        .map(|_| refusal_code(renew(&transport, &id(1), &body)))
        .collect();
    assert_eq!(codes[0], "malformed");
    assert!(codes[1..].iter().all(|code| *code == "already_renewed"));
    assert!(before - transport.renewals.lock().unwrap().tokens < 1.1);
}
