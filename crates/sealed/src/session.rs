//! The handshake that opens a sealed session, and the sessions it opens.

use core::time::Duration;
use std::collections::{BTreeSet, HashMap};
use std::time::Instant;

use curve25519_dalek::montgomery::MontgomeryPoint;
use snow::params::NoiseParams;
use zeroize::Zeroizing;

use crate::server::{malformed, Refusal};

/// The Noise pattern, verbatim: the client knows the transport key in advance
/// (from the quote), the node's static key authenticates it, and both sides'
/// ephemeral keys give the session forward secrecy.
pub(crate) const NOISE_PARAMS: &str = "Noise_NK_25519_AESGCM_SHA256";
/// The pattern of an identified session ([`crate::identity::IDENTIFIED_VERSION`]):
/// as NK, and the caller also proves its own static key (`s`, `ss`, `se`), in
/// the same one round trip.
pub(crate) const NOISE_PARAMS_IDENTIFIED: &str = "Noise_IK_25519_AESGCM_SHA256";
/// Binds the handshake to this protocol, so a Noise NK handshake for anything
/// else never yields a sealed session.
pub(crate) const PROLOGUE: &[u8] = b"calimero/sealed-http/v2";
/// Noise message 1 of NK: the client's ephemeral key and the tag of an empty
/// payload.
pub(crate) const MESSAGE_1_LEN: usize = 32 + 16;
/// Noise message 1 of IK: the caller's ephemeral key, its static key sealed
/// (32 + tag) and the tag of an empty payload.
pub(crate) const IDENTIFIED_MESSAGE_1_LEN: usize = 32 + 32 + 16 + 16;
pub(crate) const SESSION_ID_LEN: usize = 16;

/// How long a session's keys live, however busy it is. This is the forward
/// secrecy window: once a session is gone, nothing on the node can open what
/// was sent in it, including the transport key.
pub const SESSION_LIFETIME: Duration = Duration::from_secs(60 * 60);
/// How long before a session's end it may renew itself inside itself: earlier
/// is refused, so a client cannot mint a chain of sessions faster than the clock.
const RENEW_WINDOW: Duration = Duration::from_secs(5 * 60);
/// How long an unused session's keys are kept.
const SESSION_IDLE: Duration = Duration::from_secs(10 * 60);
/// Anonymous (NK) sessions held at once. Opening one needs no credential, so
/// beyond this a session is dropped rather than a new one refused, and its
/// client simply opens another ([`displaced`] says which).
pub(crate) const MAX_SESSIONS: usize = 1 << 14;
/// How long after its handshake a session counts as established rather than
/// young. A flood can only make young sessions, so while young ones fill
/// [`YOUNG_SHARE`] of a table, a full table drops a young one, never an
/// established one: a flood displaces its own sessions, and an honest client
/// idle for minutes keeps its session. To have its sessions count as
/// established, a flooder must keep each in use this long, which bounds how
/// fast it can displace established ones to about a share of the table per
/// this period.
const ESTABLISHED_AFTER: Duration = Duration::from_secs(5 * 60);
/// The share of a table (one part in this many) that young sessions may fill
/// before a full table drops only young ones. Below it, the least recently
/// used session goes, young or not, so a new client is not the one the next
/// handshake displaces.
const YOUNG_SHARE: usize = 4;
/// Identified (IK) sessions whose handshake proved its caller a peer, held at
/// once apart from the rest: an anonymous session never displaces a peer's,
/// nor a peer's an anonymous one. An identified session without that proof is
/// held among the anonymous ones.
pub(crate) const MAX_IDENTIFIED_SESSIONS: usize = 1 << 12;
/// Request ids remembered per session. An id at or below the oldest one
/// forgotten is refused too, so a request can be replayed neither inside nor
/// below the window.
const REPLAY_WINDOW: usize = 4096;

pub(crate) type SessionId = [u8; SESSION_ID_LEN];

/// The two AES-256-GCM keys the handshake splits into.
#[derive(Clone)]
pub(crate) struct SessionKeys {
    /// Client to node: requests.
    pub request: Zeroizing<[u8; 32]>,
    /// Node to client: response frames.
    pub response: Zeroizing<[u8; 32]>,
}

