//! What this node holds about its peers: the sealed channels it opened to them
//! and the releases their attestations named, the callers it identified, the
//! session issuers it attested, and the attestations under way.
//!
//! Spec: [Peer identity and the inbound gate](https://calimero-network.github.io/core/protocol/networking/#peer-identity-and-the-inbound-gate)
//!
//! [`Peers`] owns this state and nothing else: each lock is private, and each
//! operation below takes it for one step. Deciding who is a peer, where it is
//! reached and how it is attested needs the system state and the node's
//! configuration, so that stays with [`super::Node`], which calls in here.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};

use calimero_log::NodeId;
use calimero_sealed::client::SealedTransport;

/// A peer that called identified, as this node verified it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    pub node: NodeId,
    /// The release its attestation named.
    pub release: Option<String>,
}

/// A node that signs sessions, as this node attested it: its receipt key and
/// release, from one quote ([`super::Node::session_issuer`]).
#[derive(Clone, Debug)]
pub struct Issuer {
    pub key: [u8; 32],
    pub release: Option<String>,
    /// When it was attested (Unix seconds).
    pub at: u64,
}

/// Work that runs to the end in a task of its own, whoever still waits on it.
pub(super) type Detached<T> =
    futures_util::future::Shared<futures_util::future::BoxFuture<'static, T>>;

/// A caller's proven transport key and the node it claims to be.
type CallerClaim = ([u8; 32], NodeId);

/// The slot a peer's attestor writes the release it verified into.
pub(super) type ReleaseSlot = Arc<Mutex<Option<String>>>;

/// Most detached attestations of one kind under way at once (callers being
/// identified, peer channels being opened); past it the request is refused
/// and its caller tries again.
const MAX_DETACHED: usize = 64;

/// Start `work` in a task of its own, unless `map` holds unfinished work under
/// `key`; either way, the work to wait on. Finished work is dropped from `map`.
fn detach<K, T>(
    map: &Mutex<HashMap<K, Detached<T>>>,
    key: K,
    work: impl FnOnce() -> futures_util::future::BoxFuture<'static, T>,
) -> Option<Detached<T>>
where
    K: std::hash::Hash + Eq,
    T: Clone + Send + Sync + 'static,
{
    use futures_util::FutureExt as _;
    let mut map = map.lock().ok()?;
    map.retain(|_, w| w.peek().is_none());
    if let Some(w) = map.get(&key) {
        return Some(w.clone());
    }
    if map.len() >= MAX_DETACHED {
        return None;
    }
    let w = work().shared();
    drop(tokio::spawn(w.clone()));
    let _prev = map.insert(key, w.clone());
    Some(w)
}

/// This node's memory of its peers.
#[derive(Default)]
pub(crate) struct Peers {
    /// The sealed channel to each peer, by address, opened or not.
    channels: Mutex<HashMap<String, Arc<SealedTransport>>>,
    /// The release each peer's verified attestation named, by address.
    releases: Mutex<HashMap<String, ReleaseSlot>>,
    /// Channels to peers being opened, by address: each in a task of its own
    /// ([`super::Node::connected`]).
    opening: Mutex<HashMap<String, Detached<Result<(), String>>>>,
    /// Peers that called this node identified, by the transport key they
    /// proved: the node registered at the address that attests that key, and
    /// the release that attestation named ([`super::Node::identify_peer`]).
    callers: Mutex<HashMap<[u8; 32], PeerIdentity>>,
    /// One attestation of a caller at a time.
    identifying: Arc<tokio::sync::Mutex<()>>,
    /// Attestations of callers under way, by key and claimed node: each runs
    /// in a task of its own, so a caller that hangs up does not abort it.
    identifications: Mutex<HashMap<CallerClaim, Detached<Option<PeerIdentity>>>>,
    /// The issuers of node-signed sessions this node has attested, by node id
    /// ([`super::Node::session_issuer`]), every peer's ahead of time
    /// ([`super::Node::warm_issuers`]).
    issuers: Mutex<HashMap<NodeId, Issuer>>,
    /// When a token's verification last attested each issuer
    /// ([`super::ISSUER_RETRY_SECS`]).
    issuer_tries: Mutex<HashMap<NodeId, u64>>,
    /// Registered nodes that did not attest as cluster nodes (logged once each).
    unattested: Mutex<HashSet<NodeId>>,
}

