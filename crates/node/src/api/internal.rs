//! The API's routes for the peer routes (`/internal/*`) between the cluster's nodes.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use crate::node::Unidentified;

const INSTALL_POLL: std::time::Duration = std::time::Duration::from_millis(50); // between two looks at a replica that installs

#[derive(Deserialize)]
struct TakeChallengeBody {
    id: String,
}

/// A peer finishes a ceremony this node began: hand it the challenge, once.
async fn internal_challenge_take(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<TakeChallengeBody>,
) -> ApiResult {
    let _caller = request_peer(&node, &headers, key).await?;
    let p = take_local(&node, &body.id)?;
    Ok(Json(
        serde_json::to_value(p).map_err(|e| ApiError::internal(&e.to_string()))?,
    ))
}

/// A peer opens the app of an account request this node holds: hand it over, once.
async fn internal_account_take(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<TakeChallengeBody>,
) -> ApiResult<Json<crate::account_page::Opening>> {
    let _caller = request_peer(&node, &headers, key).await?;
    crate::account_page::take_opening(&node, &body.id).map(Json)
}

/// A presence update another node took (and authenticated).
async fn internal_presence(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(u): Json<crate::presence::Update>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &u.app).await?;
    let _applied = node.presence.apply(&u, crate::types::now_ms());
    Ok(Json(json!({})))
}

pub(super) fn peer_only(node: &Node, headers: &HeaderMap) -> Result<(), ApiError> {
    let ok = headers
        .get("x-cluster-auth")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| ct_eq(v.as_bytes(), node.cluster_secret().as_bytes()));
    if ok {
        Ok(())
    } else {
        Err(ApiError::forbidden("peers only"))
    }
}

/// Who called an internal route, as this node verified it.
pub type PeerCaller = crate::node::PeerIdentity;