/// Whether `bytes` is all zero, without branching on its content.
pub(crate) fn is_zero(bytes: &[u8; 32]) -> bool {
    bytes.iter().fold(0, |acc, byte| acc | byte) == 0
}

/// Answer Noise message 1 with message 2, whose payload hands the client its
/// session id and lifetime, and return the session's keys.
pub(crate) fn respond(
    transport_secret: &[u8; 32],
    message_1: &[u8],
    session_id: &SessionId,
    lifetime: Duration,
) -> Result<(Vec<u8>, SessionKeys), Refusal> {
    // A low-order ephemeral key makes every Diffie-Hellman with it zero, keys
    // anybody can compute. Only the client that sent one could exploit that, but
    // there is no reason to open a session on it.
    check_ephemeral(transport_secret, message_1)?;
    let handshake = builder()
        .and_then(|b| b.local_private_key(transport_secret.as_slice()))
        .and_then(snow::Builder::build_responder)
        .map_err(|_| undecryptable())?;
    respond_with(handshake, message_1, session_id, lifetime)
}

/// [`respond`] for an identified session (Noise IK): also returns the static
/// key the caller proved it holds.
pub(crate) fn respond_identified(
    transport_secret: &[u8; 32],
    message_1: &[u8],
    session_id: &SessionId,
    lifetime: Duration,
) -> Result<(Vec<u8>, SessionKeys, [u8; 32]), Refusal> {
    let client_ephemeral = message_1.first_chunk::<32>().ok_or_else(malformed)?;
    if low_order(client_ephemeral, transport_secret) {
        return Err(malformed());
    }
    let params: NoiseParams = NOISE_PARAMS_IDENTIFIED
        .parse()
        // SAFETY: a constant naming a pattern and primitives snow supports.
        .expect("valid Noise parameters");
    let mut handshake = snow::Builder::new(params)
        .prologue(PROLOGUE)
        .and_then(|b| b.local_private_key(transport_secret.as_slice()))
        .and_then(snow::Builder::build_responder)
        .map_err(|_| undecryptable())?;
    let mut payload = [0u8; IDENTIFIED_MESSAGE_1_LEN];
    let payload_len = handshake
        .read_message(message_1, &mut payload)
        .map_err(|_| undecryptable())?;
    if payload_len != 0 {
        return Err(malformed());
    }
    let peer: [u8; 32] = handshake
        .get_remote_static()
        .and_then(|k| k.try_into().ok())
        .ok_or_else(malformed)?;
    // A low-order static key proves nothing: anyone computes its shared secrets.
    if low_order(&peer, transport_secret) {
        return Err(malformed());
    }
    let (message_2, keys) = write_message_2(handshake, session_id, lifetime)?;
    Ok((message_2, keys, peer))
}

/// Refuse a message 1 whose ephemeral key is a low-order point.
pub(crate) fn check_ephemeral(secret: &[u8; 32], message_1: &[u8]) -> Result<(), Refusal> {
    let ephemeral = message_1.first_chunk::<32>().ok_or_else(malformed)?;
    if low_order(ephemeral, secret) {
        return Err(malformed());
    }
    Ok(())
}

fn low_order(public: &[u8; 32], secret: &[u8; 32]) -> bool {
    let shared = Zeroizing::new(MontgomeryPoint(*public).mul_clamped(*secret).0);
    is_zero(&shared)
}

pub(crate) fn builder() -> Result<snow::Builder<'static>, snow::Error> {
    let params: NoiseParams = NOISE_PARAMS
        .parse()
        // SAFETY: a constant naming a pattern and primitives snow supports.
        .expect("valid Noise parameters");
    snow::Builder::new(params).prologue(PROLOGUE)
}

fn undecryptable() -> Refusal {
    Refusal::bad_request(
        "undecryptable",
        "the handshake did not complete under this node's transport key",
    )
}

/// [`respond`] on a responder already built, which the published test vectors
/// build with a fixed ephemeral key.
pub(crate) fn respond_with(
    mut handshake: snow::HandshakeState,
    message_1: &[u8],
    session_id: &SessionId,
    lifetime: Duration,
) -> Result<(Vec<u8>, SessionKeys), Refusal> {
    let mut payload = [0u8; MESSAGE_1_LEN];
    let payload_len = handshake
        .read_message(message_1, &mut payload)
        .map_err(|_| undecryptable())?;
    // Nothing is sent before the ephemeral exchange completes: data under the
    // static key alone would have no forward secrecy.
    if payload_len != 0 {
        return Err(malformed());
    }
    write_message_2(handshake, session_id, lifetime)
}

