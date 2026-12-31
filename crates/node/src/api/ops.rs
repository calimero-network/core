//! The API's routes for the operator's routes (`/ops/*`): status, fleet, placement, backups, quotas.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;
use crate::node::HAND_OVER_AGAIN_WITHIN;
use crate::system::AppNames;

/// How long a replica move retries its last hand-over of files or its last read of the record, and how long it pauses.
const LAST_HAND_OVER_WITHIN: Duration = Duration::from_secs(5);

const LAST_HAND_OVER_PAUSE: Duration = Duration::from_millis(500);

/// The longest a replica move holds the app's writes at a time: about three times the longest
/// measured, and half of what a call waits for its own write.
pub(crate) const HOLD_WRITES_WITHIN: Duration = Duration::from_secs(10);
/// How long a replica move waits for a leader it removes to hand leadership on: three times what
/// Raft takes for it.
pub(crate) const LEAD_ON_WITHIN: Duration = Duration::from_secs(1);

/// Prometheus metrics, behind the operator token: counts,
/// this node's groups and its streams. Never names, state or credentials.
async fn ops_metrics(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    operator(&node, &headers)?;
    let disk = crate::metrics::disk_sample(&node.config.data_dir).await;
    node.note_system_state_sizes().await;
    Ok(metrics_response(&node, disk))
}