/// A peer request's caller: the cluster secret, and an identified session
/// whose proven key the claimed node's address attests (`x-calimero-node`
/// names it); an anonymous session is refused. The cluster secret alone
/// authorizes no data access: each route judges the caller.
pub(crate) async fn peer(
    node: &Node,
    headers: &HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> Result<PeerCaller, ApiError> {
    #[cfg(feature = "testing")]
    crate::testing::frozen(&node.config.public_url).await;
    let (key, claimed) = claimed_peer(node, headers, key)?;
    node.identify_peer(key, claimed)
        .await
        .map_err(|e| not_identified(node, claimed, e))
}

/// [`peer`] for the Raft routes, which also take a node on its way out of the system group
/// (`Node::is_raft_sender`) and the leader that has left it; [`admit_raft`] holds both to that group.
async fn raft_sender(
    node: &Node,
    headers: &HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> Result<PeerCaller, ApiError> {
    #[cfg(feature = "testing")]
    crate::testing::frozen(&node.config.public_url).await;
    let (key, claimed) = claimed_peer(node, headers, key)?;
    node.identify_raft_sender(key, claimed)
        .await
        .map_err(|e| not_identified(node, claimed, e))
}

/// The caller of a route that serves a request ([`request_peer`]).
pub(crate) struct RequestPeer {
    caller: PeerCaller,
    /// Whether this node caught up with root since the request came.
    caught_up: bool,
}

/// [`peer`] for a route that serves a request: a final refusal only once caught up with root, else
/// `503`. The routes of Raft, of the system groups' read indexes and of the nodes' own upkeep take
/// [`peer`].
pub(crate) async fn request_peer(
    node: &Node,
    headers: &HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> Result<RequestPeer, ApiError> {
    #[cfg(feature = "testing")]
    crate::testing::frozen(&node.config.public_url).await;
    let (key, claimed) = claimed_peer(node, headers, key)?;
    let known = || (node.is_peer(claimed), node.attested_at(claimed));
    let before = known();
    let mut identified = node.identify_peer(key, claimed).await;
    let caught_up = matches!(identified, Err(Unidentified::Refused));
    if caught_up {
        crate::node::require_caught_up(node.caught_up_to_refuse().await)?;
        if known() != before {
            identified = node.identify_peer(key, claimed).await;
        }
    }
    identified
        .map(|caller| RequestPeer { caller, caught_up })
        .map_err(|e| not_identified(node, claimed, e))
}

/// The routes [`known_peer`] holds to [`peer`], as their handlers do.
pub(super) const PEER_ROUTES: [&str; 11] = [
    "/internal/app-members",
    "/internal/backup-base",
    "/internal/blob/delete",
    "/internal/clock",
    "/internal/digests",
    "/internal/members",
    "/internal/read-index",
    "/internal/runtime",
    "/internal/session/index",
    "/internal/system/index",
    "/internal/tenant/index",
];

/// The caller check the handler of `path` makes, made before its body is read.
pub(super) async fn known_peer(
    node: &Node,
    path: &str,
    headers: &HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> Result<(), ApiError> {
    if matches!(path, "/internal/raft" | "/internal/raft-batch") {
        raft_sender(node, headers, key).await.map(drop)
    } else if PEER_ROUTES.contains(&path) {
        peer(node, headers, key).await.map(drop)
    } else {
        request_peer(node, headers, key).await.map(drop)
    }
}

fn not_identified(node: &Node, claimed: calimero_log::NodeId, e: Unidentified) -> ApiError {
    match e {
        Unidentified::Refused => refuse_caller(
            node,
            claimed,
            "the calling node's address does not attest the key it proved",
        ),
        Unidentified::NotNow => {
            ApiError::unavailable_now("the calling node cannot be attested now; try again")
        }
    }
}

/// The final refusal of a caller: that it was removed, once it has left, else `why`.
fn refuse_caller(node: &Node, caller: calimero_log::NodeId, why: &str) -> ApiError {
    if node.has_left(caller) {
        return ApiError::new(
            403,
            crate::node::CALLER_REMOVED,
            "the calling node was removed from the cluster",
        )
        .with_details(json!({ "applied": node.system.applied() }));
    }
    ApiError::forbidden(why)
}

/// The key a peer request's session proved and the node it claims to be, not yet verified.
fn claimed_peer(
    node: &Node,
    headers: &HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> Result<([u8; 32], calimero_log::NodeId), ApiError> {
    peer_only(node, headers)?;
    let Some(Extension(calimero_sealed::PeerKey(key))) = key else {
        return Err(ApiError::forbidden(
            "peers identify themselves (an identified sealed session)",
        ));
    };
    let claimed = headers
        .get(crate::node::PEER_NODE_HEADER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .ok_or_else(|| ApiError::forbidden("name the calling node (x-calimero-node)"))?;
    Ok((key, claimed))
}

/// The inbound twin of `Node::may_send`: take only a node of this cluster whose verified release is
/// approved to hold `app`'s data.
fn caller_may_hold(
    node: &Node,
    caller: &PeerCaller,
    app: &crate::types::AppRecord,
) -> Result<(), ApiError> {
    if !node.sys(|s| s.release_may_hold(app, caller.release.as_deref())) {
        return Err(ApiError::forbidden(NOT_APPROVED));
    }
    // Last, so that it is no older than the approval read above.
    if !node.is_peer(caller.node) {
        return Err(refuse_caller(node, caller.node, NOT_A_NODE));
    }
    Ok(())
}

/// What [`caller_may_hold`] refuses a release with.
const NOT_APPROVED: &str = "the calling node's release is not approved for this app's data";
/// What [`caller_may_hold`] refuses a caller with that is no node of this cluster.
const NOT_A_NODE: &str = "the calling node is no longer a node of this cluster";

/// [`caller_may_hold`] for an app named by id. The refusal is final (`403`) only once this node
/// caught up with root, which may hold an approval or an app not applied here yet; else `503`.
pub(super) async fn caller_may_hold_app(
    node: &Node,
    peer: &RequestPeer,
    app_id: &str,
) -> Result<(), ApiError> {
    let judge = || {
        let app = node.sys(|s| s.apps.records.get(app_id).cloned());
        caller_may_hold(
            node,
            &peer.caller,
            &app.ok_or_else(|| ApiError::forbidden("no such app"))?,
        )
    };
    let judged = judge();
    if judged.is_ok() || peer.caught_up {
        return judged;
    }
    crate::node::require_caught_up(node.caught_up_to_refuse().await)?;
    judge()
}

/// The apps hosted here whose state `holds` what a peer asks for, and whether the state of
/// another cannot be read now, as its replica here installs a snapshot.
fn hosted_holders(
    node: &Node,
    holds: impl Fn(&crate::app::AppMachine) -> bool,
) -> (Vec<crate::types::AppRecord>, bool) {
    let mut unread = false;
    let mut apps: Vec<crate::types::AppRecord> =
        node.sys(|s| s.apps.records.values().cloned().collect());
    apps.retain(|a| {
        let Some(g) = node.hosted_even_empty(&a.app_id) else {
            return false;
        };
        // Read before and after: an install may begin or end in between.
        let installs = g.installing();
        let copy = node.hosted(&a.app_id).filter(|_| !installs);
        let held = copy.is_some_and(|g| g.read_local(|m, _| holds(m)));
        unread |= installs || (!held && g.installing());
        held
    });
    (apps, unread)
}

/// Whether an app hosted here that `holds` the bytes `caller` asks for lets it have them; `None`
/// if no app here holds them. An installing replica cannot say: it is asked again for as long as
/// a request may wait, then `503`.
async fn may_have(
    node: &Node,
    caller: &PeerCaller,
    holds: impl Fn(&crate::app::AppMachine) -> bool,
) -> Result<Option<bool>, ApiError> {
    let until = tokio::time::Instant::now() + node.request_wait();
    loop {
        let (holders, unread) = hosted_holders(node, &holds);
        let allowed = (holders.iter()).any(|app| caller_may_hold(node, caller, app).is_ok());
        if allowed || !unread {
            return Ok((!holders.is_empty()).then_some(allowed));
        }
        if tokio::time::Instant::now() >= until {
            return Err(ApiError::unavailable("a replica here installs a snapshot"));
        }
        tokio::time::sleep(INSTALL_POLL).await;
    }
}

/// `POST /internal/cluster-key`: a new node (often of another mero-tee
/// release, so without the cluster secret) asks for K_c. It is delivered, not
/// answered: to the address the cluster has for that node id
/// (`Node::key_recipient_addr`: registered or a system member; this node's
/// `--peers` only before genesis), inside a sealed channel to the key the TD
/// there attests (`cluster_key::deliver`), once the release it attests may hold
/// every app's data (`Node::may_give_cluster_key`) and the cluster still has it at that
/// address. Refused before this node's system group is formed or while this node is behind
/// that group's leader, or behind what it knows is committed (`503`), for another cluster, an
/// unknown or removed node id, an unapproved release, or on a node that is not the cluster's; at most
/// `MAX_CONCURRENT_KEY_RELEASES` at once are attested, and `MAX_HELD_KEY_REQUESTS` held in all.
async fn internal_cluster_key(
    State(node): State<Arc<Node>>,
    Json(body): Json<crate::cluster_key::Request>,
) -> ApiResult {
    let busy = || ApiError::new(429, "BUSY", "too many cluster-key requests; retry");
    let _held = node.key_requests.try_acquire().map_err(|_| busy())?;
    let attesting = node.key_releases.try_acquire().map_err(|_| busy())?;
    if body.cluster != node.config.cluster {
        return Err(ApiError::forbidden("another cluster"));
    }
    // Before then no node is of this cluster, and a founder may still start over under another key.
    if !matches!(node.system.raft().is_initialized().await, Ok(true)) {
        return Err(ApiError::unavailable(
            "this node's system group is not formed yet: ask again",
        ));
    }
    let id = body.node;
    if node.sys(|s| s.job_nodes().any(|n| n.id == id)) {
        return Err(ApiError::forbidden(
            "a job node never holds the cluster key",
        ));
    }
    let unknown =
        || ApiError::forbidden("not a node of this cluster: register it (/ops/nodes) first");
    let addr = node.key_recipient_addr(id).ok_or_else(unknown)?;
    let undelivered = |e: eyre::Report| {
        warn!(node = id, error = %format!("{e:#}"), "could not deliver the cluster key");
        ApiError::forbidden("the cluster key could not be delivered to that node's address")
    };
    let to = crate::cluster_key::attest_recipient(&node.config, &node.http, &addr)
        .await
        .map_err(undelivered)?;
    drop(attesting);
    #[cfg(feature = "testing")]
    crate::testing::key_request_attested(&node.config.public_url).await;
    // Without a leader's answer this node goes by what it knows is committed: a cluster without a
    // majority must still give its key to the replacement that restores it.
    let (index, fresh) = if node.awaits_the_first_leader() {
        (None, false)
    } else {
        node.sys_caught_up_index(super::KEY_ROUNDS_WAIT).await
    };
    node.refuse_clients_once_struck()?;
    let known = || Some(node.system.metrics().local_committed?.index);
    if index.or_else(known) > Some(node.system.applied()) {
        return Err(ApiError::unavailable(
            "this node has not caught up with the system group: ask again",
        ));
    }
    if node.key_recipient_addr(id).as_ref() != Some(&addr) {
        return Err(unknown());
    }
    if !node.may_give_cluster_key(&to.release, fresh) {
        warn!(node = id, release = %to.release, "no cluster key for a release not every app's approver approved");
        return Err(ApiError::new(
            403,
            "RELEASE_NOT_APPROVED",
            "that node's release is not approved for every app of this cluster: approve it first",
        ));
    }
    crate::cluster_key::deliver(&node.http, &to, &body.token, node.cluster_key())
        .await
        .map_err(undelivered)?;
    info!(node = id, "delivered the cluster key");
    Ok(Json(json!({ "delivered": true })))
}

#[derive(Deserialize)]
struct RaftBody {
    group: u64,
    /// The node the sender meant (`PeerTransport::send`). Absent from a peer
    /// on a release before it; accepted then, until every peer sends it.
    #[serde(default)]
    target: Option<calimero_log::NodeId>,
    rpc: calimero_log::RpcRequest,
}

async fn internal_raft(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<RaftBody>,
) -> ApiResult {
    #[cfg(feature = "testing")]
    crate::testing::raft_delayed(&node.config.public_url).await;
    let caller = raft_sender(&node, &headers, key).await?;
    #[cfg(feature = "testing")]
    if crate::testing::raft_from_held(&node.config.public_url, caller.node) {
        return Err(ApiError::unavailable(
            "a test holds this node's Raft messages",
        ));
    }
    // The addressee, as the sender checks below check the other end: a message
    // meant for another node (an address now held by another node of this
    // cluster: a reused port, a node moved or replaced) is refused, never
    // handled as this node's. A genuine member's vote or append there would
    // move this node's term or log for a sender that meant someone else.
    match body.target {
        Some(target) if target != node.config.node_id => return Err(not_addressee(&node, target)),
        Some(_) => {}
        // No addressee: a peer on a release before it. Accepted this release,
        // counted, and warned about at most once per `NO_TARGET_WARN_EVERY`;
        // the release after refuses it (crates/node/AGENTS.md, "Raft addressee").
        None => {
            let seen = crate::metrics::raft_misaddressed(crate::metrics::RaftAddressee::NoTarget);
            if no_target_warning_due() {
                warn!(
                    group = body.group,
                    seen,
                    "accepted a Raft message without an addressee (a peer on an earlier release); the release after this one refuses them"
                );
            }
        }
    }
    #[cfg(feature = "testing")]
    if crate::testing::raft_held(&node.config.public_url, body.group)
        || crate::testing::settling_held(&node, body.group, &body.rpc)
    {
        return Err(ApiError::unavailable(
            "a test holds this group's Raft messages",
        ));
    }
    still_sends(&node, &caller, Some(&body.rpc))?;
    if let calimero_log::RpcRequest::Alive(alive) = &body.rpc {
        // A node's alive notice names no group (calimero_log's `quiet` module): only who
        // sends it is checked, as every Raft message's sender is.
        if alive.from != caller.node || !node.is_peer(caller.node) {
            return Err(ApiError::forbidden(
                "a Raft message names another node than the one that sent it",
            ));
        }
    } else {
        if let Some(answer) = admit_raft(&node, &caller, body.group, &body.rpc)? {
            return Ok(Json(serde_json::to_value(answer).unwrap_or_default()));
        }
    }
    #[cfg(feature = "testing")]
    let lost = body.group == crate::node::SYSTEM_GROUP
        && crate::testing::removal_answer_lost(&node.config.public_url, &body.rpc);
    let r = node.engine.handle_rpc(body.group, body.rpc).await;
    #[cfg(feature = "testing")]
    if lost {
        return Err(ApiError::unavailable("a test lost this answer"));
    }
    Ok(Json(serde_json::to_value(r).unwrap_or_default()))
}

/// A message for another node (`internal_raft`, `internal_raft_batch`).
fn not_addressee(node: &Node, target: calimero_log::NodeId) -> ApiError {
    let _seen = crate::metrics::raft_misaddressed(crate::metrics::RaftAddressee::NotAddressee);
    ApiError::new(
        421,
        "NOT_ADDRESSEE",
        &format!(
            "this Raft message is for node {target}; this is node {}",
            node.config.node_id
        ),
    )
}

/// Refused once the caller has left the system group, but for the lead it hands on
/// ([Removing nodes](https://calimero-network.github.io/core/protocol/replication/#removing-nodes)).
fn still_sends(
    node: &Node,
    caller: &PeerCaller,
    rpc: Option<&calimero_log::RpcRequest>,
) -> Result<(), ApiError> {
    let hands_on = matches!(rpc, Some(calimero_log::RpcRequest::TransferLeader(_)));
    if hands_on || node.is_raft_sender(caller.node) {
        return Ok(());
    }
    Err(refuse_caller(node, caller.node, NOT_A_NODE))
}

/// Whether `caller` may hand this node `rpc` for `group`: the checks every
/// Raft message passes, alone (`internal_raft`) or in a batch
/// (`internal_raft_batch`). `Some` is the whole answer: the group is handed nothing.
fn admit_raft(
    node: &Node,
    caller: &PeerCaller,
    group: u64,
    rpc: &calimero_log::RpcRequest,
) -> Result<Option<calimero_log::RpcResponse>, ApiError> {
    // openraft takes the sender an RPC names on trust, and a follower takes
    // an append from any node with a higher term: the sender must be the
    // caller, and a member of the group.
    if rpc.sender() != Some(caller.node) {
        return Err(ApiError::forbidden(
            "a Raft message names another node than the one that sent it",
        ));
    }
    // A node on its way out of the system group: only as the leader this node follows, which stands
    // for no election and has a snapshot for no one. An append by a lesser vote is told the newer.
    if !node.is_peer(caller.node) {
        let system = group == crate::node::SYSTEM_GROUP;
        let newer = rpc.outdated_append(node.system.metrics().vote);
        if system && newer.is_some() {
            return Ok(newer);
        }
        let leads = node.system.status().leader == Some(caller.node)
            && !matches!(
                rpc,
                calimero_log::RpcRequest::Vote(_) | calimero_log::RpcRequest::Snapshot(_)
            );
        if !(system && leads) {
            return Err(ApiError::forbidden(
                "a node leaving the cluster sends only its log, as the system group's leader",
            ));
        }
    }
    if crate::system::shard::is_tenant_group(group) || crate::system::shard::is_session_group(group)
    {
        // A tenant system group (its id is in the dedicated high range) is
        // placed on the system voters, so its members are the system group's.
        // Admit a fellow system member by that authoritative list — known
        // before the tenant group's own Raft membership has synced, as an app
        // group admits by its `replicas` — with no lock on the app-group path.
        let status = node.system.status();
        let member = status.voters.contains(&caller.node) || status.learners.contains(&caller.node);
        if !member {
            return Err(ApiError::forbidden(
                "the calling node is not a member of that tenant group",
            ));
        }
    } else if group != crate::node::SYSTEM_GROUP {
        // Every heartbeat of every app group comes through here: an index
        // probe and a cached decision, no scan of the apps and no clone.
        let (approved, replica) = node
            .sys_machine(|m| {
                let app = m.app_of_group(group)?;
                Some((
                    m.group_may_hold(group, caller.release.as_deref())?,
                    app.replicas.contains(&caller.node),
                ))
            })
            .or_else(|| {
                let of = (caller.node, caller.release.as_deref());
                node.left_group_admits(group, of, rpc)
            })
            .ok_or_else(|| ApiError::forbidden("no such group"))?;
        if !approved {
            return Err(ApiError::forbidden(NOT_APPROVED));
        }
        let member = replica
            || node
                .group_members(group)
                .is_some_and(|m| m.contains(&caller.node));
        if !member {
            return Err(ApiError::forbidden(
                "the calling node is not a member of that group",
            ));
        }
    }
    // A test holding this node's system replica back while its app groups go on.
    #[cfg(feature = "testing")]
    if group == crate::node::SYSTEM_GROUP && node.system_log_held() {
        return Err(ApiError::unavailable("the system log is held by a test"));
    }
    Ok(None)
}

#[derive(Deserialize)]
struct RaftBatchBody {
    /// The node the sender meant, as in [`RaftBody`]; always named.
    target: calimero_log::NodeId,
    items: Vec<RaftItem>,
}

#[derive(Deserialize)]
struct RaftItem {
    group: u64,
    rpc: calimero_log::RpcRequest,
}

/// Heartbeats of several groups from one peer (`PeerTransport::send_batch`),
/// answered in order. Each item passes the checks a message alone does
/// ([`admit_raft`]) and only a heartbeat (an append with no entries) travels
/// in one; an item that fails is answered with its error, and the others
/// still go to their groups.
async fn internal_raft_batch(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<RaftBatchBody>,
) -> ApiResult {
    #[cfg(feature = "testing")]
    crate::testing::raft_delayed(&node.config.public_url).await;
    let caller = raft_sender(&node, &headers, key).await?;
    #[cfg(feature = "testing")]
    if crate::testing::raft_from_held(&node.config.public_url, caller.node) {
        return Err(ApiError::unavailable(
            "a test holds this node's Raft messages",
        ));
    }
    if body.target != node.config.node_id {
        return Err(not_addressee(&node, body.target));
    }
    still_sends(&node, &caller, None)?;
    if body.items.len() > calimero_log::MAX_HEARTBEATS_PER_BATCH {
        return Err(ApiError::new(
            413,
            "TOO_MANY_HEARTBEATS",
            &format!(
                "{} heartbeats in one batch; at most {}",
                body.items.len(),
                calimero_log::MAX_HEARTBEATS_PER_BATCH
            ),
        ));
    }
    let mut answers: Vec<Option<calimero_log::RpcResponse>> = Vec::new();
    let mut admitted = Vec::new();
    for item in body.items {
        // A heartbeat, or a leader's quiet or wake notice for its group, each judged as a
        // heartbeat of that group is.
        let heartbeat = matches!(
            &item.rpc,
            calimero_log::RpcRequest::Append(r) if r.entries.is_empty()
        ) || matches!(
            &item.rpc,
            calimero_log::RpcRequest::Quiet(_) | calimero_log::RpcRequest::Wake(_)
        );
        #[cfg(feature = "testing")]
        let heartbeat =
            heartbeat && !crate::testing::heartbeats_held(&node.config.public_url, item.group);
        let admission = if heartbeat {
            admit_raft(&node, &caller, item.group, &item.rpc)
        } else {
            Err(ApiError::bad_request(
                "NOT_A_HEARTBEAT",
                "only heartbeats travel in a batch",
            ))
        };
        match admission {
            Err(e) => answers.push(Some(calimero_log::RpcResponse::Error(e.to_string()))),
            Ok(Some(answer)) => answers.push(Some(answer)),
            Ok(None) => {
                answers.push(None);
                admitted.push((item.group, item.rpc));
            }
        }
    }
    let mut handled = node.engine.handle_rpc_batch(admitted).await.into_iter();
    let answers: Vec<_> = answers
        .into_iter()
        .map(|a| {
            a.or_else(|| handled.next())
                .unwrap_or_else(|| calimero_log::RpcResponse::Error("no answer".to_owned()))
        })
        .collect();
    Ok(Json(serde_json::to_value(answers).unwrap_or_default()))
}

/// A system command another node forwarded to this node, the leader of its shard's group. The
/// body answers the command's output, as the node's own propose would; the headers
/// `x-calimero-applied-group` and `x-calimero-applied-index` (`node::APPLIED_GROUP_HEADER`,
/// `node::APPLIED_INDEX_HEADER`) name the group and log index it committed at, so the forwarding
/// node answers its client once its own replica applied it. A forwarding node of an earlier
/// release ignores them
/// (<https://calimero-network.github.io/core/protocol/write-path/#forwarded-system-writes-are-read-where-they-were-asked>).
/// It waits no longer than [`write_within`]. A session's command is `503` while its group is not
/// open here: root's log would refuse it, which the node that asked takes for the log's decision.
async fn internal_system(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(mut cmd): Json<SystemCmd>,
) -> ApiResult<Response> {
    let within = write_within(&headers);
    let deadline = tokio::time::Instant::now() + within;
    // Any node of the cluster may propose; what it proposes is judged where
    // it applies (`system::authorize` and each command's own checks), but for what a node says of
    // its own comparisons (`Node::judge_report`).
    let caller = request_peer(&node, &headers, key).await?;
    node.judge_report(caller.caller.node, &mut cmd)?;
    // The leader checks what another node forwards.
    cmd.check_id_lengths().map_err(crate::node::rejected)?;
    // Route to the command's shard, as the local propose path does, so a
    // tenant-scoped command forwarded here from another node's propose lands on
    // this node's tenant group, not the root group (which would refuse it as the
    // wrong shard)
    // (<https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md>).
    let shard = node.shard_of(&cmd);
    let bytes = crate::system::encode_cmd(&cmd).map_err(|e| ApiError::internal(&e.to_string()))?;
    #[cfg(feature = "testing")]
    if let Some(refused) = crate::testing::write_refused(&node.config.public_url, &cmd, within) {
        return Err(refused);
    }
    // Only the leader answers; a follower refuses rather than forwarding again.
    let Some(group) = node.writes_to(&shard) else {
        return Err(ApiError::unavailable(
            "this node has not opened the session's group yet; try again",
        ));
    };
    let written = node.write_shard(&group, &cmd, bytes, deadline).await;
    #[cfg(feature = "testing")]
    if written.is_ok()
        && matches!(cmd, SystemCmd::UseRefresh { .. })
        && crate::testing::exchange_answer_lost(&node.config.public_url)
    {
        return Err(ApiError::unavailable("a test lost this answer"));
    }
    match written {
        Ok((index, out)) => {
            // This node leads the tenant group: mirror what the command changed
            // to root before answering, as the local propose path does.
            if let crate::system::shard::ShardId::Tenant(org) = &shard {
                if !crate::node::keeps_shards_in_step(&cmd) {
                    node.mirror_tenant(org, index).await;
                }
            }
            let out = crate::system::output(&out).map_err(|e| crate::node::rejected(&e))?;
            Ok((
                [
                    (crate::node::APPLIED_GROUP_HEADER, group.id().to_string()),
                    (crate::node::APPLIED_INDEX_HEADER, index.to_string()),
                ],
                Json(out),
            )
                .into_response())
        }
        Err(e) => Err(ApiError::unavailable(&e.to_string())),
    }
}

/// How long the node that forwarded a system command waits for it (`node::WRITE_WITHIN_HEADER`):
/// at most this node's own time, which also holds where the header is missing or unreadable.
fn write_within(headers: &HeaderMap) -> std::time::Duration {
    headers
        .get(crate::node::WRITE_WITHIN_HEADER)
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .map_or(crate::node::SYSTEM_WRITE_TIMEOUT, |ms| {
            crate::node::SYSTEM_WRITE_TIMEOUT.min(std::time::Duration::from_millis(ms))
        })
}

/// A system command another node passed on because it holds no copy of the organization the
/// command is about (`Node::sys_write`): judged and written here as this node's own write,
/// never passed on again.
async fn internal_system_write(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(mut cmd): Json<SystemCmd>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    node.judge_report(caller.caller.node, &mut cmd)?;
    let written = node.sys_write_here(&cmd).await;
    #[cfg(feature = "testing")]
    if let Some(lost) = crate::testing::written_answer_lost(&node.config.public_url) {
        return Err(lost);
    }
    written.map(Json)
}

#[derive(Deserialize)]
struct BlobBody {
    hash: String,
    #[serde(default)]
    wasm: Option<calimero_log::Bytes>,
}

async fn internal_blob_put(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<BlobBody>,
) -> ApiResult {
    // Content-addressed: a node can store nothing but the bytes of the hash.
    let _caller = request_peer(&node, &headers, key).await?;
    let wasm = body
        .wasm
        .ok_or_else(|| ApiError::bad_request("BAD_REQUEST", "wasm missing"))?;
    if hex::encode(sha256(&wasm.0)) != body.hash {
        return Err(ApiError::bad_request("BAD_REQUEST", "hash does not match"));
    }
    #[cfg(feature = "testing")]
    node.note_blob_put();
    #[cfg(feature = "testing")]
    let mode = node.peer_blobs_mode();
    #[cfg(feature = "testing")]
    if mode == crate::node::PeerBlobs::Refuse {
        return Err(ApiError::unavailable("blob puts are refused"));
    }
    node.disk()
        .put_guarded_blob(&node.blob_guards, &body.hash, &wasm.0)
        .map_err(|e| ApiError::internal(&e.to_string()))?;
    #[cfg(feature = "testing")]
    if mode == crate::node::PeerBlobs::StoreThenFail {
        return Err(ApiError::unavailable("blob put answered late"));
    }
    Ok(Json(json!({})))
}

async fn internal_blob_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<BlobBody>,
) -> ApiResult {
    let peer = request_peer(&node, &headers, key).await?;
    if !crate::job_wire::is_hash(&body.hash) {
        return Err(ApiError::bad_request("BAD_REQUEST", "not a blob hash"));
    }
    // Code goes to any node of the cluster; an app's blob only to a node
    // approved for an app hosted here that marks it.
    if !node.is_code_blob(&body.hash) {
        let raw: Option<[u8; 32]> = (hex::decode(&body.hash).ok()).and_then(|v| v.try_into().ok());
        let holds = |m: &crate::app::AppMachine| raw.is_some_and(|raw| m.holds_blob(&raw));
        if may_have(&node, &peer.caller, holds).await? != Some(true) {
            return Err(ApiError::forbidden(
                "the calling node's release is not approved for an app that holds this blob here",
            ));
        }
    }
    let wasm = node
        .engine
        .get_blob(&body.hash)
        .map_err(|e| ApiError::internal(&e.to_string()))?
        .ok_or_else(|| ApiError::not_found("no such blob here"))?;
    Ok(Json(json!({ "wasm": calimero_log::Bytes(wasm) })))
}

/// `PUT /internal/segment/{hash}`: a file segment, raw, stored with its index row. Content-addressed
/// like a blob: a node can store nothing but the bytes of the hash.
async fn internal_segment_put(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Path(hash): Path<String>,
    body: Body,
) -> ApiResult {
    let _caller = request_peer(&node, &headers, key).await?;
    if body.len() > crate::files::SEGMENT_BYTES
        || crate::node::off_workers(|| hex::encode(sha256(&body))) != hash
    {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "not the segment of that hash",
        ));
    }
    #[cfg(feature = "testing")]
    node.note_blob_put();
    #[cfg(feature = "testing")]
    let mode = node.peer_blobs_mode();
    #[cfg(feature = "testing")]
    if matches!(
        mode,
        crate::node::PeerBlobs::Refuse | crate::node::PeerBlobs::RefuseSegments
    ) {
        return Err(ApiError::unavailable("blob puts are refused"));
    }
    #[cfg(feature = "testing")]
    if let crate::node::PeerBlobs::Delay(ms) = mode {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    let _kept = node.keep_segment(&hash, body).await?;
    #[cfg(feature = "testing")]
    if mode == crate::node::PeerBlobs::StoreThenFail {
        return Err(ApiError::unavailable("blob put answered late"));
    }
    Ok(Json(json!({})))
}

/// `GET /internal/segment/{hash}`: a segment, raw, only to a node approved for an app hosted here
/// whose files list it.
async fn internal_segment_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Path(hash): Path<String>,
) -> Result<Response, ApiError> {
    let peer = request_peer(&node, &headers, key).await?;
    if !crate::job_wire::is_hash(&hash) {
        return Err(ApiError::bad_request("BAD_REQUEST", "not a segment hash"));
    }
    #[cfg(feature = "testing")]
    if let Some(delay) = crate::testing::segment_read_delay(&node.config.public_url) {
        tokio::time::sleep(delay).await;
    }
    let allowed = may_have(&node, &peer.caller, |m| m.holds_segment(&hash))
        .await?
        .ok_or_else(|| ApiError::not_found("no such segment here"))?;
    if !allowed {
        return Err(ApiError::forbidden(
            "the calling node's release is not approved for an app that holds this segment here",
        ));
    }
    #[cfg(feature = "testing")]
    if let crate::node::PeerBlobs::DelayServe(ms) = node.peer_blobs_mode() {
        tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
    }
    let bytes = node
        .local_segment(&hash)
        .ok_or_else(|| ApiError::not_found("no such segment here"))?;
    #[cfg(feature = "testing")]
    let bytes = if node.peer_blobs_mode() == crate::node::PeerBlobs::ServeWrong {
        vec![0; bytes.len()]
    } else {
        bytes
    };
    Ok((
        [(axum::http::header::CONTENT_TYPE, "application/octet-stream")],
        bytes,
    )
        .into_response())
}

/// An upload request another node received, for the app's leader.
async fn internal_upload(
    node: &Node,
    headers: &HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    (app_id, account): (String, String),
    op: crate::node::UploadOp,
) -> ApiResult {
    let caller = request_peer(node, headers, key).await?;
    caller_may_hold_app(node, &caller, &app_id).await?;
    if !crate::node::valid_uploader(&account) {
        return Err(ApiError::bad_request("BAD_REQUEST", "unusable uploader"));
    }
    Ok(Json(node.upload_op_here(&app_id, &account, op).await?))
}

async fn internal_upload_part(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Path((app_id, account, upload, k)): Path<(String, String, String, usize)>,
    bytes: Body,
) -> ApiResult {
    let op = crate::node::UploadOp::Part { upload, k, bytes };
    internal_upload(&node, &headers, key, (app_id, account), op).await
}

async fn internal_upload_complete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Path((app_id, account, upload)): Path<(String, String, String)>,
) -> ApiResult {
    let op = crate::node::UploadOp::Complete { upload };
    internal_upload(&node, &headers, key, (app_id, account), op).await
}

/// The content type a forwarded body began with.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BeginQuery {
    #[serde(default)]
    content_type: Option<String>,
}

async fn internal_upload_begin_body(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Path((app_id, account, size)): Path<(String, String, u64)>,
    Query(q): Query<BeginQuery>,
) -> ApiResult {
    let content_type = q
        .content_type
        .filter(|c| calimero_app_host::is_content_type(c));
    let op = crate::node::UploadOp::BeginBody { size, content_type };
    internal_upload(&node, &headers, key, (app_id, account), op).await
}

async fn internal_upload_abort(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Path((app_id, account, upload)): Path<(String, String, String)>,
) -> ApiResult {
    let op = crate::node::UploadOp::Abort { upload };
    internal_upload(&node, &headers, key, (app_id, account), op).await
}

/// An app's usage book on this replica, for a peer ([`Node::app_usage`]): only
/// from a node that is one of the app's replicas, never from a group it still has
/// after the app moved away. Read at the app group's read index
/// ([`Node::usage_fresh_here`]), `fresh: true`; a replica that cannot catch up
/// answers its applied state, `fresh: false`, for the peer to use only when no
/// replica answers fresh.
async fn internal_usage(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let _caller = request_peer(&node, &headers, key).await?;
    let app_id = body["app"].as_str().unwrap_or_default();
    let (app, g) = node
        .sys(|s| s.apps.records.get(app_id).cloned())
        .and_then(|app| node.replica_group(&app).map(|g| (app, g)))
        .ok_or_else(|| ApiError::unavailable("not a replica of the app"))?;
    let (book, fresh) = match node.usage_fresh_here(&app, &g).await {
        Ok(book) => (book, true),
        Err(_) => (
            g.read_local(|m, _| m.state.component.head.usage.clone()),
            false,
        ),
    };
    Ok(Json(json!({ "usage": book, "fresh": fresh })))
}

/// What every component app this node replicates used on `{ day }`, by app id, for
/// a peer's fuel-cap refresh ([`Node::refresh_usage`]).
async fn internal_usage_today(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let _caller = request_peer(&node, &headers, key).await?;
    let day = body["day"]
        .as_u64()
        .ok_or_else(|| ApiError::bad_request("BAD_REQUEST", "day is a number"))?;
    Ok(Json(json!(node.replicas_usage_on(day))))
}

async fn internal_storage(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    let app = body["app"].as_str().unwrap_or_default();
    caller_may_hold_app(&node, &caller, app).await?;
    let g = node
        .hosted(app)
        .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
    // `egress`: the app's bytes egress switch and, with `log`, its egress log instead.
    if body["egress"].as_bool().unwrap_or(false) {
        let log = body["log"].as_bool().unwrap_or(false);
        let mut state = g
            .read_strong(|m, _| m.bytes_egress(log))
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))?;
        if !log {
            node.judge_switch(app, &mut state).await?;
        }
        return Ok(Json(json!(state)));
    }
    // `strong`: answered only by the app's leader, after it confirmed it leads.
    let stats = if body["strong"].as_bool().unwrap_or(false) {
        g.read_strong(|m, _| m.storage_stats())
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))?
    } else {
        g.read_local(|m, _| m.storage_stats())
    };
    Ok(Json(json!({
        "keys": stats.keys,
        "bytes": stats.bytes,
        "blobBytes": stats.blob_bytes,
        "hiddenFiles": stats.hidden_files,
        "files": stats.files.iter().map(|(id, s, h)| (hex::encode(id), *s, hex::encode(h))).collect::<Vec<_>>(),
        "contentTypes": stats.content_types,
    })))
}