/// Message 2, whose payload hands the caller its session id and lifetime, and
/// the session's keys.
fn write_message_2(
    mut handshake: snow::HandshakeState,
    session_id: &SessionId,
    lifetime: Duration,
) -> Result<(Vec<u8>, SessionKeys), Refusal> {
    let lifetime = u32::try_from(lifetime.as_secs()).unwrap_or(u32::MAX);
    let mut payload = [0u8; SESSION_ID_LEN + 4];
    payload[..SESSION_ID_LEN].copy_from_slice(session_id);
    payload[SESSION_ID_LEN..].copy_from_slice(&lifetime.to_be_bytes());
    let mut message_2 = vec![0u8; 32 + payload.len() + 16];
    let len = handshake
        .write_message(&payload, &mut message_2)
        .map_err(|_| undecryptable())?;
    message_2.truncate(len);

    let (request, response) = handshake.dangerously_get_raw_split();
    Ok((
        message_2,
        SessionKeys {
            request: Zeroizing::new(request),
            response: Zeroizing::new(response),
        },
    ))
}

struct Session {
    keys: SessionKeys,
    created: Instant,
    /// The static key an identified session's caller proved it holds.
    peer: Option<[u8; 32]>,
    expires: Instant,
    idle_until: Instant,
    /// Whether a request has opened under this session.
    used: bool,
    /// Whether this session has renewed itself: it may once, and the node
    /// keeps nothing else of the session it became (no id, no link).
    renewed: bool,
    seen: ReplayWindow,
}

impl Session {
    fn is_live(&self, now: Instant) -> bool {
        now < self.expires && now < self.idle_until
    }
}

/// Every open session, anonymous and proven peers' apart, each under its own cap.
pub(crate) struct Sessions {
    anonymous: HashMap<SessionId, Session>,
    identified: HashMap<SessionId, Session>,
    /// [`MAX_SESSIONS`], smaller in a test.
    anonymous_cap: usize,
    /// [`SESSION_LIFETIME`], shorter in a test.
    lifetime: Duration,
    /// Sessions dropped before their lifetime ended that had carried a
    /// request: the highest request id each admitted, until its lifetime would
    /// have ended. What [`Sessions::claim_resent`] reads for a session gone.
    gone: HashMap<SessionId, Gone>,
}

/// What is kept of a session dropped early, for a resend that names it.
struct Gone {
    highest: u64,
    until: Instant,
}

/// Dropped sessions remembered at once ([`Sessions::gone`]); past this the
/// one whose lifetime ends first is forgotten.
const MAX_GONE: usize = MAX_SESSIONS + MAX_IDENTIFIED_SESSIONS;

fn not_renewable(message: &'static str) -> Refusal {
    Refusal {
        status: axum::http::StatusCode::CONFLICT,
        code: "not_renewable",
        message,
    }
}

/// The refusal of a resend whose original the node may have run.
fn may_have_run() -> Refusal {
    Refusal {
        status: axum::http::StatusCode::CONFLICT,
        code: "resent_request_may_have_run",
        message: "this sealed request repeats one this node already received, which may have run; \
                  it is not run again",
    }
}

/// Remember `session`, dropped at `now`, in `gone` if it carried a request
/// and its lifetime has yet to end.
fn bury(gone: &mut HashMap<SessionId, Gone>, id: SessionId, session: &Session, now: Instant) {
    if !session.used || session.expires <= now {
        return;
    }
    if gone.len() >= MAX_GONE {
        gone.retain(|_, gone| gone.until > now);
    }
    if gone.len() >= MAX_GONE {
        let first = gone
            .iter()
            .min_by_key(|(_, gone)| gone.until)
            .map(|(id, _)| *id);
        if let Some(first) = first {
            let _forgotten = gone.remove(&first);
        }
    }
    let _previous = gone.insert(
        id,
        Gone {
            highest: session.seen.highest(),
            until: session.expires,
        },
    );
}

