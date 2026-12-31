//! What this node holds about its peers: the sealed channels it opened to them
//! and the releases their attestations named, the callers it identified, the
//! session issuers it attested, and the attestations under way.
//!
//! Spec: [Peer identity and the inbound gate](https://calimero-network.github.io/core/protocol/networking/#peer-identity-and-the-inbound-gate)
//!
//! [`Peers`] owns this state and nothing else: each lock is private, and each
//! of its operations takes it for one step. Deciding who is a peer, where it
//! is reached and how it is attested needs the system state and the node's
//! configuration, so those are [`Node`] methods, below: the channels and
//! requests to peers (`peer_post`, `peer_raw`, `peer_stream`), the
//! identification of callers (`identify_peer`) and the session issuers
//! (`session_issuer`, `warm_issuers`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use calimero_log::{GroupId, NodeId};
use calimero_sealed::client::SealedTransport;
use eyre::WrapErr as _;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{debug, warn};
use url::Url;

use super::{Node, FORWARD_TIMEOUT};
use crate::attest::HttpAttestor;
use crate::error::ApiError;
use crate::system::normalize_addr;
use crate::types::{NodeRecord, NodeRole};

/// A peer that called identified, as this node verified it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PeerIdentity {
    pub node: NodeId,
    /// The release its attestation named.
    pub release: Option<String>,
}

/// Why a caller is not identified. Either way it is served nothing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unidentified {
    /// It is not the node it claims to be, not a peer, or fails the peer policy.
    Refused,
    /// Its attestation could not be had or judged now: it may ask again.
    NotNow,
}

/// Whether an attestation that failed with `e` may be asked for again: no answer came that can be
/// judged. A `400`, a `404` and a body that is no attestation document are answers.
fn unidentified(e: &eyre::Report) -> Unidentified {
    if e.chain()
        .any(|c| c.is::<crate::attest::VerifierUnavailable>())
    {
        return Unidentified::NotNow;
    }
    let Some(http) = e.chain().find_map(|c| c.downcast_ref::<reqwest::Error>()) else {
        return Unidentified::Refused;
    };
    let status = http.status().map(|s| s.as_u16());
    // Not `is_decode`, which also holds for a body cut off on its way.
    let unreadable = e.chain().any(|c| c.is::<serde_json::Error>());
    if matches!(status, Some(400 | 404)) || unreadable {
        Unidentified::Refused
    } else {
        Unidentified::NotNow
    }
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

/// Work that runs to the end in a task of its own, whoever still waits on it. `None`: it panicked.
pub(super) type Detached<T> =
    futures_util::future::Shared<futures_util::future::BoxFuture<'static, Option<T>>>;

/// A node others claim to be, and the address the cluster has for it, where it is attested.
type ClaimedNode = (NodeId, String);

/// The transport key a node's address attests, and who holds it.
type Attested = Result<([u8; 32], PeerIdentity), Unidentified>;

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
    // A panic left in shared work would come out again wherever it is looked at, here under the lock.
    let work = std::panic::AssertUnwindSafe(work()).catch_unwind();
    let w = work.map(Result::ok).boxed().shared();
    drop(tokio::spawn(w.clone()));
    let _prev = map.insert(key, w.clone());
    Some(w)
}

/// How long a new node waits for its peers to say who the members are, each pass.
const MEMBERS_WITHIN: Duration = Duration::from_millis(500);
/// The longest such answer read.
const MAX_MEMBERS_BYTES: usize = 1024 * 1024;

/// A cluster's replica nodes and their addresses, as a node that applied the system log up to
/// `applied` has them (`internal/members`).
#[derive(Default, Serialize, Deserialize)]
pub(crate) struct ToldMembers {
    pub(crate) applied: u64,
    pub(crate) members: BTreeMap<NodeId, String>,
}

/// This node's memory of its peers.
#[derive(Default)]
pub(crate) struct Peers {
    /// The members a peer named while this node had no system log ([`super::Node::learn_members`]).
    told: Mutex<ToldMembers>,
    /// The sealed channel to each peer, by address, opened or not.
    channels: Mutex<HashMap<String, Arc<SealedTransport>>>,
    /// The release each peer's verified attestation named, by address.
    releases: Mutex<HashMap<String, ReleaseSlot>>,
    /// Channels to peers being opened, by address: each in a task of its own
    /// ([`super::Node::connected`]).
    opening: Mutex<HashMap<String, Detached<Result<(), String>>>>,
    /// Nodes that callers claimed to be, by the transport key the address the
    /// cluster has for them attests, with the release that attestation named
    /// ([`super::Node::identify_peer`]).
    callers: Mutex<HashMap<[u8; 32], PeerIdentity>>,
    /// Attestations of claimed nodes under way, one for all who claim to be the same: each runs
    /// in a task of its own, so a caller that hangs up does not abort it.
    identifications: Mutex<HashMap<ClaimedNode, Detached<Attested>>>,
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