/// When a hosted app last committed a write, and the index of the app's last entry it
/// applied (`appliedIndex`), for a peer's report or undo ([`Node::replica_progress`]).
/// App data, so only for a release approved to hold the app, as `internal/storage`.
async fn internal_last_write(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<LastWriteBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &body.app).await?;
    let g = node
        .hosted(&body.app)
        .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
    Ok(Json(g.read_local(
        |m, _| json!({ "lastWriteMs": m.last_write_ms(), "appliedIndex": m.state.last_index }),
    )))
}

/// A hosted app's xcalls, for a peer's `GET /apps/{app}/xcalls`
/// ([`Node::app_xcalls`]), which judged the caller. App data, so only for a
/// release approved to hold the app, as `internal/storage`.
async fn internal_xcalls(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<LastWriteBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &body.app).await?;
    let g = node
        .hosted(&body.app)
        .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
    Ok(Json(g.read_local(|m, _| m.xcalls_report())))
}

/// `internal/outbound-log`: the outbound requests this node's runs of `app` made
/// ([`Node::outbound_log`]), for a peer whose caller may read them. Only to a
/// node approved to hold the app, as its xcalls are.
async fn internal_outbound_log(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<LastWriteBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &body.app).await?;
    Ok(Json(
        json!({ "entries": node.outbound_audit.entries(&body.app) }),
    ))
}