/// Drop every session of `map` that is no longer live, remembering in `gone`
/// those dropped early.
fn sweep(map: &mut HashMap<SessionId, Session>, gone: &mut HashMap<SessionId, Gone>, now: Instant) {
    map.retain(|id, session| {
        let live = session.is_live(now);
        if !live {
            bury(gone, *id, session, now);
        }
        live
    });
}

impl Default for Sessions {
    fn default() -> Self {
        Self {
            anonymous: HashMap::new(),
            identified: HashMap::new(),
            anonymous_cap: MAX_SESSIONS,
            lifetime: SESSION_LIFETIME,
            gone: HashMap::new(),
        }
    }
}

impl Sessions {
    #[cfg(test)]
    fn with_anonymous_cap(anonymous_cap: usize) -> Self {
        Self {
            anonymous_cap,
            ..Self::default()
        }
    }

    #[cfg(test)]
    pub(crate) fn with_lifetime(lifetime: Duration) -> Self {
        Self {
            lifetime,
            ..Self::default()
        }
    }

    /// How long a session opened now lives.
    pub fn lifetime(&self) -> Duration {
        self.lifetime
    }

    pub fn insert(
        &mut self,
        id: SessionId,
        keys: SessionKeys,
        peer: Option<[u8; 32]>,
        proven: bool,
        now: Instant,
    ) {
        let (map, cap) = if proven {
            (&mut self.identified, MAX_IDENTIFIED_SESSIONS)
        } else {
            (&mut self.anonymous, self.anonymous_cap)
        };
        if map.len() >= cap {
            sweep(map, &mut self.gone, now);
        }
        if map.len() >= cap {
            if let Some(id) = displaced(map, cap, now) {
                if let Some(dropped) = map.remove(&id) {
                    bury(&mut self.gone, id, &dropped, now);
                }
            }
        }
        let _previous = map.insert(
            id,
            Session {
                keys,
                created: now,
                peer,
                expires: now + self.lifetime,
                idle_until: now + SESSION_IDLE,
                used: false,
                renewed: false,
                seen: ReplayWindow::default(),
            },
        );
    }

    /// Drop every session past its lifetime or idle limit, and with it the
    /// only copy of its keys.
    pub fn expire(&mut self, now: Instant) {
        sweep(&mut self.anonymous, &mut self.gone, now);
        sweep(&mut self.identified, &mut self.gone, now);
        self.gone.retain(|_, gone| gone.until > now);
    }

    pub fn len(&self) -> usize {
        self.anonymous.len() + self.identified.len()
    }

    /// A live session's keys, the instant they expire, and the static key its
    /// caller proved (identified sessions only).
    pub fn keys(
        &mut self,
        id: &SessionId,
        now: Instant,
    ) -> Result<(SessionKeys, Instant, Option<[u8; 32]>), Refusal> {
        let session = self.live(id, now)?;
        Ok((session.keys.clone(), session.expires, session.peer))
    }

    /// Whether the handshake that opened `id` proved its caller a node of the cluster.
    pub fn is_proven(&self, id: &SessionId) -> bool {
        self.identified.contains_key(id)
    }

    /// Record a request id as used. Called only once the request opened, so a
    /// forged request cannot spend an id its client has yet to use.
    pub fn admit(&mut self, id: &SessionId, request_id: u64, now: Instant) -> Result<(), Refusal> {
        let session = self.live(id, now)?;
        if !session.seen.insert(request_id) {
            return Err(Refusal::bad_request(
                "replayed_request",
                "this sealed request was already received",
            ));
        }
        session.idle_until = now + SESSION_IDLE;
        session.used = true;
        Ok(())
    }

    /// The live anonymous session `id`, if it may renew now: it has not, and
    /// its end is within [`RENEW_WINDOW`].
    fn due(&mut self, id: &SessionId, now: Instant) -> Result<&mut Session, Refusal> {
        let session = self.live(id, now)?;
        if session.peer.is_some() {
            return Err(not_renewable("a peer's session does not renew itself"));
        }
        if session.renewed {
            return Err(Refusal {
                status: axum::http::StatusCode::CONFLICT,
                code: "already_renewed",
                message: "this session has renewed once; open a new one",
            });
        }
        if session.expires > now + RENEW_WINDOW {
            return Err(Refusal {
                status: axum::http::StatusCode::TOO_MANY_REQUESTS,
                code: "renewal_too_early",
                message: "a session renews only near its end",
            });
        }
        Ok(session)
    }