/// `GET /ops/cluster`: the cluster's name and identity key, which a job node is started with.
async fn ops_cluster(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<ClusterIdentity>> {
    operator(&node, &headers)?;
    Ok(Json(ClusterIdentity {
        cluster: node.config.cluster.clone(),
        identity: hex::encode(node.cluster_identity()),
    }))
}

/// `GET /ops/job-nodes/{id}/attestation`: the leader's check of job node `id` before it sends
/// work, as `admitted`, `refused` (final: 400, 404 or an unreadable 2xx from the node, a failed
/// verification, or a 400 or 404 on the collateral PCK certificate or TCB info request) or
/// `unreachable` (anything else); `503` when the directory is stale. The per-app approval is left out.
async fn ops_job_node_attestation(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<u64>,
) -> ApiResult<Json<JobNodeVerdict>> {
    operator(&node, &headers)?;
    let verdict = match node.job_attestation(id).await {
        Ok(peer) => node.check_not_retired(&peer).map(|()| peer.release),
        Err(e) => Err(e
            .downcast::<JobAttestError>()
            .map_err(|e| ApiError::internal(&format!("{e:#}")))?),
    };
    match verdict {
        Ok(release) => Ok(Json(JobNodeVerdict::Admitted {
            state: "admitted".to_owned(),
            node: id,
            release,
        })),
        Err(JobAttestError::NotRegistered(_)) => Err(ApiError::not_found(&format!(
            "node {id} is not a registered job node"
        ))),
        Err(JobAttestError::Stale) => Err(ApiError::unavailable(
            "this node's directory could not be brought up to date",
        )),
        Err(JobAttestError::Unreachable(reason)) => Ok(Json(JobNodeVerdict::NotAdmitted {
            state: "unreachable".to_owned(),
            node: id,
            reason,
        })),
        Err(JobAttestError::Refused(reason)) => Ok(Json(JobNodeVerdict::NotAdmitted {
            state: "refused".to_owned(),
            node: id,
            reason,
        })),
    }
}

async fn ops_status(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<OpsStatus>> {
    let (limit, after) = (q.limit()?, q.after()?);
    operator(&node, &headers)?;
    let checked = node.backups_checked();
    let groups: Vec<HostedGroup> = node
        .sys(|s| {
            s.apps
                .records
                .values()
                .map(|a| (a.app_id.clone(), a.group))
                .collect::<Vec<_>>()
        })
        .into_iter()
        .filter_map(|(app, _g)| {
            node.hosted_even_empty(&app).map(|g| HostedGroup {
                status: g.status(),
                backup: checked.as_ref().and_then(|c| c.group(&app)),
                app,
            })
        })
        .collect();
    let (groups, next) = report::page_of(groups, after.as_deref(), limit, |g| g.app.clone());
    let (nodes, apps, accounts, founded_again) = node.sys(|s| {
        (
            s.fleet.nodes.values().cloned().collect::<Vec<_>>(),
            s.apps.records.len(),
            s.accounts.records.len(),
            *s.founded_again,
        )
    });
    // Counts and ids only: the Ops API never returns app state, names or
    // credentials (`/ops/placement` is the same: ids, zones, releases, counts).
    Ok(Json(OpsStatus {
        node: node.config.node_id,
        founding_error: node.founding_error(),
        system: node.system_status(),
        governance: node.sys(crate::system::SystemState::governance),
        items: groups,
        next,
        nodes,
        apps: apps as u64,
        accounts: accounts as u64,
        // This node's rollback counter (`rollback::Status`); null: unprotected.
        rollback: node.checkpoints.as_ref().and_then(|c| c.status()),
        outbound: Some(
            node.config
                .outbound
                .as_deref()
                .map_or_else(OutboundStatus::default, |o| OutboundStatus {
                    enabled: true,
                    any_host: o.any_host(),
                    hosts: o.host_count() as u64,
                }),
        ),
        backups: node.config.backup_dir.is_some().then(|| BackupsStatus {
            pieces: node.backs_apps_up_in_pieces(),
            pieces_fault: node.pieces_fault().map(str::to_owned),
            ..checked.map_or_else(BackupsStatus::default, |c| BackupsStatus::of(&c))
        }),
        founded_again,
    }))
}

/// Where every app's replicas are, for a rebalancer (mdma): each app's id,
/// group and replica node ids, and each node's id, zone, attested release and
/// app count. Ids and counts only: no names, state or credentials. Read from
/// the system state after a read index (`fresh` says whether this replica
/// caught up with the system leader).
async fn ops_placement(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<Placement>> {
    operator(&node, &headers)?;
    let fresh = node.sys_fresh().await;
    let (apps, nodes) = node.sys(|s| {
        let apps: Vec<PlacedApp> = s
            .apps
            .records
            .values()
            .map(|a| PlacedApp {
                app: a.app_id.clone(),
                group: a.group,
                replicas: a.replicas.clone(),
                moving: a.moving.is_some(),
            })
            .collect();
        let nodes: Vec<(u64, String, NodeRole, usize, bool)> = s
            .fleet
            .nodes
            .values()
            .map(|n| {
                let hosted = s
                    .apps
                    .records
                    .values()
                    .filter(|a| a.replicas.contains(&n.id))
                    .count();
                let draining = s.fleet.draining_nodes.contains(&n.id);
                (n.id, n.zone.clone(), n.role, hosted, draining)
            })
            .collect();
        (apps, nodes)
    });
    let releases =
        futures_util::future::join_all(nodes.iter().map(|(id, ..)| {
            tokio::time::timeout(PLACEMENT_RELEASE_WAIT, node.release_of_node(*id))
        }))
        .await;
    let nodes: Vec<PlacedNode> = nodes
        .into_iter()
        .zip(releases)
        .map(|((id, zone, role, hosted, draining), release)| PlacedNode {
            id,
            zone,
            role,
            release: release.ok().flatten(),
            apps: hosted as u64,
            draining,
        })
        .collect();
    // The logged cluster version (`null` until the system leader logs one):
    // a rollout is finished for the system log once it is the new release's.
    let cluster_version = node.sys(|s| s.cluster_version.clone());
    Ok(Json(Placement {
        fresh,
        apps,
        nodes,
        cluster_version,
    }))
}

/// What every app runs, for the operator (mdma): per app its id, group,
/// scope (organization id or `account`, never the account), bundle digest,
/// package release only where the operator may see it
/// (`SystemState::sees_release`: the releases it installed), who holds app
/// upgrades, its last upgrade by actor kind, the releases approved to hold
/// it, each replica's release and whether it is approved, and when it last
/// committed a write ([`with_last_writes`]). Paged.
async fn ops_apps(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    operator(&node, &headers)?;
    let (limit, after) = (q.limit()?, q.after()?);
    let fresh = node.sys_fresh().await;
    let releases = attested_releases(&node).await;
    let (mut apps, next, governance) = node.sys(|s| {
        let (page, next) = report::page(s, after.as_deref(), limit, |_| true);
        let apps: Vec<Value> = page
            .into_iter()
            .map(|a| report::app_json(s, a, &releases, &BTreeMap::new(), Reader::Operator))
            .collect();
        (apps, next, s.governance())
    });
    with_last_writes(&node, &mut apps).await;
    Ok(Json(json!(OpsApps {
        fresh,
        governance,
        items: apps,
        next,
    })))
}

/// Each organization's id and the releases approved to hold its apps, for
/// the operator. Paged like [`ops_apps`].
async fn ops_orgs(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult {
    operator(&node, &headers)?;
    let (limit, after) = (q.limit()?, q.after()?);
    let fresh = node.sys_fresh().await;
    let (orgs, next, governance) = node.sys(|s| {
        let (ids, next) = report::page_of(s.orgs.records.keys(), after.as_deref(), limit, |id| {
            (*id).clone()
        });
        let orgs: Vec<OrgApprovals> = ids
            .into_iter()
            .map(|id| OrgApprovals {
                org: id.clone(),
                approved_releases: report::approved_releases(s.approved_for(id)),
            })
            .collect();
        (orgs, next, s.governance())
    });
    Ok(Json(json!(OpsOrgs {
        fresh,
        governance,
        items: orgs,
        next,
    })))
}

/// `GET /ops/groups`: the control-plane groups this node hosts (root, every tenant group, every
/// session group), each with this node's role in it, its leader, members, indexes and state
/// size, so an operator sees which group is hot or behind and where it sits. Ids and counts
/// only, as this node sees them now (no read index: a lagging replica is what it shows).
/// Paged by group id ([`Node::control_groups`]).
async fn ops_groups(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<OpsGroups>> {
    operator(&node, &headers)?;
    let limit = q.limit()?;
    let after = match q.after()? {
        None => None,
        Some(a) => Some(
            a.parse::<u64>()
                .map_err(|_| ApiError::bad_request("BAD_CURSOR", "not a cursor of this list"))?,
        ),
    };
    let me = node.config.node_id;
    let checked = node.backups_checked();
    let (page, next) = node.control_groups(after, limit);
    let groups = page
        .into_iter()
        .map(|(family, key, st)| {
            let role = if st.is_leader {
                "leader"
            } else if st.voters.contains(&me) {
                "voter"
            } else if st.learners.contains(&me) {
                "learner"
            } else {
                "none"
            };
            let subject = match family {
                "root" => crate::backup::SYSTEM.to_owned(),
                family => format!("{family}-{key}"),
            };
            ControlGroup {
                backup: checked.as_ref().and_then(|c| c.group(&subject)),
                state_bytes: crate::metrics::family_state_bytes_of(family, &key),
                family: family.to_owned(),
                key,
                group: st.group,
                role: role.to_owned(),
                leader: st.leader,
                term: st.term,
                last_log: st.last_log,
                applied: st.applied,
                lag: st.last_log.unwrap_or(0).saturating_sub(st.applied),
                voters: st.voters,
                learners: st.learners,
                stopped: st.stopped.is_some(),
            }
        })
        .collect();
    Ok(Json(OpsGroups {
        node: me,
        items: groups,
        next: next.map(|g| report::cursor_of(&g.to_string())),
    }))
}

#[derive(Deserialize)]
pub(super) struct NodeBody {
    id: u64,
    addr: String,
    #[serde(default)]
    zone: String,
    #[serde(default, rename = "operatorProof")]
    operator_proof: Option<OperatorProofBody>,
    #[serde(default)]
    role: NodeRole,
    #[serde(default)]
    pool: String,
}

/// Register a node: the operator's decision, signed
/// (`cluster / __register_node / { id, addr, zone }`, plus `role` for a job node; 428 first).
async fn ops_register_node(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<NodeBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    let st = node.system.status();
    let member = st.voters.iter().chain(&st.learners).any(|m| *m == b.id)
        || node.config.peers.contains_key(&b.id);
    if b.role == NodeRole::Job && member {
        return Err(ApiError::bad_request(
            "NODE_HOLDS_CLUSTER",
            "that node is a member of this cluster: it cannot be a job node",
        ));
    }
    if !matches!(
        url::Url::parse(&b.addr)
            .map(|u| u.scheme().to_owned())
            .as_deref(),
        Ok("http" | "https")
    ) {
        return Err(ApiError::bad_request(
            "BAD_ADDRESS",
            "a node's address is an http or https URL",
        ));
    }
    let wanted = crate::system::normalize_addr(&b.addr);
    let taken = node
        .config
        .peers
        .iter()
        .any(|(id, addr)| *id != b.id && crate::system::normalize_addr(addr) == wanted)
        || node.sys(|s| {
            s.fleet
                .nodes
                .values()
                .any(|n| n.id != b.id && crate::system::normalize_addr(&n.addr) == wanted)
        });
    if taken {
        return Err(ApiError::new(
            409,
            "ADDRESS_TAKEN",
            "another node has that address",
        ));
    }
    // Only a job node has a pool, and registering one already waits for every node to upgrade.
    if b.pool.len() > crate::system::MAX_POOL_NAME_BYTES {
        return Err(ApiError::bad_request(
            "BAD_POOL",
            "a pool's name is at most 64 bytes",
        ));
    }
    if b.role != NodeRole::Job && !b.pool.is_empty() {
        return Err(ApiError::bad_request(
            "POOL_FOR_JOB_NODES",
            "only a job node is registered in a pool",
        ));
    }
    if b.role == NodeRole::Job {
        node.require_upgraded_nodes().await?;
    }
    let mut args = json!({ "id": b.id, "addr": b.addr, "zone": b.zone });
    if b.role != NodeRole::Replica {
        args["role"] = json!(b.role);
    }
    if !b.pool.is_empty() {
        args["pool"] = json!(b.pool);
    }
    let proof = operator_proof(&node, "cluster", "__register_node", &args, b.operator_proof)?;
    let _ok = node
        .sys_write(&SystemCmd::RegisterNode {
            node: crate::types::NodeRecord {
                id: b.id,
                addr: b.addr,
                zone: b.zone,
                role: b.role,
                pool: b.pool,
                slots: 0,
            },
            proof,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Remove a node: out of the directory and the system group. Refused while an
/// app keeps a replica on it (move them with `/ops/apps/{app}/replicas`). Runs
/// on the system leader; any other node answers `421 NOT_LEADER`. A registered
/// learner takes the removed voter's place while fewer than 3 voters are left.
/// The most group ids a refused node removal names: the count says how many there are.
const MAX_GROUPS_NAMED: usize = 8;

async fn ops_remove_node(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: axum::body::Bytes,
) -> ApiResult {
    operator(&node, &headers)?;
    // Signed (`cluster / __remove_node / { id }`, 428 first) before the
    // leader redirect, so the signed retry can go to the leader as it is.
    let given = ops_proof_body::<OpsProofBody>(&body)?.operator_proof;
    let proof = operator_proof(
        &node,
        "cluster",
        "__remove_node",
        &json!({ "id": id }),
        given,
    )?;
    // The turn first: what is checked below holds until the change.
    let turn = node.system_members_turn(crate::node::system_write_deadline());
    let Some(_turn) = turn.await else {
        return Err(ApiError::unavailable(
            "another change of the system group's members is under way; retry in a moment",
        ));
    };
    node.refuse_once_removed()?;
    let st = node.system.status();
    if !st.is_leader {
        node.refuse_clients_once_struck()?;
        let addr = st
            .leader
            .and_then(|l| node.sys(|s| s.fleet.nodes.get(&l).map(|n| (l, n.addr.clone()))));
        return Err(membership_err(&calimero_log::WriteError::NotLeader {
            leader: addr,
        }));
    }
    if !node.sys_caught_up().await {
        return Err(ApiError::unavailable(
            "the system group did not confirm its leader; retry in a moment",
        ));
    }
    if node.struck() {
        return Err(ApiError::unavailable(
            "this leader is removed from the fleet itself and hands the lead on; ask the next leader in a moment",
        ));
    }
    if st.voters == [id] {
        return Err(ApiError::bad_request(
            "LAST_NODE",
            "the cluster's last voter cannot be removed",
        ));
    }
    // Placed tenant and session groups keep their own voters: a node is removed only once
    // none of them votes on it, or removing several in turn could leave one without a quorum,
    // which no membership change can then repair. The first ask drains it (`DrainNode`, on
    // the removal's own signature, unspent), each such group's leader moves its vote off it,
    // and the same signed request goes ahead once none is left
    // ([placement design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-placement.md)).
    // Struck already: this request goes on from there.
    let struck = || node.sys(|s| s.fleet.removed_nodes.contains(&id));
    let voting = node.family_groups_voting_on(id);
    if !voting.is_empty() {
        if !struck() && !node.sys(|s| s.fleet.draining_nodes.contains(&id)) {
            let _drained = node
                .sys_write(&SystemCmd::DrainNode {
                    id,
                    before_moves: false,
                    proof: proof.clone(),
                })
                .await?;
        }
        return Err(still_voting(&node, id, &voting).await);
    }
    let feature = crate::system::cluster_version::Feature::RepeatedRemovals;
    // One voter leaves at a time. The version has every node refuse this strike if another one is
    // logged first, under this leader or the next.
    let mut fleet_version = None;
    if !struck() {
        let (version, unfinished) = node.removals_before(id);
        if let Some(first) = unfinished.first() {
            return Err(ApiError::unavailable(&format!(
                "node {first} is removed from the fleet and votes in the system group still: wait until its removal is finished, then remove node {id}"
            )));
        }
        fleet_version = node.feature_logged(feature).then_some(version);
        // Once struck, the node cannot stay: refuse here what would stop its leaving.
        let not_yet = |e| {
            ApiError::unavailable(&format!(
                "node {id} cannot leave the system group yet: {e}; retry in a moment"
            ))
        };
        let voters = node.system_voters_without(id).await.map_err(not_yet)?;
        node.can_go_on_with(&voters).await.map_err(not_yet)?;
    }
    #[cfg(feature = "testing")]
    crate::testing::removal_parked(
        &node.config.public_url,
        crate::testing::RemovalStep::GroupsChecked,
    )
    .await;
    let strike = SystemCmd::RemoveNode {
        id,
        fleet_version,
        proof,
    };
    if struck() && !node.feature_logged(feature) {
        // Judged here only: every node would refuse the entry.
        node.sys_machine(|m| crate::system::prejudge(m, &strike))
            .map_err(crate::node::rejected)?;
    } else {
        let written = node.sys_write(&strike).await;
        let _struck = written.map_err(|e| {
            if e.code == "FLEET_CHANGED" {
                ApiError::unavailable(&e.message)
            } else {
                e
            }
        })?;
    }
    // Looked at again after the strike.
    let voting = node.family_groups_voting_on(id);
    if !voting.is_empty() {
        return Err(still_voting(&node, id, &voting).await);
    }
    if node.system.member_addr(id).is_some() {
        leave_system_group(&node, id).await?;
    }
    // Done once the change is committed.
    node.system
        .wait_left(id, node.leave_deadline())
        .await
        .map_err(|e| left_err(&node, id, crate::node::StillMember::NotChanged(e)))?;
    // Or since.
    let voting = node.family_groups_voting_on(id);
    if !voting.is_empty() {
        return Err(still_voting(&node, id, &voting).await);
    }
    Ok(Json(json!(NodeRemoved {
        status: node.system_status(),
    })))
}

/// Drain a node that apps still keep replicas on: nothing new is placed on it, and an app may be
/// moved onto the nodes that stay, however few. The way to a cluster of fewer than 3 nodes: drain
/// those that go, move the apps, then remove them (`DELETE /ops/nodes/{id}` refuses as ever while
/// an app is on the node). On any node; signed as the removal is, and registering the node again
/// ends the drain.
async fn ops_drain_node(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<u64>,
    body: axum::body::Bytes,
) -> ApiResult {
    operator(&node, &headers)?;
    let given = ops_proof_body::<OpsProofBody>(&body)?.operator_proof;
    let proof = operator_proof(
        &node,
        "cluster",
        "__remove_node",
        &json!({ "id": id }),
        given,
    )?;
    let _drained = node
        .sys_write(&SystemCmd::DrainNode {
            id,
            before_moves: true,
            proof,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Tenant or session groups (`voting`) vote on node `id` still. Names the nodes that a vote may
/// wait for.
async fn still_voting(node: &Node, id: u64, voting: &[u64]) -> ApiError {
    let mut silent = node.silent_members().await;
    silent.retain(|n| *n != id);
    let waits = if silent.is_empty() {
        String::new()
    } else {
        format!("; these nodes do not answer: {silent:?}, and a vote that moves to one of them waits until it answers or is removed")
    };
    let named: Vec<String> = voting
        .iter()
        .take(MAX_GROUPS_NAMED)
        .map(u64::to_string)
        .collect();
    ApiError::unavailable(&format!(
        "node {id} is draining: {} tenant or session groups still vote on it (groups {}{}); they are moving off it: retry in a moment{waits}",
        voting.len(),
        named.join(", "),
        if voting.len() > MAX_GROUPS_NAMED { ", …" } else { "" }
    ))
}

/// The removal's second step: node `id`, struck from the fleet, leaves the system group.
async fn leave_system_group(node: &Node, id: u64) -> Result<(), ApiError> {
    let failed = |e| left_err(node, id, e);
    let voters = node.system_voters_without(id).await.map_err(failed)?;
    // Judged on the newest state: the id may be registered again.
    if !node.sys(|s| s.fleet.removed_nodes.contains(&id)) {
        return Err(ApiError::unavailable(&format!(
            "node {id} was registered again while it was removed: it stays"
        )));
    }
    node.leave_system_group(id, voters).await.map_err(failed)
}

/// Why node `id`, struck from the fleet, is not known to have left the system group.
fn left_err(node: &Node, id: u64, e: crate::node::StillMember) -> ApiError {
    use crate::node::StillMember;
    match e {
        StillMember::NotChanged(e @ calimero_log::WriteError::TimedOut { .. }) => {
            voters_behind(node, &e)
        }
        StillMember::NotChanged(e) => membership_err(&e),
        e => ApiError::unavailable(&format!(
            "node {id} is removed from the fleet, but {e}; retry in a moment"
        )),
    }
}

#[derive(Deserialize)]
pub(super) struct ReplicaBody {
    replicas: Vec<u64>,
    #[serde(default, rename = "operatorProof")]
    operator_proof: Option<OperatorProofBody>,
}

/// The `503` of a system voter change that did not commit in time, naming the voters whose
/// log is behind the leader's.
fn voters_behind(node: &Node, e: &calimero_log::WriteError) -> ApiError {
    let metrics = node.system.metrics();
    let last = metrics.last_log_index.unwrap_or(0);
    let behind: Vec<String> = metrics
        .replication
        .iter()
        .flatten()
        .filter(|(_, log)| log.map_or(0, |l| l.index) < last)
        .map(|(peer, _)| peer.to_string())
        .collect();
    ApiError::unavailable(&format!(
        "the system group's voter change did not commit in {} s ({e}); members behind: [{}]; retry once they answer",
        crate::node::SYSTEM_WRITE_TIMEOUT.as_secs(),
        behind.join(", ")
    ))
}

/// A membership change failed; a follower names the leader to retry at.
fn membership_err(e: &calimero_log::WriteError) -> ApiError {
    match e {
        calimero_log::WriteError::NotLeader {
            leader: Some((id, addr)),
        } => not_leader("send this to the app group's leader", Some(*id), addr),
        _ => ApiError::unavailable(&e.to_string()),
    }
}

/// Whether `target` is fewer nodes than an app is kept on: 3, or as many as there are. A node
/// being drained counts on neither side, so the apps of a cluster that shrinks can follow it.
fn too_few(node: &Node, target: &std::collections::BTreeSet<u64>) -> bool {
    node.sys(|s| {
        let staying: std::collections::BTreeSet<u64> = s.staying_nodes().collect();
        target.len() < 3.min(s.replica_nodes().count())
            && target.intersection(&staying).count() < staying.len().clamp(1, 3)
    })
}

fn too_few_err() -> ApiError {
    ApiError::bad_request(
        "TOO_FEW",
        "an app keeps at least 3 replicas, or one on each node that is not being drained: fewer are taken only where a majority of its group confirms that exactly those nodes vote now",
    )
}

/// Whether an app may stay on `target`, fewer nodes than an app is kept on: exactly those vote
/// already. Not while it is `restoring`, as a restore's seed votes alone only at first.
fn few_may_stay(
    voters: Option<&std::collections::BTreeSet<u64>>,
    target: &std::collections::BTreeSet<u64>,
    restoring: bool,
) -> bool {
    !restoring && voters == Some(target)
}

/// [`few_may_stay`] by the voters a majority of the app's group confirms.
async fn votes_there(
    node: &Node,
    app_id: &str,
    target: &std::collections::BTreeSet<u64>,
) -> Result<bool, ApiError> {
    let app = node.app(app_id).await?;
    let led = node.app_group_leader(app.group).await?;
    let voters = led.and_then(|(_, members)| settled_voters(&members));
    Ok(few_may_stay(voters.as_ref(), target, app.restore.is_some()))
}

/// The refusal that sends the caller to node `leader`, unless that is this one.
fn led_by(node: &Node, leader: Option<u64>) -> ApiError {
    let id = leader.filter(|id| *id != node.config.node_id);
    let addr = id.and_then(|id| node.sys(|s| s.fleet.nodes.get(&id).map(|n| (id, n.addr.clone()))));
    membership_err(&calimero_log::WriteError::NotLeader { leader: addr })
}

/// `GET /ops/differences`: every difference between replicas that waits for the operator, on any
/// node ([`crate::system::DifferenceRecord`]), and what only this node can say: those it found that
/// root's log does not have yet, and the apps it leads without a whole comparison.
async fn ops_differences(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<OpsDifferences>> {
    operator(&node, &headers)?;
    let fresh = node.sys_fresh().await;
    let runs_on = |app: &str| node.sys(|s| s.apps.records.get(app).map(|a| a.group));
    let shown = |logged: bool| {
        move |(group, r): (u64, crate::system::DifferenceRecord)| OpenDifference {
            current: runs_on(&r.app) == Some(group),
            logged,
            full: r.full,
            full_by: reports(&r.full_by),
            seen: r.seen(group),
            sightings: (r.open.iter())
                .map(|s| DifferenceSighting::of(&r.app, group, s))
                .collect(),
            app: r.app,
            group,
        }
    };
    let logged = node.open_differences().into_iter().map(shown(true));
    let waiting = node.unreported_differences().into_iter().map(shown(false));
    let missing = |(id, why)| MissingVoter { node: id, why };
    let not_compared = node
        .apps_not_compared()
        .into_iter()
        .map(|n| AppNotCompared {
            app: n.app,
            group: n.group,
            since: crate::system::rfc3339(n.since / 1000),
            missing: n.missing.into_iter().map(missing).collect(),
        });
    Ok(Json(OpsDifferences {
        node: node.config.node_id,
        fresh,
        recorded: node.feature_logged(crate::system::cluster_version::Feature::ProvenHistory),
        items: logged.chain(waiting).collect(),
        not_compared: not_compared.collect(),
    }))
}

/// Refuse `side` as the right one of an app's group unless one of its `voters` is on it; `503`
/// while nobody knows them, which says nothing about the side.
fn right_side_votes(
    voters: Option<&std::collections::BTreeSet<u64>>,
    side: &std::collections::BTreeSet<u64>,
) -> Result<(), ApiError> {
    let voters = voters.ok_or_else(|| {
        ApiError::unavailable("nobody could say who votes in this app's group; try again")
    })?;
    if side.is_disjoint(voters) {
        return Err(ApiError::new(
            409,
            "RIGHT_SIDE_LEFT",
            "no voter of this app is known to have had that state: name another side, or restore \
             the app from a backup, which puts it into a new group, and then decide that none was \
             right",
        ));
    }
    Ok(())
}

/// Record which state was right where an app's replicas differed, or that none was. Any node
/// answers for what root's log has; for a group the app left that root knows nothing of, the node
/// that found it. It proves no state and changes no replica: the operator then moves the app off the
/// wrong ones, or restored it already.
async fn ops_digest_difference(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(b): Json<DifferenceBody>,
) -> ApiResult<Json<DifferenceDecided>> {
    use crate::system::{DIFFERENCE_CHANGED, STILL_IN_GROUP};
    let app_id = node.canonical_app_id(&app_id);
    operator(&node, &headers)?;
    node.require_features(&[crate::system::cluster_version::Feature::ProvenHistory])
        .await?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let app = node.app(&app_id).await?;
    let current = app.group == b.group;
    let brought = (b.right.is_none() && !current)
        .then(|| node.unreported_differences().remove(&b.group))
        .flatten()
        .filter(|_| node.sys(|s| !s.apps.differences.contains_key(&b.group)));
    let open = node.open_differences().remove(&b.group);
    let open = open.or_else(|| brought.clone());
    let Some(open) = open.filter(|r| r.app == app_id) else {
        return Err(ApiError::new(
            409,
            "NO_DIFFERENCE",
            "no difference between this app's replicas in that group waits for a decision",
        ));
    };
    let changed = || crate::node::rejected(&DIFFERENCE_CHANGED);
    let mut unconfirmed = false;
    let mut replace = std::collections::BTreeSet::new();
    if let Some(right) = &b.right {
        let sighting = (open.open.iter())
            .find(|s| Some(s.index) == b.index && s.seen(&app_id, b.group) == b.seen)
            .ok_or_else(changed)?;
        let side = sighting.sides.get(right).ok_or_else(changed)?;
        unconfirmed = sighting.confirmed.is_empty();
        if current {
            let members = node.app_group_leader(b.group).await?;
            right_side_votes(members.and_then(|(_, m)| settled_voters(&m)).as_ref(), side)?;
            let wrong = sighting.nodes().filter(|n| !side.contains(n));
            replace = wrong.filter(|n| app.replicas.contains(n)).collect();
        }
    } else {
        if b.index.is_some() || open.seen(b.group) != b.seen {
            return Err(changed());
        }
        if current && !open.only_full() {
            return Err(crate::node::rejected(&STILL_IN_GROUP));
        }
    }
    let right = b.right.as_deref();
    let proof = operator_proof(
        &node,
        &app_id,
        "__digest_difference",
        &crate::system::difference_args(b.group, b.index, &b.seen, right),
        b.operator_proof,
    )?;
    let _decided = node
        .sys_write(&SystemCmd::DecideDifference {
            app_id: app_id.clone(),
            group: b.group,
            index: b.index,
            seen: b.seen,
            right: b.right.clone(),
            record: brought.clone().map(Box::new),
            at: super::command_time_ms(&node),
            proof,
        })
        .await?;
    if let Some(brought) = brought {
        node.drop_decided(b.group, &brought);
    }
    let next = if replace.is_empty() {
        "this proves no state; no replica of the app is left to replace"
    } else if unconfirmed {
        "this proves no state: replace the replicas named with `meroctl ops move`. No other \
         replica could confirm this difference, so one that still differs is shown again until then"
    } else {
        "this proves no state: replace the replicas named with `meroctl ops move`"
    };
    Ok(Json(DifferenceDecided {
        app: app_id,
        group: b.group,
        index: b.index,
        right: b.right,
        replace,
        proven: false,
        next: next.to_owned(),
    }))
}

/// Move an app to a new replica set: add learners, wait, then switch voters.
/// Runs on the app group's leader; any other replica answers `421 NOT_LEADER`.
/// Safe for a rebalancer to repeat or race: a move to the set the app already
/// has answers `unchanged: true` and writes nothing, and a second move of the
/// same app while one runs here is refused `409 MOVE_IN_PROGRESS`.
async fn ops_set_replicas(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(app_id): Path<String>,
    Json(b): Json<ReplicaBody>,
) -> ApiResult {
    let app_id = node.canonical_app_id(&app_id);
    operator(&node, &headers)?;
    let target: std::collections::BTreeSet<u64> = b.replicas.iter().copied().collect();
    if target.len() != b.replicas.len() {
        return Err(ApiError::bad_request(
            "DUPLICATE_REPLICA",
            "a node is named twice",
        ));
    }
    if too_few(&node, &target) && !votes_there(&node, &app_id, &target).await? {
        return Err(too_few_err());
    }
    if let Some(id) = node.sys(|s| {
        target
            .iter()
            .copied()
            .find(|id| !s.fleet.nodes.contains_key(id))
    }) {
        return Err(ApiError::bad_request(
            "UNKNOWN_NODE",
            &format!("node {id} is not registered"),
        ));
    }
    if let Some(id) = node.sys(|s| {
        target
            .iter()
            .copied()
            .find(|id| s.replica_node(id).is_none())
    }) {
        return Err(ApiError::bad_request(
            "JOB_NODE",
            &format!("node {id} is a job node: it holds no app"),
        ));
    }
    // One signature over the target covers both of the move's writes
    // (`system::authorize`); asked for before the leader redirect, so the
    // signed retry goes to the leader as it is.
    settle_app_statements(&node).await;
    let proof = operator_proof(
        &node,
        &app_id,
        "__set_replicas",
        &node.sys(|s| s.app_statement(&app_id, json!({ "replicas": target }))),
        b.operator_proof,
    )?;
    let app = node.app(&app_id).await?;
    // The operator moves an app only onto nodes on a release its owner
    // approved: a move is how data would reach a new image.
    for id in &target {
        let release = node.release_of_node(*id).await;
        if !node.sys(|s| s.release_may_hold(&app, release.as_deref())) {
            return Err(ApiError::forbidden(&format!(
                "node {id} runs release {}, which is not approved for this app",
                release.as_deref().unwrap_or("(not attested yet)")
            )));
        }
    }
    // Nor onto a node whose runtime is older than the app's release needs:
    // it could not run the app. Nodes it is on already are not judged, so an
    // app on such a node can always be moved off it.
    let joining: Vec<u64> = target
        .iter()
        .copied()
        .filter(|id| !app.replicas.contains(id))
        .collect();
    node.require_runtime(
        &joining,
        app.release.as_ref(),
        &app.bundle,
        &release_label(app.release.as_ref(), &app.bundle),
    )
    .await?;
    // Only the leader changes membership; others redirect before writing
    // anything. The nodes are asked who leads, also by one that leads: the record may name none
    // that holds the group, and two may lead one of their own. Without an answer another one
    // names the leader it knows, else a replica.
    let leader = (node.app_group_leader(app.group).await?).map(|(id, _)| id);
    let hosted = node.hosted_even_empty(&app_id).map(|g| g.status());
    if !hosted.as_ref().is_some_and(|st| st.is_leader) {
        let known = hosted.map_or(app.replicas.first().copied(), |st| st.leader);
        if leader.is_some_and(|id| !app.replicas.contains(&id)) {
            record_where_it_is(&node, &app_id, &target, &proof).await?;
        }
        return Err(led_by(&node, leader.or(known)));
    }
    if leader != Some(node.config.node_id) {
        return Err(ApiError::unavailable(
            "no majority confirmed in time that this node leads the app: send the move again",
        ));
    }
    // One move per app at a time: two would each record their own union and
    // final set, and the directory could end naming neither group's voters.
    let Some(moving) = node.begin_move(&app_id) else {
        return Err(ApiError::new(
            409,
            "MOVE_IN_PROGRESS",
            "this app's replicas are being moved or restored; retry once that answers",
        ));
    };
    // The move runs to the end in a task of its own, which holds the guard:
    // a caller that disconnects does not leave it half done and unguarded.
    tokio::spawn(move_replicas(node, app_id, target, proof, moving))
        .await
        .map_err(|e| ApiError::internal(&e.to_string()))?
}

/// Add each of `nodes` to `g` and wait until all of them follow it: a voter change onto one that
/// lags stops the app's writes. A voter is added again for the entry it makes, which a node that
/// is down does not take; without it that node looks caught up on an idle app.
async fn all_follow(
    node: &Node,
    app: &str,
    g: &calimero_log::Group<crate::app::AppMachine>,
    nodes: &[(u64, String)],
) -> Result<(), ApiError> {
    (node.ask_to_await_leader(app, g, nodes).await).map_err(|e| membership_err(&e))?;
    let mut added = Vec::new();
    for (id, addr) in nodes.iter().filter(|(id, _)| *id != node.config.node_id) {
        let index = g
            .add_learner_unwaited(*id, addr.clone(), crate::node::app_write_deadline())
            .await
            .map_err(|e| membership_err(&e))?;
        added.push((*id, index));
    }
    let follow = (added.iter())
        .map(|(id, index)| g.wait_following(*id, Some(*index), node.move_join_stall()));
    let _all = futures_util::future::try_join_all(follow)
        .await
        .map_err(|e| membership_err(&e))?;
    Ok(())
}

/// `step` of a move or a restore while it holds the app's writes, ended `503` at `until`.
async fn while_held<T>(
    until: tokio::time::Instant,
    step: impl std::future::Future<Output = Result<T, ApiError>>,
) -> Result<T, ApiError> {
    let ended = tokio::time::timeout_at(until, step).await;
    ended.unwrap_or_else(|_| {
        Err(ApiError::unavailable(
            "the app's writes were held as long as they may be and its voters are unchanged; try again",
        ))
    })
}

/// Whether `now` is `before`, an app's record as a replica move read it first, in another
/// organization: the app went there with that record while the move ran, which records itself again.
fn carried_away(now: &crate::types::AppRecord, before: &crate::types::AppRecord) -> bool {
    now.org != before.org
        && now.group == before.group
        && now.replicas == before.replicas
        && now.moving == before.moving
        && now.replicas_epoch <= before.replicas_epoch + 1
}

/// Whether `app`'s record says that a move onto `target` ended.
fn recorded(app: &crate::types::AppRecord, target: &std::collections::BTreeSet<u64>) -> bool {
    let named: std::collections::BTreeSet<u64> = app.replicas.iter().copied().collect();
    app.moving.is_none() && named == *target
}

/// The two writes of a move of `app`, as read, onto `target`.
///
/// `replicas[0]` forms the group when it is created (`Node::ensure_app_group` initializes it
/// there): every set a move records keeps the current replicas first, in their order, so it is
/// never a node that has not joined the group yet. The system group compares these sets as sets.
fn move_writes(
    app: &crate::types::AppRecord,
    target: &std::collections::BTreeSet<u64>,
    steps: bool,
    proof: &Value,
) -> [SystemCmd; 2] {
    let joining = (target.iter().copied()).filter(|id| !app.replicas.contains(id));
    let union: Vec<u64> = app.replicas.iter().copied().chain(joining).collect();
    let last = (union.iter().copied())
        .filter(|id| target.contains(id))
        .collect();
    let begins = crate::system::MoveStep::Begin {
        org: app.org.clone(),
        epoch: app.replicas_epoch,
    };
    [(union, begins), (last, crate::system::MoveStep::Finish)].map(|(replicas, step)| {
        SystemCmd::SetReplicas {
            app_id: app.app_id.clone(),
            replicas,
            step: steps.then_some(step),
            proof: proof.clone(),
        }
    })
}

/// Record a move of `app`, as read, whose target votes already, which needs no leadership of the
/// app's group. Done too where another node recorded the same meanwhile.
async fn record_moved(
    node: &Node,
    app: &crate::types::AppRecord,
    target: &std::collections::BTreeSet<u64>,
    proof: &Value,
) -> Result<(), ApiError> {
    let steps = node
        .require_features(&[crate::system::cluster_version::Feature::ReplicaMoveSteps])
        .await
        .is_ok();
    let [begin, finish] = move_writes(app, target, steps, proof);
    let written = async {
        if steps {
            let _began = node.sys_write(&begin).await?;
        }
        node.sys_write(&finish).await
    };
    let Err(e) = written.await else {
        return Ok(());
    };
    // Read until the other node's second write is in.
    crate::node::retry_within(LAST_HAND_OVER_WITHIN, LAST_HAND_OVER_PAUSE, || async {
        let now = node.app_caught_up(&app.app_id, None).await?;
        let done = now.group == app.group && recorded(&now, target);
        done.then_some(()).ok_or_else(|| e.clone())
    })
    .await
}

/// Hands `to` the files of `app` they lack (`handed` are there) and holds back the writes of `g`,
/// for its voters to change onto them: answers the hold, when it began and when it ends.
pub(crate) async fn hold_with_files_on(
    node: &Node,
    app: &crate::types::AppRecord,
    g: &calimero_log::Group<crate::app::AppMachine>,
    to: &[(u64, String)],
    handed: &std::collections::HashSet<String>,
) -> Result<
    (
        calimero_log::HeldProposals,
        tokio::time::Instant,
        tokio::time::Instant,
    ),
    ApiError,
> {
    crate::node::retry_within(LAST_HAND_OVER_WITHIN, LAST_HAND_OVER_PAUSE, || async {
        node.move_step("handing over").await?;
        let most = node
            .hand_over_bytes(app, g, to, handed, Duration::ZERO)
            .await?;
        let since = tokio::time::Instant::now();
        let until = since + node.move_hold_limit();
        let held = (g.hold_proposals(until).await).map_err(|e| membership_err(&e))?;
        let rest = async {
            node.move_step("holding").await?;
            node.hand_over_bytes(app, g, to, &most, Duration::ZERO)
                .await
        };
        let _all = while_held(until, rest).await?;
        Ok((held, since, until))
    })
    .await
}

/// The voters among `members`; `None` while they change, when nobody votes for good.
fn settled_voters(members: &crate::node::Members) -> Option<std::collections::BTreeSet<u64>> {
    let voters = (members.iter()).filter_map(|(id, votes)| votes.then_some(*id));
    Some(voters.collect()).filter(|v: &std::collections::BTreeSet<u64>| !v.is_empty())
}

/// Record that app `app_id` is on `target`, where only its record is wrong: a node it does not
/// name leads the group, and may hold no copy of the organization to judge the move by. Refused
/// where other nodes vote; left to the leader while a move or a restore is under way, which chose
/// the voters it ends with from the record as it was.
async fn record_where_it_is(
    node: &Node,
    app_id: &str,
    target: &std::collections::BTreeSet<u64>,
    proof: &Value,
) -> Result<(), ApiError> {
    // The record before the members: a move that begins in between refuses the first write.
    let app = node.app_caught_up(app_id, None).await?;
    let Some((leader, members)) = node.app_group_leader(app.group).await? else {
        return Ok(());
    };
    let under_way = app.moving.is_some() || app.restore.is_some();
    if under_way || app.replicas.contains(&leader) {
        return Ok(());
    }
    let Some(voters) = settled_voters(&members) else {
        return Ok(());
    };
    if voters != *target {
        return Err(ApiError::new(
            409,
            "APP_ELSEWHERE",
            &format!("the app is on nodes {voters:?}, which its record does not name: send a move onto them first"),
        ));
    }
    record_moved(node, &app, target, proof).await
}

/// The body of [`ops_set_replicas`], on the app group's leader, under `moving`.
async fn move_replicas(
    node: Arc<Node>,
    app_id: String,
    target: std::collections::BTreeSet<u64>,
    proof: Value,
    moving: crate::node::MoveGuard,
) -> ApiResult {
    // The replica set as of now, not as of before the guard.
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let app = node.app_caught_up(&app_id, None).await?;
    // Asked of the nodes where the log does not say yet: a move without steps could undo another.
    let steps = match node
        .require_features(&[crate::system::cluster_version::Feature::ReplicaMoveSteps])
        .await
    {
        Ok(()) => true,
        Err(e) if e.code == FEATURE_NOT_ACTIVE => false,
        Err(e) => return Err(e),
    };
    let g = node
        .hosted_even_empty(&app_id)
        .ok_or_else(|| ApiError::bad_request("NOT_HOSTED", "send this to a current replica"))?;
    // Until a restore's seed purged its log, a node that joins would copy a log without the
    // backup's rows, and the seed could no longer load them.
    if app.restore.is_some() && g.purged().is_none() {
        return Err(ApiError::new(
            409,
            "MOVE_IN_PROGRESS",
            "this app is being restored; retry once its seed holds the backup",
        ));
    }
    let answer = |unchanged| {
        Ok(Json(json!(ReplicasSet {
            status: g.status(),
            unchanged,
        })))
    };
    let current: std::collections::BTreeSet<u64> = app.replicas.iter().copied().collect();
    let st = g.status();
    let voters: std::collections::BTreeSet<u64> = st.voters.iter().copied().collect();
    // The voters may have changed since the request was let in.
    if too_few(&node, &target) && !few_may_stay(Some(&voters), &target, app.restore.is_some()) {
        return Err(too_few_err());
    }
    // The learners the app is not moved onto: voters a move dropped, or nodes one cut short added.
    let take_out_others = || {
        let others = (g.status().learners.into_iter()).filter(|id| !target.contains(id));
        g.remove_learners(others.collect(), crate::node::take_out_deadline())
    };
    let on_target = voters == target;
    if on_target && recorded(&app, &target) {
        take_out_others().await.map_err(|e| membership_err(&e))?;
        return answer(true);
    }
    // Already the target (the move only adds nodes): without steps this write spends the
    // signature, and the final one is not needed.
    let grows = target.is_superset(&current);
    // Every node of the union starts the group before membership changes.
    let [begin, finish] = move_writes(&app, &target, steps, &proof);
    let began = match node.sys_write(&begin).await {
        Ok(began) => began,
        // Another node may have recorded where the app is meanwhile.
        Err(e) => {
            let now = node.app_caught_up(&app_id, None).await?;
            if on_target && now.group == app.group && recorded(&now, &target) {
                return answer(true);
            }
            return Err(e);
        }
    };
    tokio::time::sleep(Duration::from_millis(500)).await;
    take_out_others().await.map_err(|e| membership_err(&e))?;
    let addrs: Vec<(u64, String)> = node.sys(|s| {
        target
            .iter()
            .filter_map(|r| s.fleet.nodes.get(r).map(|n| (*r, n.addr.clone())))
            .collect()
    });
    // The new replicas get the bundle and blobs before they can vote. Every target node is handed
    // everything where the sets differ, where the app ends on fewer nodes, or where a move was cut
    // short.
    let hand_to_all = voters != current || target.len() < current.len() || app.moving.is_some();
    let joining: Vec<(u64, String)> = addrs
        .iter()
        .filter(|(id, _)| {
            if hand_to_all {
                *id != node.config.node_id
            } else {
                !current.contains(id)
            }
        })
        .cloned()
        .collect();
    let handed = node
        .hand_over_bytes(
            &app,
            &g,
            &joining,
            &std::collections::HashSet::new(),
            HAND_OVER_AGAIN_WITHIN,
        )
        .await?;
    node.move_step("joining").await?;
    all_follow(&node, &app_id, &g, &addrs).await?;
    let (held, since, until) = hold_with_files_on(&node, &app, &g, &joining, &handed).await?;
    node.move_step("voting").await?;
    let now = while_held(until, node.app_caught_up(&app_id, None)).await?;
    if now.group != app.group || steps && now.moving.as_deref() != began["move"].as_str() {
        drop(held);
        if carried_away(&now, &app) {
            return Box::pin(move_replicas(node, app_id, target, proof, moving)).await;
        }
        if now.group == app.group {
            let added = (g.status().learners.into_iter()).collect();
            let by = crate::node::app_write_deadline();
            if let Err(e) = g.remove_learners(added, by).await {
                warn!(app = %app_id, error = %e, "a replaced move's new nodes stay learners");
            }
        }
        return Err(crate::node::rejected(crate::system::MOVE_REPLACED));
    }
    let change_by = until.min(tokio::time::Instant::now() + node.request_wait());
    let held = (g.change_voters_held(held, target.clone(), change_by).await)
        .map_err(|e| membership_err(&e))?;
    // A leader that leaves hands leadership on before the last write below takes it off the app.
    let lead_by = until.min(tokio::time::Instant::now() + node.move_lead_on_wait());
    let leads_on =
        !target.contains(&node.config.node_id) && g.wait_stepped_down(lead_by).await.is_err();
    // Until the hold runs out, a removed leader that still leads commits nothing.
    let held = held.filter(|_| leads_on);
    info!(app = %app_id, held_ms = since.elapsed().as_millis() as u64, "replica move changed the voters");
    node.move_step("voted").await?;
    // Without steps, a move that only adds nodes has no last write.
    let end = async {
        match steps || !grows {
            true => node.sys_write(&finish).await.map(|_| true),
            false => Ok(false),
        }
    };
    // Beside the write, which has a longer limit of its own than what is left of the hold.
    let let_go = async {
        if leads_on {
            let _led = g.wait_stepped_down(until).await;
        }
        drop(held);
    };
    let (ended, ()) = tokio::join!(end, let_go);
    if !matches!(ended, Ok(true)) {
        // Tried again: this node may still be joining the group of the app's new organization.
        let now = crate::node::retry_within(LAST_HAND_OVER_WITHIN, LAST_HAND_OVER_PAUSE, || {
            node.app_caught_up(&app_id, None)
        });
        let now = match (now.await, &ended) {
            (Err(_), Err(e)) => return Err(e.clone()),
            (now, _) => now?,
        };
        // The voters are the target already, whoever leads them now: only the record is written.
        if carried_away(&now, &app) {
            record_moved(&node, &now, &target, &proof).await?;
        // Refused the second time where the first one's answer was lost: the record tells.
        } else if now.group != app.group || !recorded(&now, &target) {
            return Err(ended
                .err()
                .unwrap_or_else(|| crate::node::rejected(crate::system::MOVE_REPLACED)));
        }
    }
    // The group's leader takes them out later otherwise (`Node::take_out_dropped`).
    if target.contains(&node.config.node_id) {
        if let Err(e) = take_out_others().await {
            tracing::debug!(app = %app_id, error = %e, "the nodes the app left stay learners for now");
        }
    }
    answer(false)
}

#[derive(Deserialize)]
pub(super) struct PoolsBody {
    pools: std::collections::BTreeMap<String, crate::system::PoolConfig>,
    #[serde(default, rename = "operatorProof")]
    operator_proof: Option<OperatorProofBody>,
}

/// Set the compute pools: the operator's decision, signed (`cluster / __set_pools / { pools }`).
async fn ops_pools_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<PoolsBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    node.require_current_release("node pools").await?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__set_pools",
        &json!({ "pools": b.pools }),
        b.operator_proof,
    )?;
    let _ok = node
        .sys_write(&SystemCmd::SetPools {
            pools: b.pools,
            proof,
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
pub(super) struct PricesBody {
    table: crate::system::PriceTable,
    #[serde(default, rename = "operatorProof")]
    operator_proof: Option<OperatorProofBody>,
}

/// Set the price table: the operator's decision, signed (`cluster / __set_price_table / { table }`).
async fn ops_prices_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<PricesBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    node.require_current_release("a price table").await?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__set_price_table",
        &json!({ "table": b.table }),
        b.operator_proof,
    )?;
    let _ok = node
        .sys_write(&SystemCmd::SetPriceTable {
            table: b.table,
            proof,
        })
        .await?;
    Ok(Json(json!({})))
}

/// The price table, or `{}` until one is set.
async fn ops_prices_get(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult {
    operator(&node, &headers)?;
    Ok(Json(json!(node
        .sys(|s| *s.fleet.price_table)
        .map_or_else(PriceTableView::default, PriceTableView::of))))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct JointSettingBody {
    allowed: bool,
    #[serde(default, rename = "operatorProof")]
    operator_proof: Option<OperatorProofBody>,
}

/// Turn the making of joint accounts on or off: the operator's decision, signed (`cluster /
/// __set_joint_accounts / { allowed }`).
async fn ops_joint_accounts_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<JointSettingBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    // Before the operator is asked to sign, so a refused write is never signed.
    node.require_features(&[crate::system::cluster_version::Feature::JointAccounts])
        .await?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__set_joint_accounts",
        &json!({ "allowed": b.allowed }),
        b.operator_proof,
    )?;
    let _ok = node
        .sys_write(&SystemCmd::SetJointAccounts {
            allowed: b.allowed,
            proof,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Whether joint accounts may be made.
async fn ops_joint_accounts_get(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult {
    operator(&node, &headers)?;
    // An operator reads back what it just set, through any node.
    let _caught_up = node.sys_fresh().await;
    Ok(Json(json!(JointSetting {
        allowed: node.sys(SystemState::joint_accounts_allowed),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct AppNamesBody {
    /// Every name, to the package whose site it is.
    names: BTreeMap<String, String>,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// Set every name packages are served at under the apps domain, `{name}.{apps_domain}`; a
/// name left out is gone. Signed by the operator over `cluster / __app_names / { names }`.
///
/// Spec: [Named hosts](https://calimero-network.github.io/core/protocol/packages/#named-hosts)
async fn ops_app_names_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(b): Json<AppNamesBody>,
) -> ApiResult<Json<AppNames>> {
    operator(&node, &headers)?;
    if node.config.apps_domain.is_none() {
        return Err(ApiError::bad_request(
            "NOT_SERVING",
            "this cluster serves no frontends (merod --apps-domain)",
        ));
    }
    // Before the operator is asked to sign, so a refused write is never signed.
    node.require_features(&[crate::system::cluster_version::Feature::AppNames])
        .await?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__app_names",
        &json!({ "names": b.names }),
        b.operator_proof,
    )?;
    let names = b.names;
    let _ok = node
        .sys_write(&SystemCmd::SetAppNames {
            names: names.clone(),
            proof,
        })
        .await?;
    Ok(Json(AppNames { names }))
}

/// The names packages are served at under the apps domain.
async fn ops_app_names_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
) -> ApiResult<Json<AppNames>> {
    operator(&node, &headers)?;
    // An operator reads back what it just set, through any node.
    let _caught_up = node.sys_fresh().await;
    Ok(Json(AppNames {
        names: node.sys(|s| s.packages.app_names.clone().into_inner()),
    }))
}

/// The pools and the runs each takes at once.
async fn ops_pools_get(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult {
    operator(&node, &headers)?;
    // An operator reads back what it just set, through any node.
    let _caught_up = node.sys_fresh().await;
    Ok(Json(json!(node.sys(|s| OpsPools {
        pools: s.fleet.pools.clone(),
        capacity: s
            .fleet
            .pools
            .keys()
            .map(|p| (p.clone(), s.pool_capacity(p) as u64))
            .collect(),
    }))))
}

async fn ops_quotas_get(State(node): State<Arc<Node>>, headers: HeaderMap) -> ApiResult {
    operator(&node, &headers)?;
    // An operator reads back what it just set, through any node.
    let _caught_up = node.sys_fresh().await;
    let (quotas, orgs) = node.sys(|s| (s.fleet.quotas.clone(), s.fleet.org_quotas.clone()));
    let mut shown = quotas.to_api_json();
    shown["orgs"] = serde_json::to_value(orgs).unwrap_or_default();
    Ok(Json(shown))
}

/// `POST /ops/quotas` with `org`: change the limits named for one payer; a field set to `null`
/// goes back to the cluster's. Signed (`cluster / __set_org_quotas / { payer, quotas }`).
async fn ops_org_quotas_set(
    node: &Node,
    payer: &str,
    changes: serde_json::Map<String, Value>,
    given: Option<OperatorProofBody>,
) -> ApiResult {
    node.require_current_release("org quotas").await?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let mut merged = serde_json::to_value(
        node.sys(|s| s.fleet.org_quotas.get(payer).cloned())
            .unwrap_or_default(),
    )
    .map_err(|e| ApiError::internal(&e.to_string()))?;
    let limits = merged
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("quotas are not an object"))?;
    for (k, v) in changes {
        if ![
            "maxConcurrentRuns",
            "computeFuel",
            "maxFileBytes",
            "maxOrgs",
            "uncompressedBackups",
        ]
        .contains(&k.as_str())
        {
            return Err(ApiError::bad_request(
                "UNKNOWN_QUOTA",
                &format!("no org quota named {k}"),
            ));
        }
        if v.is_null() {
            let _gone = limits.remove(&k);
        } else {
            let _prev = limits.insert(k, v);
        }
    }
    let quotas: crate::system::OrgQuotas = serde_json::from_value(merged)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    let proof = operator_proof(
        node,
        "cluster",
        "__set_org_quotas",
        &json!({ "payer": payer, "quotas": quotas }),
        given,
    )?;
    let _ok = node
        .sys_write(&SystemCmd::SetOrgQuotas {
            payer: payer.to_owned(),
            quotas,
            proof,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Change the limits the body names; the others stay as they are. A key that
/// names no limit is refused (a typo would otherwise change nothing silently).
async fn ops_quotas_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(mut changes): Json<serde_json::Map<String, Value>>,
) -> ApiResult {
    operator(&node, &headers)?;
    let given: Option<OperatorProofBody> = changes
        .remove("operatorProof")
        .map(serde_json::from_value)
        .transpose()
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    // `orgs` is what GET answers; a read-modify-write of that answer leaves the overrides alone.
    let _read_only = changes.remove("orgs");
    if let Some(org) = changes.remove("org") {
        let payer = org
            .as_str()
            .filter(|p| !p.is_empty())
            .ok_or_else(|| ApiError::bad_request("BAD_REQUEST", "org is a payer id"))?
            .to_owned();
        return ops_org_quotas_set(&node, &payer, changes, given).await;
    }
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let mut merged = node.sys(|s| s.fleet.quotas.to_api_json());
    let limits = merged
        .as_object_mut()
        .ok_or_else(|| ApiError::internal("quotas are not an object"))?;
    for (k, v) in changes {
        if !limits.contains_key(&k) {
            return Err(ApiError::bad_request(
                "UNKNOWN_QUOTA",
                &format!("no quota named {k}"),
            ));
        }
        let _prev = limits.insert(k, v);
    }
    let quotas: crate::system::Quotas = serde_json::from_value(merged)
        .map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))?;
    quotas
        .check_byte_caps()
        .and_then(|()| quotas.check_connection_caps())
        .and_then(|()| quotas.check_backup_limits())
        .map_err(|why| ApiError::bad_request("BAD_REQUEST", &why))?;
    // A fuel cap is written only once every node runs a release that knows it: an
    // older node drops the field, and its snapshots would bring the cap back to 0.
    // Judged before the operator is asked to sign, so a refused write is never signed.
    if quotas.max_fuel_per_developer_per_day != 0 {
        node.require_current_release("a fuel cap").await?;
    }
    // An earlier release drops the byte caps, and would enforce today's.
    if !quotas.byte_caps_are_default() {
        node.require_current_release("byte caps").await?;
    }
    // An earlier release drops these too, and could not check the operator's signature over them.
    if !quotas.connection_caps_are_default() {
        node.require_current_release("connection caps").await?;
    }
    if !quotas.backup_limits_are_default() {
        node.require_current_release("backup limits").await?;
    }
    // Signed over the whole merged limits (`cluster / __set_quotas /
    // { quotas }`, 428 first), so a change made in between is not signed
    // over by mistake: the retry merges again and must match.
    let proof = operator_proof(
        &node,
        "cluster",
        "__set_quotas",
        &json!({ "quotas": quotas }),
        given,
    )?;
    let _ok = node
        .sys_write(&SystemCmd::SetQuotas { quotas, proof })
        .await?;
    Ok(Json(json!({})))
}

/// `PUT /ops/deployments/{id}/instance-cap`: the cap, whole; a bound left out is none.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct InstanceCapBody {
    #[serde(default)]
    total: Option<u32>,
    #[serde(default)]
    per_minute: Option<u32>,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// A deployment's instance cap (`{}`: none), the instances counted against it (those made
/// from it, with the places installs underway hold), and those made in the current minute.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct InstanceCapView {
    deployment: String,
    cap: crate::system::InstanceCap,
    instances: u64,
    made_this_minute: u64,
}

fn instance_cap_view(node: &Node, deployment: &str) -> Result<InstanceCapView, ApiError> {
    let at = now_secs();
    node.sys(|s| {
        s.deployments
            .records
            .contains_key(deployment)
            .then(|| InstanceCapView {
                deployment: deployment.to_owned(),
                cap: s
                    .deployments
                    .instance_caps
                    .get(deployment)
                    .cloned()
                    .unwrap_or_default(),
                instances: s.instances_from(deployment, at),
                made_this_minute: u64::from(s.admitted_in_minute(deployment, at)),
            })
    })
    .ok_or_else(|| ApiError::not_found("no such deployment"))
}

/// `GET /ops/deployments/{id}/instance-cap`: on fresh state.
async fn ops_instance_cap_get(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> ApiResult {
    operator(&node, &headers)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    Ok(Json(json!(instance_cap_view(&node, &id)?)))
}

/// `PUT /ops/deployments/{id}/instance-cap`: set the cap, signed over `cluster / __set_instance_cap /
/// { deployment, cap }`, judged against the cluster version before the operator signs.
async fn ops_instance_cap_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    Json(b): Json<InstanceCapBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    let cap = crate::system::InstanceCap {
        total: b.total,
        per_minute: b.per_minute,
    };
    let cmd = |proof| SystemCmd::SetInstanceCap {
        deployment: id.clone(),
        cap: cap.clone(),
        proof,
    };
    node.require_features(&cmd(Value::Null).features()).await?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let _exists = instance_cap_view(&node, &id)?;
    let proof = operator_proof(
        &node,
        "cluster",
        "__set_instance_cap",
        &crate::system::instance_cap_args(&id, &cap),
        b.operator_proof,
    )?;
    let _ok = node.sys_write(&cmd(proof)).await?;
    Ok(Json(json!(instance_cap_view(&node, &id)?)))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct BackupQuery {
    /// Every group this node holds, leader or not (`Node::backup_states`).
    #[serde(default)]
    all: bool,
}

async fn ops_backup(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<BackupQuery>,
) -> ApiResult {
    operator(&node, &headers)?;
    // In a task of its own: a caller that disconnects, or waits no longer, does not end it.
    let (report, files_waiting) = tokio::spawn(async move {
        let Ok(_asked) = node.backup_asked.try_lock() else {
            return Err(ApiError::new(
                409,
                "BACKUP_IN_PROGRESS",
                "a backup asked of this node still runs; ask again once it ends",
            ));
        };
        let opens = |r: crate::backup::BackupReport| match r.unreadable.join(", ") {
            s if s.is_empty() => Ok(r),
            s => Err(eyre::eyre!("the backup of {s} does not open")),
        };
        let done = node.backup_states(q.all).await.and_then(opens);
        let done = done.map(|report| (report, node.backup_files.counts().0));
        done.map_err(|e| {
            tracing::warn!(error = %e, "a backup the operator asked for failed");
            // The whole chain: the group it failed on and why.
            ApiError::internal(&format!("{e:#}"))
        })
    })
    .await
    .map_err(|e| ApiError::internal(&e.to_string()))??;
    Ok(Json(json!(BackupWritten {
        written: report.written as u64,
        backed_up: report.backed_up,
        skipped: report.skipped,
        behind: report.behind,
        files_waiting,
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OperatorSecretBody {
    value: String,
    packages: BTreeSet<String>,
    signers: BTreeSet<String>,
    hosts: BTreeSet<String>,
    /// The monthly ceiling per grantee; none: no ceiling, as before.
    #[serde(default)]
    limits: crate::system::SecretLimits,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
    #[serde(default)]
    version: Option<u64>,
}

/// A change of the operator's secrets that names nothing else in its body: none at first, then
/// the operator's proof and the `version` its `428` named.
#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct OperatorSecretChange {
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
    #[serde(default)]
    version: Option<u64>,
}

/// The operator's secrets, by name: fingerprints and scopes, never a value.
async fn ops_secrets(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<OperatorSecretList>> {
    operator(&node, &headers)?;
    let (limit, after) = (q.limit()?, q.after()?);
    let _caught_up = node.sys_fresh().await;
    let (items, next) = node.sys(|s| {
        report::page_of(
            s.deployments
                .operator_secrets
                .iter()
                .map(|(name, secret)| crate::system::OperatorSecretView::of(name, secret)),
            after.as_deref(),
            limit,
            |v: &crate::system::OperatorSecretView| v.name.clone(),
        )
    });
    Ok(Json(OperatorSecretList { items, next }))
}

/// One of the operator's secrets: its fingerprint and scope, never its value.
async fn ops_secret(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(name): Path<String>,
) -> ApiResult<Json<crate::system::OperatorSecretView>> {
    operator(&node, &headers)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    node.sys(|s| {
        s.deployments
            .operator_secrets
            .get(&name)
            .map(|o| crate::system::OperatorSecretView::of(&name, o))
    })
    .map(Json)
    .ok_or_else(|| crate::node::rejected(crate::system::NO_OPERATOR_SECRET))
}

/// Set the operator's secret `name` for the instances it grants, signed over
/// [`crate::system::operator_secret_statement`] (never the value), each judged before the
/// signature is asked for.
async fn ops_secret_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Json(body): Json<OperatorSecretBody>,
) -> ApiResult {
    operator(&node, &headers)?;
    let value = crate::component::SecretValue(body.value);
    check_secret(&name, &value)?;
    crate::system::check_operator_secret(&name, &value, &body.packages, &body.signers, &body.hosts)
        .map_err(crate::node::rejected)?;
    body.limits.check().map_err(crate::node::rejected)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    node.sys(|s| s.operator_secret_room(&name))
        .map_err(crate::node::rejected)?;
    let at = command_time(&node);
    let signed = OperatorSecretChange {
        operator_proof: body.operator_proof,
        version: body.version,
    };
    operator_secret_change(&node, signed, |version, proof| {
        SystemCmd::SetOperatorSecret {
            name: name.clone(),
            value: value.clone(),
            packages: body.packages.clone(),
            signers: body.signers.clone(),
            hosts: body.hosts.clone(),
            limits: body.limits.clone(),
            at,
            version,
            proof,
        }
    })
    .await
}

/// Remove the operator's secret `name`: its instances fall back to this node's operator
/// values.
async fn ops_secret_clear(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    body: axum::body::Bytes,
) -> ApiResult {
    operator(&node, &headers)?;
    let signed = ops_proof_body(&body)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    if !node.sys(|s| s.deployments.operator_secrets.contains_key(&name)) {
        return Err(crate::node::rejected(crate::system::NO_OPERATOR_SECRET));
    }
    operator_secret_change(&node, signed, |version, proof| {
        SystemCmd::ClearOperatorSecret {
            name: name.clone(),
            version,
            proof,
        }
    })
    .await
}

/// The instances, organizations and deployments the operator's secret `name` is granted to.
async fn ops_secret_grants(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<OperatorSecretGrants>> {
    operator(&node, &headers)?;
    let (limit, after) = (q.limit()?, q.after()?);
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let grants: BTreeSet<String> = node
        .sys(|s| {
            s.deployments
                .operator_secrets
                .get(&name)
                .map(|o| o.grants.iter().cloned().map(String::from).collect())
        })
        .ok_or_else(|| crate::node::rejected(crate::system::NO_OPERATOR_SECRET))?;
    let (items, next) = report::page_of(grants, after.as_deref(), limit, String::clone);
    Ok(Json(OperatorSecretGrants { items, next }))
}

/// What each grantee of the operator's secret `name`, and every run that carried it in all
/// (`total`), spent with it this UTC month, as the
/// system log holds it (each node logs its runs' every `secret_use::FLUSH_EVERY`), beside the
/// secret's limits.
///
/// Spec: [The operator's ceiling](https://calimero-network.github.io/core/protocol/secrets/#the-operators-ceiling)
async fn ops_secret_usage(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(name): Path<String>,
    Query(q): Query<PageQuery>,
) -> ApiResult<Json<OperatorSecretUsage>> {
    operator(&node, &headers)?;
    let (limit, after) = (q.limit()?, q.after()?);
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let month = crate::system::utc_month(now_secs());
    let (limits, total, grantees) = node
        .sys(|s| {
            let o = s.deployments.operator_secrets.get(&name)?;
            let spent = |grantee: Option<&_>| {
                let used = s.secret_use(&name, grantee, month);
                GranteeUsage {
                    requests: used.requests,
                    units: used.units,
                }
            };
            // Under `perOrg`, the organizations it reached through another grant too.
            let reached = s.deployments.operator_secret_use.get(&name);
            let reached: Vec<crate::system::Grantee> = reached
                .into_iter()
                .flatten()
                .filter(|(_, used)| used.month == month)
                .filter_map(|(row, _)| crate::system::Grantee::try_from(row.clone()).ok())
                .collect();
            let grantees: Vec<GranteeUsageItem> = o
                .grants
                .iter()
                .chain(&reached)
                .map(|g| (String::from(g.clone()), spent(Some(g))))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .map(|(grantee, usage)| GranteeUsageItem { grantee, usage })
                .collect();
            Some((o.limits.clone(), spent(None), grantees))
        })
        .ok_or_else(|| crate::node::rejected(crate::system::NO_OPERATOR_SECRET))?;
    let (items, next) = report::page_of(grantees, after.as_deref(), limit, |g| g.grantee.clone());
    Ok(Json(OperatorSecretUsage {
        month,
        limits,
        total,
        items,
        next,
    }))
}

/// Grant the operator's secret `name` to `grantee` (`app:<id>`, `org:<id>`, which need not
/// exist yet, or `deployment:<id>`, which must); one it holds is answered as it stands.
async fn ops_secret_grant(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((name, grantee)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> ApiResult {
    change_grant(&node, &headers, (name, grantee), &body, true).await
}

/// Revoke `grantee`'s grant of the operator's secret `name`; one it does not hold is answered
/// as it stands.
async fn ops_secret_revoke(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path((name, grantee)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> ApiResult {
    change_grant(&node, &headers, (name, grantee), &body, false).await
}

async fn change_grant(
    node: &Node,
    headers: &HeaderMap,
    (name, grantee): (String, String),
    body: &[u8],
    grant: bool,
) -> ApiResult {
    operator(node, headers)?;
    let signed = ops_proof_body(body)?;
    let grantee = crate::system::Grantee::try_from(grantee)
        .ok()
        .filter(crate::system::Grantee::is_well_formed)
        .ok_or_else(|| crate::node::rejected(crate::system::BAD_GRANTEE))?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    node.sys(|s| s.operator_grant_room(&name, &grantee, grant))
        .map_err(crate::node::rejected)?;
    operator_secret_change(node, signed, |version, proof| {
        let (name, grantee) = (name.clone(), grantee.clone());
        if grant {
            SystemCmd::GrantOperatorSecret {
                name,
                grantee,
                version,
                proof,
            }
        } else {
            SystemCmd::RevokeOperatorSecret {
                name,
                grantee,
                version,
                proof,
            }
        }
    })
    .await
}

/// Propose the change of the operator's secrets `change` makes for the next version, signed
/// by the operator over its statement (a `428` names the version). A proof for another version
/// is refused `409 OPERATOR_SECRET_VERSION` before its signature is judged.
async fn operator_secret_change(
    node: &Node,
    signed: OperatorSecretChange,
    change: impl Fn(u64, Value) -> SystemCmd,
) -> ApiResult {
    let next = node.sys(|s| *s.deployments.operator_secrets_version + 1);
    let version = match (&signed.operator_proof, signed.version) {
        (None, _) => next,
        (Some(_), None) => {
            return Err(ApiError::bad_request(
                "BAD_REQUEST",
                "a signed change names the `version` its 428 named",
            ))
        }
        (Some(_), Some(v)) if v != next => {
            return Err(crate::node::rejected(
                crate::system::OPERATOR_SECRET_VERSION,
            ))
        }
        (Some(_), Some(v)) => v,
    };
    // SAFETY: every caller builds one of the changes the statement names.
    let (method, args) = crate::system::operator_secret_statement(&change(version, Value::Null))
        .expect("an operator secret change");
    let proof = operator_proof(node, "cluster", method, &args, signed.operator_proof)?;
    Ok(Json(node.sys_write(&change(version, proof)).await?))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route("/ops/status", get(ops_status))
        .route("/ops/cluster", get(ops_cluster))
        .route("/ops/metrics", get(ops_metrics))
        .route("/ops/placement", get(ops_placement))
        .route("/ops/apps", get(ops_apps))
        .route("/ops/orgs", get(ops_orgs))
        .route("/ops/groups", get(ops_groups))
        .route("/ops/nodes", post(ops_register_node))
        .route("/ops/nodes/{id}", delete(ops_remove_node))
        .route("/ops/nodes/{id}/drain", post(ops_drain_node))
        .route(
            "/ops/job-nodes/{id}/attestation",
            get(ops_job_node_attestation),
        )
        .route("/ops/apps/{app}/replicas", post(ops_set_replicas))
        .route(
            "/ops/apps/{app}/digest-difference",
            post(ops_digest_difference),
        )
        .route("/ops/differences", get(ops_differences))
        .route("/ops/backup", post(ops_backup))
        .route("/ops/quotas", get(ops_quotas_get).post(ops_quotas_set))
        .route("/ops/pools", get(ops_pools_get).post(ops_pools_set))
        .route(
            "/ops/deployments/{id}/instance-cap",
            get(ops_instance_cap_get).put(ops_instance_cap_set),
        )
        .route("/ops/prices", get(ops_prices_get).post(ops_prices_set))
        .route(
            "/ops/joint-accounts",
            get(ops_joint_accounts_get).post(ops_joint_accounts_set),
        )
        .route(
            "/ops/app-names",
            get(ops_app_names_get).put(ops_app_names_set),
        )
        .route("/ops/secrets", get(ops_secrets))
        .route(
            "/ops/secrets/{name}",
            get(ops_secret).put(ops_secret_set).delete(ops_secret_clear),
        )
        .route("/ops/secrets/{name}/grants", get(ops_secret_grants))
        .route("/ops/secrets/{name}/usage", get(ops_secret_usage))
        .route(
            "/ops/secrets/{name}/grants/{grantee}",
            put(ops_secret_grant).delete(ops_secret_revoke),
        )
}

/// `GET /ops/cluster`: the cluster's name and identity key, which a job node is started with.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ClusterIdentity {
    cluster: String,
    identity: String,
}

/// `GET /ops/job-nodes/{id}/attestation`: the leader's check of a job node.
#[derive(Debug, Serialize, Deserialize)]
#[serde(untagged)]
pub(super) enum JobNodeVerdict {
    /// `admitted`, with the release it attested.
    Admitted {
        state: String,
        node: u64,
        release: String,
    },
    /// `refused` or `unreachable`, and why.
    NotAdmitted {
        state: String,
        node: u64,
        reason: String,
    },
}

/// `GET /ops/status`: this node's view of the cluster: its system group, governance, the app
/// groups it hosts (a page, by app id), the registered nodes, counts, its rollback counter (`null`: unprotected)
/// and its outbound service (absent on a node of an earlier release), its backups (absent
/// without `--backup-dir` too), and when the cluster was last founded again (absent: never).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpsStatus {
    node: u64,
    /// Why this node cannot found its cluster yet; left out once it is founded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    founding_error: Option<String>,
    system: calimero_log::Status,
    governance: crate::system::Governance,
    items: Vec<HostedGroup>,
    #[serde(default)]
    next: Option<String>,
    nodes: Vec<crate::types::NodeRecord>,
    apps: u64,
    accounts: u64,
    rollback: Option<crate::rollback::Status>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    outbound: Option<OutboundStatus>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backups: Option<BackupsStatus>,
    #[serde(
        rename = "foundedAgain",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    founded_again: Option<crate::system::FoundedAgain>,
}

/// This node's `--backup-dir` as its last backup pass found it (`null` before the first).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BackupsStatus {
    checked_at: Option<u64>,
    key_copy: Option<crate::backup::KeyCopy>,
    groups: u64,
    good: u64,
    /// Whether apps are backed up in pieces, not as whole states.
    #[serde(default)]
    pieces: bool,
    /// Why not, or why the pieces are not known to be taken away.
    #[serde(default)]
    pieces_fault: Option<String>,
}

impl BackupsStatus {
    fn of(c: &crate::backup::Checked) -> Self {
        let (groups, good) = c.counts();
        Self {
            checked_at: Some(c.at),
            key_copy: Some(c.key_copy.clone()),
            groups: groups as u64,
            good: good as u64,
            pieces: false,
            pieces_fault: None,
        }
    }
}

/// This node's outbound HTTPS service (`[outbound]`): on or off and how many hosts it allows,
/// never which hosts or any secret.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OutboundStatus {
    enabled: bool,
    any_host: bool,
    hosts: u64,
}

/// An app group this node hosts, and its status here.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct HostedGroup {
    app: String,
    status: calimero_log::Status,
    /// Its newest backup, while this node backs it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup: Option<crate::backup::GroupBackup>,
}

/// `GET /ops/differences`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpsDifferences {
    node: u64,
    fresh: bool,
    /// Whether the cluster version records differences in the log.
    recorded: bool,
    items: Vec<OpenDifference>,
    not_compared: Vec<AppNotCompared>,
}

/// The differences between the replicas of one app group that wait for the operator.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OpenDifference {
    app: String,
    group: u64,
    /// Whether the app runs on this group now.
    current: bool,
    /// Whether they are in root's log; else only the node that answers has them.
    logged: bool,
    /// More were found than are shown.
    full: bool,
    /// Who found more, once root's log has it.
    #[serde(rename = "fullBy")]
    full_by: Vec<DifferenceReport>,
    /// What a decision on all of it names.
    seen: String,
    sightings: Vec<DifferenceSighting>,
}

/// One index an app's replicas had different states at.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DifferenceSighting {
    index: u64,
    /// What a decision on it names.
    seen: String,
    /// The largest first.
    sides: Vec<DifferenceSide>,
    reported: Vec<DifferenceReport>,
    /// The nodes whose own digest there is as the reports say; none: only the word of the nodes in
    /// `reported`.
    confirmed: std::collections::BTreeSet<u64>,
}

/// The nodes that had the same state digest (hex).
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DifferenceSide {
    digest: String,
    nodes: std::collections::BTreeSet<u64>,
}

/// The node that reported a sighting, and when.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DifferenceReport {
    node: u64,
    at: String,
}

/// An app the answering node leads and has not compared with each of its voters.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct AppNotCompared {
    app: String,
    group: u64,
    since: String,
    missing: Vec<MissingVoter>,
}

#[derive(Debug, Serialize, Deserialize)]
pub(super) struct MissingVoter {
    node: u64,
    why: crate::node::difference::Missing,
}

fn reports(of: &std::collections::BTreeMap<u64, u64>) -> Vec<DifferenceReport> {
    let report = |(node, at): (&u64, &u64)| DifferenceReport {
        node: *node,
        at: crate::system::rfc3339(at / 1000),
    };
    of.iter().map(report).collect()
}

impl DifferenceSighting {
    fn of(app: &str, group: u64, of: &crate::system::Sighting) -> Self {
        let side = |(digest, nodes): (&String, &std::collections::BTreeSet<u64>)| DifferenceSide {
            digest: digest.clone(),
            nodes: nodes.clone(),
        };
        let mut sides: Vec<_> = of.sides.iter().map(side).collect();
        sides.sort_by_key(|s| std::cmp::Reverse(s.nodes.len()));
        Self {
            index: of.index,
            seen: of.seen(app, group),
            sides,
            reported: reports(&of.reported),
            confirmed: of.confirmed.clone(),
        }
    }
}

/// `POST /ops/apps/{app}/digest-difference`: a sighting and the digest of its side the operator
/// takes for right, or neither where no replica was right.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct DifferenceBody {
    group: u64,
    #[serde(default)]
    index: Option<u64>,
    seen: String,
    #[serde(default)]
    right: Option<String>,
    #[serde(default)]
    operator_proof: Option<OperatorProofBody>,
}

/// What a decision on a difference recorded, and what it leaves to the operator.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct DifferenceDecided {
    app: String,
    group: u64,
    index: Option<u64>,
    right: Option<String>,
    /// The replicas of the app whose state was another than the right one there.
    replace: std::collections::BTreeSet<u64>,
    /// Always `false`: the operator's word is no proof of a state.
    proven: bool,
    next: String,
}

/// `GET /ops/placement`: where every app's replicas are, and each node's zone, role, attested
/// release and app count; ids and counts only.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Placement {
    fresh: bool,
    apps: Vec<PlacedApp>,
    nodes: Vec<PlacedNode>,
    cluster_version: Option<String>,
}

/// An app's group and replica nodes.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PlacedApp {
    app: String,
    group: u64,
    replicas: Vec<u64>,
    /// A move of it began and has not ended: one cut short goes on when it is sent again.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    moving: bool,
}

/// A node's zone, role, attested release (`null`: unknown) and how many apps it holds.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct PlacedNode {
    id: u64,
    zone: String,
    role: NodeRole,
    release: Option<String>,
    apps: u64,
    /// It is on its way out: nothing new is placed on it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    draining: bool,
}

/// `GET /ops/apps`: a page of what every app runs, for the operator.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OpsApps {
    fresh: bool,
    governance: crate::system::Governance,
    items: Vec<Value>,
    next: Option<String>,
}

/// `GET /ops/orgs`: a page of organizations and the releases approved to hold their apps.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OpsOrgs {
    fresh: bool,
    governance: crate::system::Governance,
    items: Vec<OrgApprovals>,
    next: Option<String>,
}

/// What `GET /ops/groups` answers: a page of the control-plane groups node `node` hosts.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OpsGroups {
    node: u64,
    items: Vec<ControlGroup>,
    next: Option<String>,
}

/// One control-plane group as this node sees it.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ControlGroup {
    /// `root`, `tenant` or `session`.
    family: String,
    /// The organization of a tenant group, the shard of a session group, empty for root.
    key: String,
    group: u64,
    /// This node's part in it: `leader`, `voter`, `learner` or `none` (leaving it).
    role: String,
    leader: Option<u64>,
    term: u64,
    last_log: Option<u64>,
    applied: u64,
    /// Entries in this node's log it has not applied yet.
    lag: u64,
    voters: Vec<u64>,
    learners: Vec<u64>,
    /// The bytes of its state's rows here (`None`: not counted yet).
    state_bytes: Option<u64>,
    /// Its Raft core here stopped (it restarts from the disk).
    stopped: bool,
    /// Its newest backup, while this node backs it up.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    backup: Option<crate::backup::GroupBackup>,
}

/// An organization and the releases approved to hold its apps (`null`: unrestricted).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OrgApprovals {
    org: String,
    approved_releases: Option<Vec<String>>,
}

/// What `DELETE /ops/nodes/{id}` answers: the system group's status after.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct NodeRemoved {
    status: calimero_log::Status,
}

/// What `POST /ops/apps/{app}/replicas` answers: the app group's status after, and whether the
/// set was already the one asked for.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct ReplicasSet {
    status: calimero_log::Status,
    unchanged: bool,
}

/// `GET /ops/joint-accounts`: whether the operator turned joint accounts on.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct JointSetting {
    allowed: bool,
}

/// `GET /ops/prices`: the price table, every field absent until one is set.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct PriceTableView {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    version: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fuel_per_vcpu_second: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    vcpu_second: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gib_second: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    connector_gib: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage_gib_month: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    egress_gib: Option<u64>,
}

impl PriceTableView {
    fn of(t: crate::system::PriceTable) -> Self {
        Self {
            version: Some(t.version),
            fuel_per_vcpu_second: Some(t.fuel_per_vcpu_second),
            vcpu_second: Some(t.vcpu_second),
            gib_second: Some(t.gib_second),
            connector_gib: Some(t.connector_gib),
            storage_gib_month: Some(t.storage_gib_month),
            egress_gib: Some(t.egress_gib),
        }
    }
}

/// `GET /ops/secrets`: a page of the operator's secrets by name, never a value.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OperatorSecretList {
    items: Vec<crate::system::OperatorSecretView>,
    next: Option<String>,
}

/// `GET /ops/secrets/{name}/grants`: whom it is granted to.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OperatorSecretGrants {
    items: Vec<String>,
    next: Option<String>,
}

/// `GET /ops/secrets/{name}/usage`: what each grantee spent this month, and the limits.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct OperatorSecretUsage {
    /// The UTC month, `yyyymm`.
    month: u32,
    limits: crate::system::SecretLimits,
    /// What every run that carried the secret spent, whatever grant reached it.
    total: GranteeUsage,
    items: Vec<GranteeUsageItem>,
    next: Option<String>,
}