/// `internal/restore-point`: a peer asks this replica of `app` to take a restore point
/// before an upgrade (`take`), to keep its newest state before an undo (`keep`), whether it holds one and what the app wrote since
/// (`check` reads its files first, `look` says how far that is), or to seed the app's undo into `group` from it (`seed`;
/// `crate::node::restore_points`). App data, so only for a release approved to hold the
/// app.
async fn internal_restore_point(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<RestorePointBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &body.app).await?;
    #[cfg(feature = "testing")]
    if body.op == "take" && crate::testing::starting_restore_point(&node.config.data_dir) {
        let source = json!({ "name": "0", "sha256": "", "index": 0 });
        let group = node.hosted(&body.app).map(|g| g.id());
        return Ok(Json(
            json!({ "node": node.config.node_id, "group": group, "source": source }),
        ));
    }
    #[cfg(feature = "testing")]
    if body.op == "take" && crate::testing::other_groups_restore_point(&node.config.data_dir) {
        let source = json!({ "name": "0", "sha256": "", "index": u64::MAX });
        return Ok(Json(
            json!({ "node": node.config.node_id, "group": 0, "source": source }),
        ));
    }
    if let Some(request) = &body.request {
        let left = match (body.op.as_str(), &body.source) {
            ("holdSecrets", Some(source)) => {
                let of = (source.as_str(), request.as_str());
                let held = node.hold_secrets(&body.app, of, body.use_backup_secrets);
                Some(held.await?)
            }
            ("forgetSecrets", None) => {
                node.forget_secrets_of(&body.app, request).await;
                None
            }
            _ => return Err(ApiError::bad_request("BAD_REQUEST", "no such op")),
        };
        return Ok(Json(json!(left)));
    }
    match (body.op.as_str(), body.file, body.group) {
        ("secrets", None, Some(group)) => {
            let here = node.secrets_here(&body.app, group, body.left).await;
            let here = here.ok_or_else(|| ApiError::unavailable("this replica cannot say"))?;
            Ok(Json(json!(here)))
        }
        ("take", None, None) => {
            let wait = crate::node::RESTORE_POINT_WAIT;
            let dir = node.restore_points_dir();
            let taken = node.copy_state_here(&body.app, wait, body.at_least, dir);
            let file = taken.await?;
            let mut answer = json!(file);
            if file.source.index == 0 {
                answer[crate::node::NEVER_STARTED] = json!(true);
            }
            Ok(Json(answer))
        }
        ("keep", None, None) => {
            let (wait, dir) = (crate::node::RESTORE_POINT_WAIT, node.kept_states_dir());
            Ok(Json(json!(
                node.copy_state_here(&body.app, wait, None, dir).await?
            )))
        }
        (op @ ("check" | "look"), Some(file), None) => Ok(Json(
            node.restore_point_here(&body.app, &file, op == "check")
                .await?,
        )),
        ("seed", None, Some(group)) => {
            // The asking node saw the undo committed; this one may not have applied it yet.
            let _caught_up = node.sys_fresh().await;
            node.seed_undo_here(&body.app, group)?;
            Ok(Json(json!({ "seeding": true })))
        }
        _ => Err(ApiError::bad_request(
            "BAD_REQUEST",
            "op is take, keep, check or look with file, secrets or seed with group, or holdSecrets or \
             forgetSecrets with request",
        )),
    }
}