    /// Claim `id`'s one renewal, which ends nothing: the session lives to its
    /// own end, as after any handshake.
    pub fn renew(&mut self, id: &SessionId, now: Instant) -> Result<(), Refusal> {
        self.due(id, now)?.renewed = true;
        Ok(())
    }

    /// Whether `id` may renew now. Claims nothing, though it drops the session if it has ended.
    pub fn renewable(&mut self, id: &SessionId, now: Instant) -> Result<(), Refusal> {
        self.due(id, now).map(|_| ())
    }

    /// Give `id` back the renewal [`Sessions::renew`] claimed, when the budget
    /// refused it.
    pub fn unrenew(&mut self, id: &SessionId) {
        let map = if self.identified.contains_key(id) {
            &mut self.identified
        } else {
            &mut self.anonymous
        };
        if let Some(session) = map.get_mut(id) {
            session.renewed = false;
        }
    }

    /// Claim request `request_id` of session `original` for a resend of it in
    /// another session, so the node runs it at most once: refused when the
    /// original may have run, and otherwise spent in the original, which then
    /// refuses it as replayed if a relay holding it lets it through. A session
    /// the node knows nothing of (it restarted, or forgot the session) cannot
    /// run it any more, so the resend may. `proof` is the client's tag over the
    /// claim under the original's request key, checked while that session is
    /// live, so no one else can spend its ids.
    pub fn claim_resent(
        &mut self,
        original: &SessionId,
        request_id: u64,
        proof: &[u8],
        now: Instant,
    ) -> Result<(), Refusal> {
        if let Ok(session) = self.live(original, now) {
            if !crate::server::resend_proof_holds(&session.keys, original, request_id, proof) {
                return Err(crate::server::malformed());
            }
            return if session.seen.insert(request_id) {
                Ok(())
            } else {
                Err(may_have_run())
            };
        }
        match self.gone.get(original) {
            Some(gone) if gone.until > now && request_id <= gone.highest => Err(may_have_run()),
            _ => Ok(()),
        }
    }

    fn live(&mut self, id: &SessionId, now: Instant) -> Result<&mut Session, Refusal> {
        let map = if self.identified.contains_key(id) {
            &mut self.identified
        } else {
            &mut self.anonymous
        };
        if map.get(id).is_some_and(|session| !session.is_live(now)) {
            if let Some(expired) = map.remove(id) {
                bury(&mut self.gone, *id, &expired, now);
            }
        }
        map.get_mut(id).ok_or(Refusal {
            status: axum::http::StatusCode::CONFLICT,
            code: "unknown_session",
            message: "no such sealed session on this node (it expired, or the node restarted); \
                      open a new one",
        })
    }
}

/// The session a full table drops for a new one: one that never carried a
/// request, the least recently used first; else, while young sessions fill
/// [`YOUNG_SHARE`] of the table, the least recently used young one; else the
/// least recently used of all.
fn displaced(map: &HashMap<SessionId, Session>, cap: usize, now: Instant) -> Option<SessionId> {
    let least_recent = |sessions: &mut dyn Iterator<Item = (&SessionId, &Session)>| {
        sessions
            .min_by_key(|(_, session)| session.idle_until)
            .map(|(id, _)| *id)
    };
    if let Some(id) = least_recent(&mut map.iter().filter(|(_, session)| !session.used)) {
        return Some(id);
    }
    let young =
        |session: &Session| now.saturating_duration_since(session.created) < ESTABLISHED_AFTER;
    if map.values().filter(|session| young(session)).count() >= cap / YOUNG_SHARE {
        return least_recent(&mut map.iter().filter(|(_, session)| young(session)));
    }
    least_recent(&mut map.iter())
}

/// The request ids one session has used.
#[derive(Default)]
struct ReplayWindow {
    /// Every id at or below this is refused.
    floor: u64,
    seen: BTreeSet<u64>,
}