/// One grantee of [`OperatorSecretUsage`] and what it spent.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct GranteeUsageItem {
    grantee: String,
    #[serde(flatten)]
    usage: GranteeUsage,
}

/// What one grantee spent with an operator's secret in a month.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GranteeUsage {
    requests: u64,
    units: BTreeMap<String, u64>,
}

/// `GET /ops/pools`: the pools, and the runs each takes at once.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct OpsPools {
    pools: BTreeMap<String, crate::system::PoolConfig>,
    capacity: BTreeMap<String, u64>,
}

/// What `POST /ops/backup` answers: how many backups were written, and which groups it
/// backed up, skipped (the node stopped holding them meanwhile, holds nothing of them yet, or
/// left them to their leader, which answered while this node's copy was behind) and backed up
/// though no leader confirmed them as current ([`crate::backup::BackupReport`]).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct BackupWritten {
    written: u64,
    /// The three below are left out when empty, as a node before 1.0.0-rc.43 leaves them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    backed_up: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    skipped: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    behind: Vec<crate::backup::BehindGroup>,
    /// How many pieces of files the backups on this node still wait for: the pass of each minute
    /// copies them. Left out while that is not known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    files_waiting: Option<u64>,
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use super::{few_may_stay, right_side_votes, settled_voters};

    #[test]
    fn an_app_stays_on_few_nodes_only_where_exactly_those_vote_and_no_restore_runs() {
        let (one, two) = (BTreeSet::from([1]), BTreeSet::from([1, 2]));
        assert!(few_may_stay(Some(&one), &one, false));
        assert!(!few_may_stay(Some(&one), &one, true), "a restore's seed");
        assert!(!few_may_stay(Some(&two), &one, false), "another votes");
        assert!(!few_may_stay(Some(&one), &two, false), "one does not vote");
        assert!(!few_may_stay(None, &one, false), "nobody confirmed");
    }

    #[test]
    fn a_groups_voters_are_settled_with_a_learner_but_not_while_they_change() {
        let of = |members: &[(u64, bool)]| settled_voters(&members.iter().copied().collect());
        let both = Some(BTreeSet::from([2, 3]));
        assert_eq!(of(&[(2, true), (3, true)]), both);
        assert_eq!(of(&[(2, true), (3, true), (4, false)]), both);
        assert_eq!(of(&[(1, false), (2, false), (3, false)]), None);
    }

    #[test]
    fn a_side_is_refused_for_its_voters_only_once_they_are_known() {
        let (side, others) = (BTreeSet::from([1, 2]), BTreeSet::from([3]));
        assert!(right_side_votes(Some(&BTreeSet::from([2, 3])), &side).is_ok());
        let left = right_side_votes(Some(&others), &side).unwrap_err();
        assert_eq!((left.status, left.code.as_str()), (409, "RIGHT_SIDE_LEFT"));
        assert_eq!(right_side_votes(None, &side).unwrap_err().status, 503);
    }
}