/// `internal/restore-point`'s body.
#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RestorePointBody {
    app: String,
    op: String,
    /// The index a `take` must reach, once the asking node knows it from an earlier try.
    #[serde(default)]
    at_least: Option<u64>,
    #[serde(default)]
    file: Option<crate::types::RestorePointFile>,
    #[serde(default)]
    group: Option<u64>,
    /// The undo's request, for `holdSecrets` and `forgetSecrets`.
    #[serde(default)]
    request: Option<String>,
    /// The restore point's SHA-256, for `holdSecrets`.
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    use_backup_secrets: bool,
    /// With `secrets`: a restore gave the app another group than `group`.
    #[serde(default)]
    left: bool,
}

/// `internal/last-write`'s and `internal/xcalls`' body: the app.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct LastWriteBody {
    app: String,
}

/// Delete a blob's bytes here, at the request of the node that collected it.
/// Code (a bundle, a package release) is never deleted this way.
async fn internal_blob_delete(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    let hash = body["hash"].as_str().unwrap_or_default().to_owned();
    if !crate::job_wire::is_hash(&hash) {
        return Err(ApiError::bad_request("BAD_REQUEST", "not a blob hash"));
    }
    let deletion = node.blob_guards.begin_deletion(&hash);
    // The collecting node checked that no app holds it; this node asks the leaders again.
    let raw = crate::job_wire::hash_bytes(&hash).map_err(|e| ApiError::internal(&e.to_string()))?;
    if node.blob_in_use(&raw).await {
        return Err(ApiError::forbidden("an app still holds that blob"));
    }
    #[cfg(feature = "testing")]
    node.deletion_checkpoint().await;
    if !node.is_code_blob(&hash) {
        let deleted = node.disk().delete_blob(&deletion, &hash);
        deleted
            .ok_or_else(|| ApiError::conflict("the blob was stored again"))?
            .map_err(|e| ApiError::internal(&e.to_string()))?;
    }
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
struct HeldBody {
    app: String,
    id: String,
    #[serde(default)]
    strong: bool,
    /// Ask whether it is held as a sealed file, not whether it is held at all.
    #[serde(default)]
    file: bool,
    /// Answer a sealed file's size and seal too (`record`).
    #[serde(default)]
    record: bool,
}

async fn internal_blob_held(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<HeldBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &body.app).await?;
    let raw = parse_blob_id(&body.id)?;
    let g = node
        .hosted(&body.app)
        .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
    // `strong`: answered only by the app's leader, after it confirmed it leads.
    let asks = |m: &AppMachine| {
        if body.file {
            m.is_sealed_file(&raw)
        } else {
            m.holds_blob(&raw)
        }
    };
    let read = |m: &AppMachine| {
        let record = if body.record {
            m.file_record(&raw)
        } else {
            None
        };
        (asks(m), record)
    };
    let (held, record) = if body.strong {
        g.read_strong(|m, _| read(m))
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))?
    } else {
        g.read_local(|m, _| read(m))
    };
    let mut answer = json!({ "held": held });
    if let Some((size, seal)) = record {
        answer["record"] = json!({ "size": size, "seal": seal });
    }
    Ok(Json(answer))
}