impl Peers {
    /// The channel to the peer at `addr`, made by `make` (given the slot its
    /// attestor records the peer's release in) the first time it is asked for.
    pub(super) fn channel(
        &self,
        addr: &str,
        make: impl FnOnce(ReleaseSlot) -> Arc<SealedTransport>,
    ) -> eyre::Result<Arc<SealedTransport>> {
        let mut channels = self.channels.lock().map_err(|e| eyre::eyre!("{e}"))?;
        if let Some(p) = channels.get(addr) {
            return Ok(Arc::clone(p));
        }
        let seen_release = ReleaseSlot::default();
        if let Ok(mut r) = self.releases.lock() {
            let _prev = r.insert(addr.to_owned(), Arc::clone(&seen_release));
        }
        let t = make(seen_release);
        let _prev = channels.insert(addr.to_owned(), Arc::clone(&t));
        Ok(t)
    }

    /// The release the peer at `addr` last attested with, once its channel attested it.
    pub(super) fn release_at(&self, addr: &str) -> Option<String> {
        let slot = self.releases.lock().ok()?.get(addr).cloned()?;
        let r = slot.lock().ok()?.clone();
        r
    }

    /// The opening of the channel to `addr` under way, else `open` started in
    /// a task of its own. `None`: too many are being opened.
    pub(super) fn opening(
        &self,
        addr: &str,
        open: impl FnOnce() -> futures_util::future::BoxFuture<'static, Result<(), String>>,
    ) -> Option<Detached<Result<(), String>>> {
        detach(&self.opening, addr.to_owned(), open)
    }

    /// The caller identified under transport key `key`, if it is the node it claims.
    pub(super) fn cached_caller(&self, key: &[u8; 32], claimed: NodeId) -> Option<PeerIdentity> {
        self.callers
            .lock()
            .ok()?
            .get(key)
            .filter(|p| p.node == claimed)
            .cloned()
    }

    /// Remember `identity` under `key`, forgetting any other key its node had:
    /// a restarted node has a new key.
    pub(super) fn remember_caller(&self, key: [u8; 32], identity: PeerIdentity) {
        if let Ok(mut callers) = self.callers.lock() {
            callers.retain(|_, p| p.node != identity.node);
            let _prev = callers.insert(key, identity);
        }
    }

    /// The turn every attestation of a caller waits for: one at a time.
    pub(super) fn identifying_turn(&self) -> Arc<tokio::sync::Mutex<()>> {
        Arc::clone(&self.identifying)
    }

    /// The identification of `key` as `claimed` under way, else `identify`
    /// started in a task of its own. `None`: too many are under way.
    pub(super) fn identification(
        &self,
        key: [u8; 32],
        claimed: NodeId,
        identify: impl FnOnce() -> futures_util::future::BoxFuture<'static, Option<PeerIdentity>>,
    ) -> Option<Detached<Option<PeerIdentity>>> {
        detach(&self.identifications, (key, claimed), identify)
    }

    /// The issuer `id` as this node last attested it.
    pub(super) fn known_issuer(&self, id: NodeId) -> Option<Issuer> {
        self.issuers.lock().ok()?.get(&id).cloned()
    }

    /// Keep `issuer` as what node `id` last attested.
    pub(super) fn keep_issuer(&self, id: NodeId, issuer: Issuer) {
        if let Ok(mut issuers) = self.issuers.lock() {
            let _prev = issuers.insert(id, issuer);
        }
    }

    /// Forget node `id`'s issuer: it is no longer a peer.
    pub(super) fn forget_issuer(&self, id: NodeId) {
        if let Ok(mut issuers) = self.issuers.lock() {
            let _gone = issuers.remove(&id);
        }
    }

    /// Whether issuer `id` may be attested again at `now` (Unix seconds): its
    /// last try is at least `every` seconds old. A due try is recorded.
    pub(super) fn issuer_try_due(&self, id: NodeId, now: u64, every: u64) -> bool {
        self.issuer_tries.lock().is_ok_and(|mut tries| {
            let due = tries.get(&id).is_none_or(|at| at + every <= now);
            if due {
                let _prev = tries.insert(id, now);
            }
            due
        })
    }

    /// Keep only the issuers of `peers`, and answer the peers with none held.
    /// `None`: the issuers could not be read.
    pub(super) fn issuers_missing(&self, peers: &BTreeSet<NodeId>) -> Option<Vec<NodeId>> {
        let mut issuers = self.issuers.lock().ok()?;
        issuers.retain(|id, _| peers.contains(id));
        Some(
            peers
                .iter()
                .filter(|id| !issuers.contains_key(id))
                .copied()
                .collect(),
        )
    }

    /// Node `id` attested as a cluster node.
    pub(super) fn attested(&self, id: NodeId) {
        if let Ok(mut u) = self.unattested.lock() {
            let _was = u.remove(&id);
        }
    }

    /// Node `id` did not attest as a cluster node; whether that is new since it last did.
    pub(super) fn first_unattested(&self, id: NodeId) -> bool {
        self.unattested
            .lock()
            .map(|mut u| u.insert(id))
            .unwrap_or(false)
    }
}