impl ReplayWindow {
    /// The highest id used, or the floor if none is held.
    fn highest(&self) -> u64 {
        self.seen.last().copied().unwrap_or(self.floor)
    }

    /// `false` if `id` was used before, or is too old to tell.
    fn insert(&mut self, id: u64) -> bool {
        if id <= self.floor || !self.seen.insert(id) {
            return false;
        }
        if self.seen.len() > REPLAY_WINDOW {
            if let Some(oldest) = self.seen.pop_first() {
                self.floor = oldest;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use core::time::Duration;
    use std::time::Instant;

    use zeroize::Zeroizing;

    use super::{SessionId, SessionKeys, Sessions, MAX_SESSIONS, RENEW_WINDOW};

    fn keys() -> SessionKeys {
        SessionKeys {
            request: Zeroizing::new([0; 32]),
            response: Zeroizing::new([0; 32]),
        }
    }

    fn id(n: usize) -> SessionId {
        let mut id = [0; 16];
        id[..8].copy_from_slice(&(n as u64).to_be_bytes());
        id
    }

    /// Anonymous sessions, used more recently than a peer's, fill the table:
    /// the peer's session is still there.
    #[test]
    fn anonymous_sessions_never_displace_a_peers() {
        let start = Instant::now();
        let mut sessions = Sessions::default();
        let peer = id(usize::MAX);
        sessions.insert(peer, keys(), Some([1; 32]), true, start);
        sessions.admit(&peer, 1, start).unwrap();

        let later = start + Duration::from_secs(1);
        for n in 0..=MAX_SESSIONS {
            sessions.insert(id(n), keys(), None, false, later);
            sessions.admit(&id(n), 1, later).unwrap();
        }
        assert!(sessions.keys(&peer, later).is_ok());
        assert_eq!(sessions.len(), MAX_SESSIONS + 1);
    }

    /// A flood of handshakes, each session used once, does not displace
    /// established sessions idle for a few minutes: the flood's own young
    /// sessions go first. Regression for a flood at the handshake rate
    /// evicting every honest session idle longer than about 164 s.
    #[test]
    fn a_flood_of_used_sessions_leaves_established_ones() {
        const CAP: usize = 1024;
        let start = Instant::now();
        let mut sessions = Sessions::with_anonymous_cap(CAP);
        let honest = CAP / 2;
        for n in 0..honest {
            sessions.insert(id(n), keys(), None, false, start);
            sessions.admit(&id(n), 1, start).unwrap();
        }
        // From 400 s on, 100 handshakes a second for two tables' worth, each
        // used once at once.
        for k in 0..2 * CAP {
            let at = start + Duration::from_secs(400) + Duration::from_millis(10 * k as u64);
            let n = honest + k;
            sessions.insert(id(n), keys(), None, false, at);
            sessions.admit(&id(n), 1, at).unwrap();
        }
        let end = start + Duration::from_secs(400) + Duration::from_millis(10 * 2 * CAP as u64);
        let kept = (0..honest)
            .filter(|n| sessions.keys(&id(*n), end).is_ok())
            .count();
        assert_eq!(kept, honest);
    }

    /// With few young sessions, a full table still makes room by dropping the
    /// least recently used one, so a new client's session is not the one the
    /// next handshake displaces.
    #[test]
    fn a_new_session_in_a_full_table_of_established_ones_stays() {
        const CAP: usize = 1024;
        let start = Instant::now();
        let mut sessions = Sessions::with_anonymous_cap(CAP);
        for n in 0..CAP {
            sessions.insert(id(n), keys(), None, false, start);
            sessions.admit(&id(n), 1, start).unwrap();
        }
        let later = start + Duration::from_secs(400);
        let newcomer = id(CAP);
        sessions.insert(newcomer, keys(), None, false, later);
        sessions.admit(&newcomer, 1, later).unwrap();
        sessions.insert(id(CAP + 1), keys(), None, false, later);
        assert!(sessions.keys(&newcomer, later).is_ok());
        assert_eq!(sessions.len(), CAP);
    }

    /// The proof a client sends with a resend of `original`'s `request_id`
    /// (`server::RESEND_OF_HEADER`), under [`keys`]' request key.
    fn resend_proof(original: &SessionId, request_id: u64) -> Vec<u8> {
        use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM};
        let key = LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &[0; 32]).unwrap());
        let mut nonce = [0u8; 12];
        nonce[..8].copy_from_slice(&request_id.to_be_bytes());
        nonce[8..].copy_from_slice(&u32::MAX.to_be_bytes());
        let aad = [&b"calimero.sealed.resend.v1\0"[..], original].concat();
        key.seal_in_place_separate_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(&aad),
            &mut [],
        )
        .unwrap()
        .as_ref()
        .to_vec()
    }

    fn code(outcome: Result<(), super::Refusal>) -> &'static str {
        outcome.err().map_or("ok", |refusal| refusal.code)
    }

    /// A resend of a request its live session received is refused; one of a
    /// request it has not is run, and the original is spent, so a relay that
    /// held it back cannot have it run after all; without the original
    /// session's key no one can claim its ids.
    #[test]
    fn a_resend_runs_only_if_its_live_original_did_not() {
        let now = Instant::now();
        let mut sessions = Sessions::default();
        let original = id(1);
        sessions.insert(original, keys(), None, false, now);
        sessions.admit(&original, 1, now).unwrap();

        let ran = sessions.claim_resent(&original, 1, &resend_proof(&original, 1), now);
        assert_eq!(code(ran), "resent_request_may_have_run");
        let held = sessions.claim_resent(&original, 2, &resend_proof(&original, 2), now);
        assert_eq!(code(held), "ok");
        assert_eq!(code(sessions.admit(&original, 2, now)), "replayed_request");
        let forged = sessions.claim_resent(&original, 3, &resend_proof(&original, 4), now);
        assert_eq!(code(forged), "malformed");
        assert_eq!(code(sessions.admit(&original, 3, now)), "ok");
    }

    /// A session dropped to make room is remembered: a resend of a request it
    /// admitted is refused, one of a later request runs. A session the node
    /// knows nothing of cannot run anything, so a resend from it runs.
    #[test]
    fn a_resend_from_a_dropped_session_runs_only_past_what_it_admitted() {
        let now = Instant::now();
        let mut sessions = Sessions::with_anonymous_cap(2);
        let original = id(1);
        sessions.insert(original, keys(), None, false, now);
        for request_id in 1..=3 {
            sessions.admit(&original, request_id, now).unwrap();
        }
        let later = now + Duration::from_secs(1);
        sessions.insert(id(2), keys(), None, false, later);
        sessions.admit(&id(2), 1, later).unwrap();
        sessions.insert(id(3), keys(), None, false, later);
        assert!(sessions.keys(&original, later).is_err(), "dropped");

        let ran = sessions.claim_resent(&original, 3, &[], later);
        assert_eq!(code(ran), "resent_request_may_have_run");
        assert_eq!(code(sessions.claim_resent(&original, 4, &[], later)), "ok");
        assert_eq!(code(sessions.claim_resent(&id(9), 1, &[], later)), "ok");
    }

    /// Renewing shortens nothing: the session still holds what it ran until
    /// its own end, so a resend that names it is judged as it was before.
    #[test]
    fn a_renewed_session_lives_to_its_own_end() {
        let start = Instant::now();
        let lifetime = Duration::from_secs(8 * 60);
        let mut sessions = Sessions::with_lifetime(lifetime);
        let original = id(1);
        sessions.insert(original, keys(), None, false, start);
        sessions.admit(&original, 1, start).unwrap();

        let renewed = start + lifetime - RENEW_WINDOW + Duration::from_secs(1);
        sessions.admit(&original, 2, renewed).unwrap();
        sessions.renew(&original, renewed).unwrap();
        let late = start + lifetime - Duration::from_secs(1);
        sessions.admit(&original, 3, late).unwrap();
        assert!(sessions.keys(&original, late).is_ok());

        let ran = sessions.claim_resent(&original, 3, &resend_proof(&original, 3), late);
        assert_eq!(code(ran), "resent_request_may_have_run");
        assert_eq!(
            code(sessions.claim_resent(&original, 4, &resend_proof(&original, 4), late)),
            "ok"
        );
        assert!(sessions.keys(&original, start + lifetime).is_err(), "ended");
    }
}