/// The system leader's applied index, once it confirmed it leads (`Node::system_read_index`:
/// peers asking at the same moment share one confirmation).
async fn internal_system_index(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    let index = node
        .system_read_index()
        .await
        .map_err(|e| ApiError::unavailable(&e.to_string()))?;
    Ok(Json(json!({ "index": index })))
}

#[derive(Deserialize)]
struct SessionIndexBody {
    shard: u32,
}

/// A session group's leader's applied index, once it confirmed it leads
/// (`Node::session_group_fresh`), as `internal/system/index` answers root's.
async fn internal_session_index(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<SessionIndexBody>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    if node.hosted_session(body.shard).is_none() {
        return Err(ApiError::not_found("no such session group here"));
    }
    let index = node
        .session_read_index(body.shard)
        .await
        .map_err(|e| ApiError::unavailable(&e.to_string()))?;
    Ok(Json(json!({ "index": index })))
}

#[derive(Deserialize)]
struct TenantIndexBody {
    org: String,
}

/// An organization's tenant group leader's applied index, once it confirmed it leads
/// (`Node::tenant_group_fresh`), as `internal/session/index` answers a session group's.
async fn internal_tenant_index(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<TenantIndexBody>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    let index = node
        .tenant_read_index(&body.org)
        .await
        .map_err(|e| ApiError::unavailable(&e.to_string()))?;
    Ok(Json(json!({ "index": index })))
}