    /// Forget the release of the peer at `addr`, as a node that has not reached it yet. Not for one
    /// that answers: an open channel does not name it again.
    #[cfg(feature = "testing")]
    pub(super) fn forget_release(&self, addr: &str) {
        if let Ok(releases) = self.releases.lock() {
            if let Some(Ok(mut release)) = releases.get(addr).map(|slot| slot.lock()) {
                *release = None;
            }
        }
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
    /// a restarted node has a new key. Only if `still` holds, asked while no other is remembered.
    pub(super) fn remember_caller(
        &self,
        key: [u8; 32],
        identity: PeerIdentity,
        still: impl FnOnce() -> bool,
    ) -> bool {
        let Ok(mut callers) = self.callers.lock() else {
            return false;
        };
        if !still() {
            return false;
        }
        callers.retain(|_, p| p.node != identity.node);
        let _prev = callers.insert(key, identity);
        true
    }

    /// Who holds `key`, if the node `claimed` attests it: by the attestation of `claimed` under
    /// way, else by `attest`, started in a task of its own. One that began before this call may
    /// have asked the process a restart replaced, so it accepts a key but refuses none. The call
    /// waits [`CALLER_ATTEST_WAIT`]; the attestation goes on without it, up to
    /// [`CALLER_ATTEST_LIMIT`].
    pub(super) async fn identification(
        &self,
        key: [u8; 32],
        claimed: ClaimedNode,
        attest: impl Fn() -> futures_util::future::BoxFuture<'static, Attested>,
    ) -> Result<PeerIdentity, Unidentified> {
        use futures_util::FutureExt as _;
        use Unidentified::{NotNow, Refused};
        let limited = || {
            let (node, attesting) = (claimed.0, attest());
            async move {
                let attested = tokio::time::timeout(CALLER_ATTEST_LIMIT, attesting).await;
                attested.unwrap_or_else(|_| {
                    warn!(node, "a calling peer did not attest in time");
                    Err(NotNow)
                })
            }
            .boxed()
        };
        let identified = async {
            let mut began = false;
            for last in [false, true] {
                let attestation = detach(&self.identifications, claimed.clone(), || {
                    began = true;
                    limited()
                });
                match attestation.ok_or(NotNow)?.await.ok_or(NotNow)? {
                    Ok((attested, identity)) if attested == key => return Ok(identity),
                    Err(NotNow) => return Err(NotNow),
                    _ if began || last => break,
                    _ => {}
                }
            }
            Err(Refused)
        };
        let waited = tokio::time::timeout(CALLER_ATTEST_WAIT, identified).await;
        waited.unwrap_or(Err(NotNow))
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

/// The header a node names itself with on a peer request. A claim only: the
/// receiving node believes it once the session's proven key is the one that
/// node's address attests ([`Node::identify_peer`]).
pub const PEER_NODE_HEADER: &str = "x-calimero-node";

/// The header a leader answers a forwarded system write (`internal/system`) with: the log index
/// the command committed at in its shard's group. The forwarding node waits until its own replica
/// applied it before it answers its client; an answer without it (from a leader of an earlier
/// release) is answered at once, as before. The JSON body stays the command's output.
/// Spec: <https://calimero-network.github.io/core/protocol/write-path/#forwarded-system-writes-are-read-where-they-were-asked>
pub const APPLIED_INDEX_HEADER: &str = "x-calimero-applied-index";

/// The header a forwarded system write (`internal/system`) names the milliseconds left for it
/// with, so the leader stops waiting when the node that asked does. Without it the
/// leader waits its own time.
pub const WRITE_WITHIN_HEADER: &str = "x-calimero-write-within-ms";

/// The group [`APPLIED_INDEX_HEADER`]'s index is in: the forwarding node waits only when its own
/// replica of the command's shard is that group (a node that hosts no tenant group yet routes an
/// organization's command to root).
pub const APPLIED_GROUP_HEADER: &str = "x-calimero-applied-group";

/// How often a token's verification attests its issuer again (a token under
/// another key than the one attested: the issuer's data directory was
/// replaced), or tries one this node holds no key of: at most once per
/// issuer in this many seconds, so tokens naming an unreachable issuer are
/// refused at once instead of each waiting on it.
pub const ISSUER_RETRY_SECS: u64 = 5;

/// How long one attestation of a session issuer may take: a frozen issuer
/// would otherwise hold it for the HTTP client's 30 s.
pub const ISSUER_ATTEST_WAIT: Duration = Duration::from_secs(5);

/// How long a caller waits to be identified: as long as its request waits for an answer.
pub const CALLER_ATTEST_WAIT: Duration = FORWARD_TIMEOUT;

/// How long the attestation of a caller may take, whoever still waits on it: its node may wait
/// [`crate::attest::PEER_QUOTE_WAIT`] to make the quote, and Intel's collateral is fetched for it.
const CALLER_ATTEST_LIMIT: Duration = Duration::from_secs(30);

/// Whether a peer's receipt-key quote may be the unbound form a release
/// before [`crate::attest::RECEIPT_KEY_BOUND_SINCE`] makes (it binds no
/// cluster or node): only while the logged cluster version is below that
/// release (or not logged yet), so while a node on an earlier release may
/// still be in the cluster. Once every node runs it, the system leader logs a
/// cluster version at or above it, no older node is admitted again, and only
/// bound quotes count. A version that does not parse is not taken as earlier.
#[must_use]
pub fn takes_unbound_receipt_key(cluster_version: Option<&str>) -> bool {
    cluster_version.is_none_or(|v| {
        semver::Version::parse(v).is_ok_and(|v| {
            semver::Version::parse(crate::attest::RECEIPT_KEY_BOUND_SINCE).is_ok_and(|s| v < s)
        })
    })
}

/// At most this many issuers are attested at once ([`Node::warm_issuers`]).
pub const MAX_CONCURRENT_ISSUER_ATTESTS: usize = 8;

/// How often [`Node::warm_issuers`] runs besides on each system change: a
/// peer that could not be attested is tried again.
pub const ISSUER_WARM_EVERY: Duration = Duration::from_secs(2);

/// A peer's answer `v`, or the refusal it is.
fn answered(status: reqwest::StatusCode, v: Value) -> eyre::Result<Value> {
    if status.is_success() {
        return Ok(v);
    }
    let err: ApiError = serde_json::from_value(v)
        .unwrap_or_else(|_| ApiError::unavailable(&format!("peer answered {status}")));
    Err(err.into())
}

impl Node {
    /// `attestor` for a peer of this cluster: its quote queues apart from
    /// anyone's (`attest::Lane::Peer`).
    pub(super) fn peer_attestor(&self, attestor: HttpAttestor) -> crate::attest::PeerAttestor {
        crate::attest::PeerAttestor {
            attestor,
            cluster_key: self.cluster_key,
            cluster: self.config.cluster.clone(),
        }
    }

    /// The key this node proves its identified sealed handshakes to peers with.
    #[must_use]
    pub fn sealed_peer_proof(&self) -> calimero_sealed::PeerProofKey {
        super::sealed_peer_proof(&self.cluster_key, &self.config.cluster)
    }

    /// The secret peers present on internal routes (inside sealed channels).
    #[must_use]
    pub fn cluster_secret(&self) -> &str {
        &self.cluster_secret
    }

    /// The address node `id` is reached at, if it is a replica node: the
    /// directory's, else the one a peer named (`Node::learn_members`), else `--peers`', else the
    /// system group's membership's. A job node has
    /// none. A node struck from the fleet has the membership's alone, until it has left.
    #[must_use]
    pub fn replica_addr(&self, id: NodeId) -> Option<String> {
        self.addr_if(id, |n| n.role != NodeRole::Job)
    }

    /// Where node `id` is reached, as [`Node::replica_addr`] says, if it is not registered as a
    /// node that `admits` refuses.
    fn addr_if(&self, id: NodeId, admits: fn(&NodeRecord) -> bool) -> Option<String> {
        let (registered, struck) = self.sys(|s| {
            let node = s.fleet.nodes.get(&id);
            (
                node.map(|n| admits(n).then(|| n.addr.clone())),
                s.fleet.removed_nodes.contains(&id),
            )
        });
        registered.unwrap_or_else(|| {
            let told = (self.peers.told.lock())
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .members
                .get(&id)
                .cloned();
            let given = told.or_else(|| self.config.peers.get(&id).cloned());
            (given.filter(|_| !struck)).or_else(|| self.system.member_addr(id))
        })
    }

    /// While this node has no system log, ask its `--peers` who the members are: the list may be
    /// older than the leader, whose log this node would refuse.
    pub(super) async fn learn_members(&self) {
        if self.system.status().last_log.is_some() {
            return;
        }
        let me = self.config.node_id;
        let peers = self.config.peers.iter().filter(|(id, _)| **id != me);
        let nothing = &json!({});
        let asked = peers.map(|(_, addr)| async move {
            let answer =
                self.peer_post_at_most(addr, "internal/members", nothing, MAX_MEMBERS_BYTES);
            let answer = tokio::time::timeout(MEMBERS_WITHIN, answer).await;
            let Some(said) = (answer.ok().and_then(Result::ok))
                .and_then(|v| serde_json::from_value::<ToldMembers>(v).ok())
            else {
                return;
            };
            let told = self.peers.told.lock();
            let mut told = told.unwrap_or_else(std::sync::PoisonError::into_inner);
            if said.applied >= told.applied {
                *told = said;
            }
        });
        let _asked = futures_util::future::join_all(asked).await;
    }

    /// Where K_c may be delivered for node `id` (`cluster_key::recipient_addr`):
    /// the directory's address, else the system group's membership's; this
    /// node's `--peers` only before genesis.
    #[must_use]
    pub fn key_recipient_addr(&self, id: NodeId) -> Option<String> {
        let member = self.system.member_addr(id);
        self.sys(|s| crate::cluster_key::recipient_addr(s, member, &self.config.peers, id))
    }

    /// The address the cluster has for the replica node at `addr` (any spelling), from where
    /// [`Node::replica_addr`] takes it; a job node's address is refused even if `--peers`
    /// lists it.
    fn replica_addr_of(&self, addr: &str) -> Option<String> {
        let wanted = normalize_addr(addr);
        let is_wanted = |a: &String| normalize_addr(a) == wanted;
        let (job, known) = self.sys(|s| {
            let given = self.config.peers.iter();
            let given = given.filter(|(id, _)| !s.fleet.removed_nodes.contains(id));
            let mut known = s.replica_nodes().map(|n| &n.addr);
            (
                s.job_nodes().any(|n| is_wanted(&n.addr)),
                known
                    .find(|a| is_wanted(a))
                    .or_else(|| given.map(|(_, a)| a).find(|a| is_wanted(a)))
                    .cloned(),
            )
        });
        if job {
            return None;
        }
        known.or_else(|| self.system.member_addrs().into_iter().find(is_wanted))
    }

    fn peer(&self, addr: &str) -> eyre::Result<Arc<calimero_sealed::client::SealedTransport>> {
        let Some(addr) = self.replica_addr_of(addr) else {
            eyre::bail!("{addr} is not a node of this cluster");
        };
        let url: Url = addr.parse()?;
        self.peers.channel(&addr, |seen_release| {
            let attestor = self.peer_attestor(HttpAttestor {
                seen_release,
                policy: self.config.peer_policy(),
            });
            // Identified (Noise IK, with this node's transport key), so the peer
            // knows which node calls and can judge its release.
            Arc::new(calimero_sealed::client::SealedTransport::identified_as(
                url,
                self.http.clone(),
                Arc::new(attestor),
                self.transport.static_key(),
                self.sealed_peer_proof(),
            ))
        })
    }

    /// The sealed channel to the peer at `addr`, opened first if it is not.
    /// The opening (attesting the peer, then the handshake) runs in a task of
    /// its own: attesting a TDX peer takes about a second, Intel's collateral
    /// included, and openraft drops an RPC after one heartbeat (200 ms). Run
    /// inside the RPC, every attempt was dropped halfway and the next began
    /// again, so the channel never opened (eu-shared-2's system group kept no
    /// leader). Now the attempt outlives the RPC and the next one finds the
    /// channel open; one opening per peer runs at a time.
    pub(super) async fn connected(
        &self,
        addr: &str,
    ) -> eyre::Result<Arc<calimero_sealed::client::SealedTransport>> {
        use futures_util::FutureExt as _;
        let peer = self.peer(addr)?;
        if peer.is_open() {
            return Ok(peer);
        }
        let opening = (self.peers)
            .opening(addr, || {
                let peer = Arc::clone(&peer);
                async move { peer.connect().await.map_err(|e| format!("{e:#}")) }.boxed()
            })
            .ok_or_else(|| eyre::eyre!("too many peer channels are being opened"))?;
        let opened = opening.await.unwrap_or_else(|| Err("it panicked".into()));
        opened.map_err(|e| eyre::eyre!(e))?;
        Ok(peer)
    }

    /// POST JSON to a peer's internal route over its sealed channel.
    pub async fn peer_post(
        &self,
        addr: &str,
        path: &str,
        body: &(impl Serialize + ?Sized),
    ) -> eyre::Result<Value> {
        let (status, _applied, v) = self.peer_answer(addr, path, body, None, None).await?;
        answered(status, v)
    }

    /// [`Self::peer_post`] of an answer that is no longer than `most` bytes: one that is, is an error,
    /// and no more of it is read.
    pub async fn peer_post_at_most(
        &self,
        addr: &str,
        path: &str,
        body: &(impl Serialize + ?Sized),
        most: usize,
    ) -> eyre::Result<Value> {
        let answer = self.peer_answer(addr, path, body, None, Some(most));
        let (status, _applied, v) = answer.await?;
        answered(status, v)
    }

    /// [`Self::peer_post`] of a write that ends by `deadline` ([`WRITE_WITHIN_HEADER`]), with the
    /// group and log index the peer's answer names in [`APPLIED_GROUP_HEADER`] and
    /// [`APPLIED_INDEX_HEADER`], when it names both.
    pub(crate) async fn peer_post_applied(
        &self,
        addr: &str,
        path: &str,
        body: &(impl Serialize + ?Sized),
        deadline: tokio::time::Instant,
    ) -> eyre::Result<(Value, Option<(GroupId, u64)>)> {
        let (status, applied, v) = self
            .peer_answer(addr, path, body, Some(deadline), None)
            .await?;
        Ok((answered(status, v)?, applied))
    }

    /// [`Self::peer_post`] answering the status and body as the peer sent them, refusals
    /// included (a body that is not JSON reads as `null`), for a caller that tells a route
    /// the peer lacks (`404`) from one it refused.
    pub(crate) async fn peer_post_answer(
        &self,
        addr: &str,
        path: &str,
        body: &(impl Serialize + ?Sized),
    ) -> eyre::Result<(reqwest::StatusCode, Value)> {
        let (status, _applied, v) = self.peer_answer(addr, path, body, None, None).await?;
        Ok((status, v))
    }

    /// [`Self::peer_post_answer`] with the group and log index the peer named in
    /// [`APPLIED_GROUP_HEADER`] and [`APPLIED_INDEX_HEADER`], when it named both.
    async fn peer_answer(
        &self,
        addr: &str,
        path: &str,
        body: &(impl Serialize + ?Sized),
        deadline: Option<tokio::time::Instant>,
        most: Option<usize>,
    ) -> eyre::Result<(reqwest::StatusCode, Option<(GroupId, u64)>, Value)> {
        let peer = self.connected(addr).await?;
        #[cfg(feature = "testing")]
        crate::testing::pass_channel(&self.config.public_url).await;
        let url = calimero_sealed::client::resolve_path(&addr.parse()?, path)?;
        let mut req = self
            .http
            .post(url)
            .header("x-cluster-auth", &self.cluster_secret)
            .header(PEER_NODE_HEADER, self.config.node_id.to_string());
        if let Some(deadline) = deadline {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            req = req.header(WRITE_WITHIN_HEADER, left.as_millis().to_string());
        }
        let resp = peer.execute(req.json(body).build()?).await?;
        let status = resp.status();
        let number = |name: &str| {
            resp.headers()
                .get(name)
                .and_then(|h| h.to_str().ok())
                .and_then(|h| h.parse::<u64>().ok())
        };
        let applied = number(APPLIED_GROUP_HEADER).zip(number(APPLIED_INDEX_HEADER));
        let v: Value = if let Some(most) = most {
            let bytes = calimero_sealed::client::read_body_capped(resp, most).await?;
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        } else {
            resp.json().await.unwrap_or(Value::Null)
        };
        self.heed_removal(status, &v)?;
        Ok((status, applied, v))
    }

    /// Note a peer's refusal `v` that says this node was removed: this node's own refusal, once it
    /// believes the peer.
    pub(crate) fn heed_removal(
        &self,
        status: reqwest::StatusCode,
        v: &Value,
    ) -> Result<(), ApiError> {
        if status != reqwest::StatusCode::FORBIDDEN
            || v["error"].as_str() != Some(super::CALLER_REMOVED)
        {
            return Ok(());
        }
        self.told_removed(v["details"]["applied"].as_u64());
        self.refuse_once_removed()
    }

    /// A client's request passed on to a peer as it came (`api/relay.rs`): its method, path,
    /// query, `headers` and body, under this node's peer headers, which replace any the client
    /// sent. The peer's response is answered whatever its status, its body unread, so a stream
    /// passes through as it arrives.
    /// An error that wraps [`NotDelivered`] never reached the peer: its sealed channel could not
    /// be opened, or the connection was refused, so the request did not run there.
    pub(crate) async fn peer_relay(
        &self,
        addr: &str,
        method: reqwest::Method,
        path_and_query: &str,
        headers: reqwest::header::HeaderMap,
        body: axum::body::Bytes,
    ) -> eyre::Result<reqwest::Response> {
        let peer = self.connected(addr).await.wrap_err(NotDelivered)?;
        let url = calimero_sealed::client::resolve_path(&addr.parse()?, path_and_query)?;
        let req = (self.http.request(method, url))
            .headers(headers)
            .header("x-cluster-auth", &self.cluster_secret)
            .header(PEER_NODE_HEADER, self.config.node_id.to_string())
            .body(body)
            .build()?;
        peer.execute(req).await.map_err(|e| {
            if refused(&e) {
                e.wrap_err(NotDelivered)
            } else {
                e
            }
        })
    }

    /// A raw-body request to a peer's internal route; the refusal a peer answers is the error.
    pub(crate) async fn peer_raw(
        &self,
        addr: &str,
        method: reqwest::Method,
        path: &str,
        body: Option<axum::body::Bytes>,
    ) -> eyre::Result<reqwest::Response> {
        let peer = self.connected(addr).await?;
        let url = calimero_sealed::client::resolve_path(&addr.parse()?, path)?;
        let mut req = (self.http.request(method, url))
            .header("x-cluster-auth", &self.cluster_secret)
            .header(PEER_NODE_HEADER, self.config.node_id.to_string());
        if let Some(body) = body {
            req = req.body(body);
        }
        let resp = peer.execute(req.build()?).await?;
        let status = resp.status();
        if status.is_success() {
            return Ok(resp);
        }
        let v: Value = resp.json().await.unwrap_or(Value::Null);
        self.heed_removal(status, &v)?;
        let err: ApiError = serde_json::from_value(v)
            .unwrap_or_else(|_| ApiError::unavailable(&format!("peer answered {status}")));
        Err(err.into())
    }

    /// [`Self::peer_post`] for a request a peer should answer quickly: a call or
    /// read forwarded to an app's leader. A leader that stopped answering (frozen,
    /// partitioned) is replaced by an election in a few seconds, so the caller
    /// gives up after [`FORWARD_TIMEOUT`] and retries at the new leader instead of
    /// waiting out the HTTP timeout. Forwarded calls carry an idempotency key, so
    /// the retry replays one that did commit.
    pub async fn peer_forward(&self, addr: &str, path: &str, body: &Value) -> eyre::Result<Value> {
        tokio::time::timeout(FORWARD_TIMEOUT, self.peer_post(addr, path, body))
            .await
            .map_err(|_| eyre::eyre!("{addr} did not answer {path} within {FORWARD_TIMEOUT:?}"))?
    }

    /// Open a streaming GET to a peer (for events).
    pub async fn peer_stream(
        &self,
        addr: &str,
        path_and_query: &str,
    ) -> eyre::Result<reqwest::Response> {
        let peer = self.peer(addr)?;
        let base: Url = addr.parse()?;
        let url = base.join(path_and_query)?;
        let req = self
            .http
            .get(url)
            .header("x-cluster-auth", &self.cluster_secret)
            .header(PEER_NODE_HEADER, self.config.node_id.to_string())
            .build()?;
        peer.execute(req).await
    }

    /// Which node holds `key`, the transport key a caller proved on an
    /// identified session, claiming to be node `claimed`: the node registered
    /// (or in `--peers`) at an address whose attestation names that key, and
    /// the release that same attestation names. Attested here, with a fresh
    /// nonce, at the address the cluster has for `claimed`; cached by key (a
    /// key lives as long as the process holding it). [`Unidentified::Refused`] when
    /// the claim does not hold: no such node, removed, or another key there.
    ///
    /// The attestation runs in a task of its own (`detach`): it takes
    /// longer than a Raft RPC may (about a second on TDX), and a caller that
    /// gives up must not abort it, or no RPC from that peer is ever taken.
    pub async fn identify_peer(
        &self,
        key: [u8; 32],
        claimed: NodeId,
    ) -> Result<PeerIdentity, Unidentified> {
        self.identify(key, claimed, Self::is_peer).await
    }

    /// [`Node::identify_peer`] for a Raft message, whose sender may also be leaving the system group
    /// ([`Node::is_raft_sender`]) or have left it leading (`Node::is_last_leader`).
    pub async fn identify_raft_sender(
        &self,
        key: [u8; 32],
        claimed: NodeId,
    ) -> Result<PeerIdentity, Unidentified> {
        let sender = |n: &Self, id| n.is_raft_sender(id) || n.is_last_leader(id);
        self.identify(key, claimed, sender).await
    }

    async fn identify(
        &self,
        key: [u8; 32],
        claimed: NodeId,
        admits: fn(&Self, NodeId) -> bool,
    ) -> Result<PeerIdentity, Unidentified> {
        use futures_util::FutureExt as _;
        use Unidentified::{NotNow, Refused};
        let admitted = |p: PeerIdentity| admits(self, p.node).then_some(p).ok_or(Refused);
        if let Some(p) = self.peers.cached_caller(&key, claimed) {
            return admitted(p);
        }
        if !admits(self, claimed) {
            return Err(Refused);
        }
        let addr = self.attested_at(claimed).ok_or(Refused)?;
        let url: Url = addr.parse().map_err(|_| Refused)?;
        // What the task needs, and the node only weakly: a stopping node must
        // not be kept alive (its store open) by an attestation under way.
        let (http, policy) = (self.http.clone(), self.config.peer_policy());
        let (cluster_key, cluster) = (self.cluster_key, self.config.cluster.clone());
        let node = self.this.lock().map_err(|_| NotNow)?.clone();
        let attest = || {
            let (node, http, url) = (node.clone(), http.clone(), url.clone());
            let release = Arc::new(Mutex::new(None));
            #[cfg(feature = "testing")]
            let data_dir = self.config.data_dir.clone();
            let attestor = crate::attest::PeerAttestor {
                attestor: HttpAttestor {
                    seen_release: Arc::clone(&release),
                    policy: policy.clone(),
                },
                cluster_key,
                cluster: cluster.clone(),
            };
            let addr = addr.clone();
            async move {
                let attesting =
                    calimero_sealed::client::Attest::attest_transport_key(&attestor, &http, &url);
                let attested = attesting.await.map_err(|e| {
                    warn!(node = claimed, error = %format!("{e:#}"), "could not attest a calling peer");
                    unidentified(&e)
                })?;
                #[cfg(feature = "testing")]
                crate::testing::park_caller_check(&data_dir).await;
                let identity = PeerIdentity {
                    node: claimed,
                    release: release.lock().map_err(|_| NotNow)?.clone(),
                };
                let node = node.upgrade().ok_or(NotNow)?;
                // Moved meanwhile: this key is the one its old address attests.
                let there = || node.attested_at(claimed) == Some(addr);
                let kept = (node.peers).remember_caller(attested, identity.clone(), there);
                kept.then_some((attested, identity)).ok_or(NotNow)
            }
            .boxed()
        };
        let identified = self
            .peers
            .identification(key, (claimed, addr.clone()), attest)
            .await;
        if identified == Err(Refused) {
            warn!(
                node = claimed,
                "a peer called with a key its node's address does not attest"
            );
        }
        #[cfg(feature = "testing")]
        crate::testing::park_checked_caller(&self.config.data_dir).await;
        identified.and_then(admitted)
    }

    /// Whether `id` is a node of this cluster: registered as a replica node (or
    /// in `--peers`, if not registered as a job node) and not removed, or still a
    /// voter or learner of the system group by the newest membership this node has
    /// written, committed or not.
    #[must_use]
    pub fn is_peer(&self, id: NodeId) -> bool {
        id != self.config.node_id
            && (self.sys(|s| !s.fleet.removed_nodes.contains(&id))
                && self.replica_addr(id).is_some()
                || self.system.member_addr(id).is_some())
    }

    /// Whether `id` may send this node Raft messages: a peer, or a node whose removal from the
    /// system group is not known here to be committed. A leader that removes itself sends its log
    /// until then.
    #[must_use]
    pub fn is_raft_sender(&self, id: NodeId) -> bool {
        id != self.config.node_id
            && (self.is_peer(id) || self.system.committed_member_addr(id).is_some())
    }

    /// Whether this node follows `id` still as the system group's leader, in the group or not.
    pub(crate) fn is_last_leader(&self, id: NodeId) -> bool {
        self.system.status().leader == Some(id) && id != self.config.node_id
    }

    /// Where node `id`, a job node or not, is reached ([`Node::replica_addr`]).
    pub(super) fn addr_of(&self, id: NodeId) -> Option<String> {
        self.addr_if(id, |_| true)
    }

    /// Where a caller that claims to be node `id` is attested: [`Node::addr_of`], or, for a node on
    /// its way out of the system group, where the committed membership has it.
    pub(crate) fn attested_at(&self, id: NodeId) -> Option<String> {
        self.addr_of(id)
            .or_else(|| self.system.committed_member_addr(id))
    }

    /// The node that issued a session (`claims.node`), as this node attested
    /// it: its receipt key and release, from one receipt-key quote fetched at
    /// the address the cluster has for it (this node itself: its own).
    /// Answered from what this node attested before ([`Self::warm_issuers`]
    /// attests every peer ahead of time), so a session outlives its issuer.
    /// Attested here only when this node holds no key for it, or with
    /// `refresh` (a token under another key), each at most every
    /// [`ISSUER_RETRY_SECS`] and within [`ISSUER_ATTEST_WAIT`]; an attestation
    /// that fails leaves the key held before. `None` for a node that is not
    /// (or no longer) a peer, and for one never attested.
    pub async fn session_issuer(&self, id: NodeId, refresh: bool) -> Option<Issuer> {
        if id == self.config.node_id {
            return Some(Issuer {
                key: self.receipt_public(),
                release: Some(self.own_release()),
                at: crate::types::now_secs(),
            });
        }
        if !self.is_peer(id) {
            // Removed: its sessions stop verifying with the removal.
            self.peers.forget_issuer(id);
            return None;
        }
        let known = self.known_issuer(id);
        if known.is_some() && !refresh {
            return known;
        }
        let now = crate::types::now_secs();
        if !self.peers.issuer_try_due(id, now, ISSUER_RETRY_SECS) {
            return known;
        }
        self.attest_issuer(id).await.or(known)
    }

    /// The issuer `id` as this node last attested it, without reaching it.
    #[must_use]
    pub fn known_issuer(&self, id: NodeId) -> Option<Issuer> {
        self.peers.known_issuer(id)
    }

    /// Attest peer `id`'s receipt key at the address the cluster has for it,
    /// within [`ISSUER_ATTEST_WAIT`], under the peer policy, and keep it with
    /// the release the same quote names. `None` (and the key held before kept)
    /// when it cannot be attested.
    async fn attest_issuer(&self, id: NodeId) -> Option<Issuer> {
        let addr = self.addr_of(id)?;
        let nonce = calimero_identity::random::<32>();
        let mut url =
            calimero_sealed::client::resolve_path(&addr.parse().ok()?, "attestation").ok()?;
        let _q = url
            .query_pairs_mut()
            .append_pair("nonce", &hex::encode(nonce))
            .append_pair("purpose", "receipts");
        let attested = tokio::time::timeout(ISSUER_ATTEST_WAIT, async {
            let doc: crate::attest::AttestationDoc = self
                .http
                .get(url)
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?
                .json()
                .await
                .ok()?;
            // Bound to this cluster and the node asked for: the address
            // answers in the clear, so another node's quote is refused.
            let policy = self.config.peer_policy();
            let bound =
                crate::attest::verify_receipt_key(&doc, &nonce, &self.config.cluster, id, &policy)
                    .await;
            let logged = self.sys(|s| s.cluster_version.clone());
            let attested = match bound {
                Ok(attested) => Ok(attested),
                // A peer still on an earlier release quotes the unbound form,
                // taken only while the cluster runs that release too.
                Err(bound) if takes_unbound_receipt_key(logged.as_deref()) => {
                    crate::attest::verify_unbound_receipt_key(&doc, &nonce, &policy)
                        .await
                        .map_err(|unbound| eyre::eyre!("{bound:#}; unbound: {unbound:#}"))
                }
                Err(bound) => Err(bound),
            };
            let (key, _governance) = attested
                .map_err(|e| {
                    warn!(node = id, error = %format!("{e:#}"), "could not attest a session issuer");
                })
                .ok()?;
            Some((key, doc.release.version))
        })
        .await
        .ok()
        .flatten();
        let (key, release) = attested?;
        let issuer = Issuer {
            key,
            release: Some(release),
            at: crate::types::now_secs(),
        };
        self.peers.keep_issuer(id, issuer.clone());
        Some(issuer)
    }

    /// Attest every peer's session-signing key this node holds none of yet
    /// (at most [`MAX_CONCURRENT_ISSUER_ATTESTS`] at once, each within
    /// [`ISSUER_ATTEST_WAIT`]), and drop the keys of nodes that are no longer
    /// peers. Run at start and on every system change (`lib.rs`), so a token is
    /// verified without reaching its issuer, which may be stopped or frozen by
    /// then.
    pub async fn warm_issuers(&self) {
        let candidates: BTreeSet<NodeId> = self
            .sys(|s| s.fleet.nodes.keys().copied().collect::<BTreeSet<_>>())
            .into_iter()
            .chain(self.config.peers.keys().copied())
            .collect();
        let peers: BTreeSet<NodeId> = candidates
            .into_iter()
            .filter(|id| self.is_peer(*id))
            .collect();
        let Some(missing) = self.peers.issuers_missing(&peers) else {
            return;
        };
        futures_util::stream::iter(missing)
            .for_each_concurrent(MAX_CONCURRENT_ISSUER_ATTESTS, |id| async move {
                if self.attest_issuer(id).await.is_none() {
                    debug!(node = id, "session issuer not attested yet");
                }
            })
            .await;
    }
}

#[cfg(test)]
mod unbound_receipt_key_tests {
    use super::takes_unbound_receipt_key;
    use crate::attest::RECEIPT_KEY_BOUND_SINCE;

    /// A cluster rolling from the release before takes its nodes' unbound
    /// quotes; once the cluster version reaches the bound form's release, it
    /// does not.
    #[test]
    fn only_a_cluster_still_on_an_earlier_release_takes_unbound_quotes() {
        assert!(takes_unbound_receipt_key(Some("1.0.0-rc.18")));
        assert!(takes_unbound_receipt_key(None));
        assert!(!takes_unbound_receipt_key(Some(RECEIPT_KEY_BOUND_SINCE)));
        assert!(!takes_unbound_receipt_key(Some("1.0.0")));
        assert!(!takes_unbound_receipt_key(Some("garbage")));
    }
}

/// Marks a relayed request that never reached the peer ([`Node::peer_relay`]): the request did
/// not run there, so it may go to another holder without running twice.
#[derive(Debug, Clone, Copy)]
pub(crate) struct NotDelivered;

impl std::fmt::Display for NotDelivered {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the peer was not reached")
    }
}

/// Whether `e` is a refused connection: the request was never sent.
fn refused(e: &eyre::Report) -> bool {
    e.chain().any(|c| {
        c.downcast_ref::<reqwest::Error>()
            .is_some_and(reqwest::Error::is_connect)
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU8, Ordering};

    use eyre::WrapErr as _;
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};

    use super::{
        detach, unidentified, Arc, Duration, HttpAttestor, PeerIdentity, Peers, Unidentified,
        CALLER_ATTEST_LIMIT, CALLER_ATTEST_WAIT, MAX_DETACHED,
    };
    use crate::attest::{Policy, VerifierUnavailable};

    #[tokio::test]
    async fn no_more_than_the_limit_is_under_way_at_once() {
        use futures_util::FutureExt as _;
        let map = std::sync::Mutex::default();
        let (done, wait) = tokio::sync::watch::channel(false);
        let start = |k: usize| {
            let mut wait = wait.clone();
            detach(&map, k, || {
                async move { wait.wait_for(|done| *done).await.is_ok() }.boxed()
            })
        };
        let under_way: Vec<_> = (0..MAX_DETACHED).filter_map(start).collect();
        assert_eq!(under_way.len(), MAX_DETACHED);
        assert!(start(MAX_DETACHED).is_none(), "one too many");
        assert!(start(0).is_some(), "waits for the one under way");
        done.send_replace(true);
        assert!(futures_util::future::join_all(under_way)
            .await
            .iter()
            .all(|ok| *ok == Some(true)));
        assert!(start(MAX_DETACHED).is_some(), "the finished ones make room");
    }

    /// Each attestation of node 2 answers the next key: a restart lies between them.
    #[tokio::test]
    async fn all_who_claim_to_be_a_node_share_its_attestation() {
        use futures_util::FutureExt as _;
        let (peers, asked) = (Peers::default(), AtomicU8::new(0));
        let claim = |key: u8| {
            peers.identification([key; 32], (2, "http://peer/".to_owned()), || {
                let nth = asked.fetch_add(1, Ordering::Relaxed) + 1;
                let identity = PeerIdentity {
                    node: 2,
                    release: None,
                };
                async move {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                    Ok(([nth; 32], identity))
                }
                .boxed()
            })
        };
        let (wrong, one, same) = tokio::join!(claim(9), claim(1), claim(1));
        assert_eq!(wrong, Err(Unidentified::Refused));
        assert!(one.is_ok() && same.is_ok(), "a wrong claim keeps none out");
        assert_eq!(asked.load(Ordering::Relaxed), 1);

        let (wrong, restarted) = tokio::join!(claim(9), claim(3));
        assert_eq!(wrong, Err(Unidentified::Refused));
        assert!(
            restarted.is_ok(),
            "only one that began after it may refuse it"
        );
        assert_eq!(asked.load(Ordering::Relaxed), 3);

        let (_other, wrong) = tokio::join!(claim(4), claim(9));
        assert_eq!(wrong, Err(Unidentified::Refused), "refused by a later one");
    }

    /// Node 2, attested by whatever `attest` does.
    async fn claim<F>(peers: &Peers, attest: impl Fn() -> F) -> Result<PeerIdentity, Unidentified>
    where
        F: std::future::Future<Output = super::Attested> + Send + 'static,
    {
        use futures_util::FutureExt as _;
        let claimed = (2, "http://peer/".to_owned());
        (peers.identification([1; 32], claimed, || attest().boxed())).await
    }

    fn node_2() -> PeerIdentity {
        PeerIdentity {
            node: 2,
            release: None,
        }
    }

    /// A caller waits its own time, and an attestation under way keeps a new one from starting
    /// only up to its limit.
    #[tokio::test(start_paused = true)]
    async fn an_attestation_outlasts_its_callers_up_to_its_limit() {
        let (peers, asked) = (Peers::default(), AtomicU8::new(0));
        let start = tokio::time::Instant::now();
        while asked.load(Ordering::Relaxed) < 2 {
            let called = tokio::time::Instant::now();
            let silent = claim(&peers, || {
                asked.fetch_add(1, Ordering::Relaxed);
                std::future::pending()
            });
            assert_eq!(silent.await, Err(Unidentified::NotNow));
            assert!(called.elapsed() < CALLER_ATTEST_WAIT + Duration::from_millis(10));
        }
        let began = start.elapsed() - CALLER_ATTEST_WAIT;
        let limit = CALLER_ATTEST_LIMIT..CALLER_ATTEST_LIMIT + CALLER_ATTEST_WAIT;
        assert!(limit.contains(&began), "the second began after {began:?}");
    }

    #[tokio::test]
    async fn an_attestation_that_panics_makes_room_for_the_next() {
        let peers = Peers::default();
        let failed = claim(&peers, || async { panic!("on purpose") }).await;
        assert_eq!(failed, Err(Unidentified::NotNow));
        let next = claim(&peers, || async { Ok(([1; 32], node_2())) }).await;
        assert!(next.is_ok(), "{next:?}");
    }

    /// No other key is remembered between the last look at the cluster's record and this one.
    #[test]
    fn a_key_is_remembered_in_one_step_with_its_last_check() {
        let peers = Peers::default();
        let alone = || peers.callers.try_lock().is_err();
        assert!(peers.remember_caller([1; 32], node_2(), alone));
        assert!(!peers.remember_caller([3; 32], node_2(), || false));
        assert!(peers.cached_caller(&[1; 32], 2).is_some(), "it stays");
        assert!(peers.cached_caller(&[3; 32], 2).is_none());
    }

    #[tokio::test]
    async fn only_an_attestation_without_an_answer_may_be_asked_for_again() {
        let down = eyre::Report::new(VerifierUnavailable("pcs".into())).wrap_err("verify");
        assert_eq!(unidentified(&down), Unidentified::NotNow);
        let nobody = reqwest::get("http://127.0.0.1:1/").await;
        let nobody = nobody.wrap_err("attest").unwrap_err();
        assert_eq!(unidentified(&nobody), Unidentified::NotNow);
        let verdict = eyre::eyre!("the release is not allowed").wrap_err("verify");
        assert_eq!(unidentified(&verdict), Unidentified::Refused);
    }

    /// An address that answers with no attestation is judged; one that is busy, or whose answer
    /// is cut off, is not.
    #[tokio::test]
    async fn an_answer_that_is_no_attestation_is_final() {
        for (answer, says) in [
            (
                "400 Bad Request\r\ncontent-length: 0\r\n\r\n",
                Unidentified::Refused,
            ),
            (
                "404 Not Found\r\ncontent-length: 0\r\n\r\n",
                Unidentified::Refused,
            ),
            (
                "200 OK\r\ncontent-length: 2\r\n\r\n{}",
                Unidentified::Refused,
            ),
            (
                "200 OK\r\ncontent-length: 99\r\n\r\n{}",
                Unidentified::NotNow,
            ),
            (
                "503 Busy\r\ncontent-length: 0\r\n\r\n",
                Unidentified::NotNow,
            ),
        ] {
            let at = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!("http://{}/", at.local_addr().unwrap());
            let served = tokio::spawn(async move {
                let (mut caller, _) = at.accept().await.unwrap();
                let _asked = caller.read(&mut [0; 4096]).await.unwrap();
                let answer = format!("HTTP/1.1 {answer}");
                caller.write_all(answer.as_bytes()).await.unwrap();
            });
            let attestor = HttpAttestor {
                policy: Policy::default(),
                seen_release: Arc::default(),
            };
            let (http, url) = (reqwest::Client::new(), url.parse().unwrap());
            let attested = attestor.attest_with(&http, &url, |r, _| r).await;
            served.await.unwrap();
            assert_eq!(unidentified(&attested.unwrap_err()), says, "{answer}");
        }
    }
}