/// Organization `org` as some accounts see it (`types::Org::as_seen_by`), from this node as
/// its tenant group's leader, at a read index begun after the request arrived
/// (`Node::org_read_here`), for a node that holds no copy of it (`node/org_read.rs`). At most
/// `org_read::MAX_ORG_READ_ACCOUNTS` accounts; `421 NOT_LEADER` naming the leader this node
/// knows when it does not lead the group.
async fn internal_org_read(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<crate::node::org_read::OrgReadRequest>,
) -> ApiResult {
    let _caller = request_peer(&node, &headers, key).await?;
    if body.accounts.len() > crate::node::org_read::MAX_ORG_READ_ACCOUNTS {
        return Err(ApiError::new(
            413,
            "TOO_MANY_ACCOUNTS",
            &format!(
                "{} accounts in one organization read; at most {}",
                body.accounts.len(),
                crate::node::org_read::MAX_ORG_READ_ACCOUNTS
            ),
        ));
    }
    Ok(Json(json!(node.org_read_here(&body).await?)))
}

/// Several system-family groups' read indexes in one request, from a follower that asks this
/// node about all of them at once (`Node::leader_index`): each from a round begun after the
/// request arrived, `null` for a group this node does not lead. At most
/// `read_index::MAX_READ_INDEXES` groups.
async fn internal_read_index(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<crate::node::read_index::ReadIndexRequest>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    if node.read_index_route_gone() {
        return Err(ApiError::new(404, "NOT_FOUND", "no such route"));
    }
    if body.groups.len() > crate::node::read_index::MAX_READ_INDEXES {
        return Err(ApiError::new(
            413,
            "TOO_MANY_GROUPS",
            &format!(
                "{} groups in one request; at most {}",
                body.groups.len(),
                crate::node::read_index::MAX_READ_INDEXES
            ),
        ));
    }
    let indexes = node.read_indexes_here(&body.groups).await;
    Ok(Json(json!(crate::node::read_index::ReadIndexAnswer {
        indexes
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AppIndexBody {
    app_id: String,
}

/// An app's leader's applied index, once it confirmed it leads: a replica
/// that applies up to it answers a strong view itself (`Node::view_once`).
/// Only for a node that may hold the app; `421 NOT_LEADER` here when this
/// node does not lead the app's group.
async fn internal_app_index(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(b): Json<AppIndexBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &b.app_id).await?;
    let (group, index) = node.app_read_index_here(&b.app_id).await?;
    Ok(Json(json!({ "group": group, "index": index })))
}

/// Which node this is and whether its clock source is `tsc`, whose rate its host cannot change: a
/// peer's `auto` read lease needs it of every voter (`Node::clocks_trusted`).
async fn internal_clock(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> ApiResult {
    let caller = peer(&node, &headers, key).await?;
    let id = node.config.node_id;
    #[cfg(feature = "testing")]
    let id = crate::testing::clock_answered_as(&node.config.public_url).unwrap_or(id);
    let tsc = crate::node::trusted_clock(&node.config.public_url);
    #[cfg(feature = "testing")]
    crate::testing::clock_answer_goes(&node.config.public_url, caller.node).await;
    #[cfg(not(feature = "testing"))]
    let _ = caller;
    Ok(Json(json!({ "node": id, "tsc": tsc })))
}

/// The cluster's replica nodes, for a new node whose `--peers` are out of date
/// (`Node::learn_members`).
async fn internal_members(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    let applied = node.system.applied();
    let members = node.sys(|s| {
        let nodes = s.replica_nodes().map(|n| (n.id, n.addr.clone()));
        nodes.collect()
    });
    let said = crate::node::ToldMembers { applied, members };
    Ok(Json(serde_json::to_value(said).unwrap_or_default()))
}

/// The voters and learners of each app group asked about that this node leads, for a peer that
/// may drop its copy (`Node::out_of`): node ids only, so any node of the cluster may ask.
async fn internal_app_members(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(ask): Json<AppMembersBody>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    if ask.groups.len() > crate::node::MEMBERS_PER_ASK {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "too many groups in one ask",
        ));
    }
    #[cfg(feature = "testing")]
    if crate::testing::member_ask_refused(&node.config.data_dir) {
        return Err(ApiError::unavailable("the answer is refused by a test"));
    }
    Ok(Json(json!(node.members_led_here(&ask.groups).await)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AppMembersBody {
    groups: std::collections::BTreeSet<u64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AwaitLeaderBody {
    app: String,
    group: u64,
}

/// The leader of an app's group is about to add this node, which a move under way names
/// (`Node::await_app_leader`). `waits` is `false` where this node's own copy may be the only one.
async fn internal_await_leader(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(b): Json<AwaitLeaderBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &b.app).await?;
    let waits = node
        .await_app_leader(&b.app, b.group, caller.caller.node)
        .await?;
    Ok(Json(json!({ "waits": waits })))
}

/// This node's state digests of groups the caller is a member of, at most
/// [`crate::node::digests::DIGEST_GROUPS_PER_ASK`] an ask.
async fn internal_digests(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(ask): Json<crate::node::digests::DigestsAsk>,
) -> ApiResult {
    let caller = peer(&node, &headers, key).await?;
    #[cfg(feature = "testing")]
    if crate::testing::digests_refused(&node.config.data_dir) {
        return Err(ApiError::unavailable("the test refuses it"));
    }
    let most = crate::node::digests::DIGEST_GROUPS_PER_ASK;
    if ask.groups.len().max(ask.after.len()).max(ask.packed.len()) > most {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "too many groups in one ask",
        ));
    }
    Ok(Json(json!(node.digests_for(caller.node, &ask).await)))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BackupBaseBody {
    apps: Vec<String>,
    disk_is_short: bool,
}

/// The full copies this node has of those of the apps it leads, which let another node delete its
/// older uploaded backups of them ([`Node::told_bases`]).
async fn internal_backup_base(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(ask): Json<BackupBaseBody>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    if ask.apps.len() > crate::node::clean_up::BASES_PER_ASK {
        return Err(ApiError::bad_request(
            "BAD_REQUEST",
            "too many apps in one ask",
        ));
    }
    let bases = node.told_bases(&ask.apps, ask.disk_is_short).await;
    Ok(Json(json!({ "bases": bases })))
}

/// This node's runtime (`Config::release`), for a peer judging whether this
/// node may run a release (`Node::runtime_of_node`).
async fn internal_runtime(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
) -> ApiResult {
    let _caller = peer(&node, &headers, key).await?;
    Ok(Json(json!({ "runtime": node.config.release })))
}

async fn internal_call(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(req): Json<CallRequest>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &req.app_id).await?;
    Ok(Json(node.call_here_any(&req).await?))
}

async fn internal_view(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(body): Json<Value>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    let req: ViewRequest = serde_json::from_value(body)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &format!("malformed view: {e}")))?;
    caller_may_hold_app(&node, &caller, &req.app_id).await?;
    // Without a copy to catch up, the asking node tries the next replica.
    node.refuse_without_copy(&node.app(&req.app_id).await?)?;
    // The view runs on this replica's copies, not on those of the node that admitted its caller.
    if !node
        .caught_up_for(&req.app_id, req.sys_index, req.org_index)
        .await
    {
        return Err(crate::node::not_caught_up());
    }
    let a = node.view_answering(&req, true).await?;
    Ok(Json(serde_json::to_value(a).unwrap_or_default()))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReadyBody {
    app_id: String,
}

async fn internal_app_ready(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Json(b): Json<ReadyBody>,
) -> ApiResult {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &b.app_id).await?;
    let state = node
        .hosted(&b.app_id)
        .and_then(|g| g.read_local(|m, _| init_state(&m.state)));
    Ok(Json(match state {
        Some(Ok(())) => json!({ "ready": true }),
        Some(Err(e)) => json!({ "ready": true, "initError": e }),
        None => json!({ "ready": false }),
    }))
}

#[derive(Deserialize)]
struct InternalEvents {
    app: String,
    #[serde(default)]
    from: u64,
    /// The account a component's events are filtered for; empty: anonymous.
    #[serde(default)]
    subscriber: String,
    /// The asking node judges the subscriber's reach on all it passes on
    /// (`still_admitted`), as for a site's session: only the audience is judged here.
    #[serde(default)]
    reached: bool,
    /// The public link visitor (its key) a component's events are filtered for, in place of
    /// `subscriber`; empty: none. Sent only once the cluster version brings `visitorEvents`.
    #[serde(default)]
    visitor: String,
    /// A watch stream for `holder` (base64url JSON of `watch::Holder`), resuming `stream`
    /// after the entry `last` (`api::watches`).
    #[serde(default)]
    watch: bool,
    #[serde(default)]
    holder: String,
    #[serde(default)]
    stream: Option<String>,
    #[serde(default)]
    last: Option<u64>,
}

async fn internal_events(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Query(q): Query<InternalEvents>,
) -> Result<Response, ApiError> {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &q.app).await?;
    if q.watch {
        let holder = super::watches::holder_from_param(&q.holder)?;
        let stream =
            super::watches::local_stream(&node, &q.app, holder, q.stream.as_deref(), q.last)?
                .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
        return Ok(Sse::new(stream)
            .keep_alive(KeepAlive::default())
            .into_response());
    }
    let subscriber = Some(q.subscriber).filter(|s| !s.is_empty());
    let visitor = Some(q.visitor).filter(|v| !v.is_empty());
    let stream = local_events(&node, &q.app, q.from, subscriber, visitor, None, q.reached)
        .await?
        .ok_or_else(|| ApiError::unavailable("app not hosted here"))?;
    Ok(Sse::new(stream)
        .keep_alive(KeepAlive::default())
        .into_response())
}

async fn internal_action_stream(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    key: Option<Extension<calimero_sealed::PeerKey>>,
    Query(q): Query<super::actions::InternalStream>,
) -> Result<Response, ApiError> {
    let caller = request_peer(&node, &headers, key).await?;
    caller_may_hold_app(&node, &caller, &q.app).await?;
    super::actions::internal(&node, q).await
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/internal/cluster-key", post(internal_cluster_key))
        .route("/internal/raft", post(internal_raft))
        .route("/internal/raft-batch", post(internal_raft_batch))
        .route("/internal/system", post(internal_system))
        .route("/internal/system/write", post(internal_system_write))
        .route("/internal/system/index", post(internal_system_index))
        .route("/internal/session/index", post(internal_session_index))
        .route("/internal/tenant/index", post(internal_tenant_index))
        .route("/internal/read-index", post(internal_read_index))
        .route("/internal/org-read", post(internal_org_read))
        .route("/internal/app/index", post(internal_app_index))
        .route("/internal/clock", post(internal_clock))
        .route("/internal/members", post(internal_members))
        .route("/internal/app-members", post(internal_app_members))
        .route("/internal/await-leader", post(internal_await_leader))
        .route("/internal/runtime", post(internal_runtime))
        .route("/internal/digests", post(internal_digests))
        .route("/internal/backup-base", post(internal_backup_base))
        .route("/internal/call", post(internal_call))
        .route(
            "/internal/upload/{app}/{account}/{upload}",
            delete(internal_upload_abort),
        )
        .route(
            "/internal/upload/{app}/{account}/{upload}/{k}",
            put(internal_upload_part),
        )
        .route(
            "/internal/upload/{app}/{account}/{upload}/complete",
            post(internal_upload_complete),
        )
        .route(
            "/internal/upload-begin-body/{app}/{account}/{size}",
            post(internal_upload_begin_body),
        )
        .route("/internal/blob", post(internal_blob_put))
        .route("/internal/challenge/take", post(internal_challenge_take))
        .route("/internal/account/take", post(internal_account_take))
        .route(
            "/internal/segment/{hash}",
            put(internal_segment_put).get(internal_segment_get),
        )
        .route("/internal/blob/get", post(internal_blob_get))
        .route("/internal/blob/held", post(internal_blob_held))
        .route("/internal/blob/delete", post(internal_blob_delete))
        .route("/internal/storage", post(internal_storage))
        .route("/internal/usage", post(internal_usage))
        .route("/internal/usage/today", post(internal_usage_today))
        .route("/internal/last-write", post(internal_last_write))
        .route("/internal/restore-point", post(internal_restore_point))
        .route("/internal/xcalls", post(internal_xcalls))
        .route("/internal/outbound-log", post(internal_outbound_log))
        .route("/internal/presence", post(internal_presence))
        .route("/internal/view", post(internal_view))
        .route("/internal/app-ready", post(internal_app_ready))
        .route("/internal/events", get(internal_events))
        .route("/internal/action-stream", get(internal_action_stream))
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn a_write_waits_as_long_as_it_was_given_and_never_past_this_nodes_own_time() {
        let own = crate::node::SYSTEM_WRITE_TIMEOUT;
        assert_eq!(write_within(&HeaderMap::new()), own, "missing");
        for (given, within) in [
            ("0", Duration::ZERO),
            ("1500", Duration::from_millis(1500)),
            ("18446744073709551615", own),
            ("99999999999999999999999", own),
            ("-1", own),
            ("1.5", own),
            ("soon", own),
            ("", own),
        ] {
            let mut headers = HeaderMap::new();
            let _none = headers.insert(crate::node::WRITE_WITHIN_HEADER, given.parse().unwrap());
            assert_eq!(write_within(&headers), within, "{given:?}");
        }
    }
}
