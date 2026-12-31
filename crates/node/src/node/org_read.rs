//! An organization's standings read from its tenant group's leader, for a node that holds no
//! copy of the organization.
//!
//! An organization's tenant group is meant to live only on its three voters and the nodes that run its apps
//! ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md)).
//! A request that reaches another node and needs some accounts' standing in the organization
//! (a governance command carries it to root, `Node::standing`) asks the group's leader instead:
//! `internal/org-read` names the organization and at most [`MAX_ORG_READ_ACCOUNTS`] accounts,
//! and the leader answers the organization as those accounts see it ([`Org::as_seen_by`]) once it
//! confirmed it leads, from a round begun after the request arrived (`Node::tenant_read_index`):
//! as fresh as `Node::org_fresh` is on a node that holds a copy.
//!
//! The asking node finds the leader without a round trip: root names the organization's tenant
//! group (`tenant_groups`) and its voters (`group_voters`, written by the group's leader), and
//! this node keeps the leader that last answered for each group ([`OrgLeaders`]). A voter that
//! does not lead answers `421 NOT_LEADER` naming the leader it knows, which is asked next.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, PoisonError};

use calimero_log::Group;
use serde::{Deserialize, Serialize};

use super::{Node, FORWARD_TIMEOUT};
use crate::error::ApiError;
use crate::system::SystemMachine;
use crate::types::Org;

/// The most accounts one `internal/org-read` names: a governance command judges its actor and
/// at most an offerer, so a few at a time.
pub const MAX_ORG_READ_ACCOUNTS: usize = 16;

/// The most nodes one read asks before it gives up: the leader this node last heard from, the
/// group's three voters and one leader a voter named.
pub const MAX_ORG_READ_TRIES: usize = 5;

/// Between two passes over an organization's voters while none answers as its leader, doubling
/// from the first to the last.
const LEADER_PAUSE: std::time::Duration = std::time::Duration::from_millis(50);
const MAX_LEADER_PAUSE: std::time::Duration = std::time::Duration::from_millis(400);

/// The body of `internal/org-read`.
#[derive(Debug, Serialize, Deserialize)]
pub struct OrgReadRequest {
    pub org: String,
    pub accounts: Vec<String>,
    /// An invite of the organization to answer as well, by its key (`proof::invite_key`):
    /// a sign-up with it is judged where the invite's uses and expiry are.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<String>,
    /// Answer the digest of the organization's member ids as well
    /// (`OrgReadAnswer::members_digest`): whether root's mirror holds every member the tenant
    /// does (`Node::unbind_if_spent`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub members: bool,
    /// Answer this app's record as well, when it is one of the organization's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// Answer whether this run upgraded `app` as well.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
}

/// The answer of `internal/org-read`: the organization as the accounts asked see it, at the
/// tenant group's read index `index`; `None` when the group holds no such organization.
#[derive(Debug, Serialize, Deserialize)]
pub struct OrgReadAnswer {
    pub index: u64,
    pub org: Option<Org>,
    /// The invite asked for, when the organization's group holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub invite: Option<crate::types::Invite>,
    /// The digest of the organization's member ids (`Org::members_digest`), when asked for
    /// (`OrgReadRequest::members`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub members_digest: Option<String>,
    /// The app asked for, when the organization's group holds it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<crate::types::AppRecord>,
    /// Whether the run asked for upgraded the app asked for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub upgraded: bool,
}

/// The node that last answered for each tenant group, asked first next time.
#[derive(Default)]
pub struct OrgLeaders {
    by_group: Mutex<HashMap<u64, u64>>,
    /// Reads a leader answered (`Node::remote_org_reads`).
    answered: AtomicU64,
    /// Client requests passed on to a node that holds the organization (`Node::relayed_requests`).
    relayed: AtomicU64,
    /// Fresh reads of an organization this node holds no copy of (`Node::fresh_without_copy`).
    fresh_without_copy: AtomicU64,
}

impl OrgLeaders {
    fn get(&self, group: u64) -> Option<u64> {
        self.by_group
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&group)
            .copied()
    }

    fn set(&self, group: u64, node: u64) {
        let _prev = self
            .by_group
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(group, node);
    }

    fn forget(&self, group: u64, node: u64) {
        let mut by = self.by_group.lock().unwrap_or_else(PoisonError::into_inner);
        if by.get(&group) == Some(&node) {
            let _gone = by.remove(&group);
        }
    }
}

/// Where tenant group `group` votes, as root records it: its voters (`group_voters`, written
/// by its leader), else, until its leader records them, its founding voters (`founding`), so a
/// request for an organization made a moment ago finds a node that holds it.
fn voters_of(s: &crate::system::SystemState, group: u64) -> Option<Vec<u64>> {
    s.group_voters
        .get(&group)
        .or_else(|| s.founding.get(&group))
        .cloned()
}

/// The order a read asks nodes in: the last leader, then the voters, each once, never this node.
fn ask_order(last: Option<u64>, voters: &[u64], me: u64) -> Vec<u64> {
    let mut order: Vec<u64> = Vec::with_capacity(voters.len() + 1);
    for id in last.into_iter().chain(voters.iter().copied()) {
        if id != me && !order.contains(&id) {
            order.push(id);
        }
    }
    order
}

impl Node {
    /// Read organization `org` from its tenant group's leader while `on`, although this node
    /// holds a copy, as a node without one does. Tests only.
    #[cfg(feature = "testing")]
    pub fn read_org_remotely(&self, org: &str, on: bool) {
        let mut orgs = self
            .probes
            .orgs_read_remotely
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if on {
            let _new = orgs.insert(org.to_owned());
        } else {
            let _was = orgs.remove(org);
        }
    }

    /// [`Node::org_fresh`] for organization `org`, as a route that judges access calls it.
    /// Tests only.
    #[cfg(feature = "testing")]
    pub async fn judges_org_fresh(&self, org: &str) -> bool {
        self.org_fresh(org).await
    }

    /// [`Node::caught_up_for`] of app `app_id`, for a peer that applied `org` up to `index`.
    /// Tests only.
    #[cfg(feature = "testing")]
    pub async fn judges_app_at(&self, app_id: &str, org: &str, index: u64) -> bool {
        let at = self
            .tenant_group_of(org)
            .map(|group| super::OrgIndex { group, index });
        self.caught_up_for(app_id, None, at).await
    }

    /// Whether a test told this node to read organization `org` as a node without a copy does
    /// ([`Node::read_org_remotely`]): its own copy is then never read (`Node::sys_org` reads
    /// root's mirror, as on such a node). Always false outside tests.
    pub(crate) fn told_to_read_remotely(&self, org: &str) -> bool {
        #[cfg(feature = "testing")]
        {
            self.probes
                .orgs_read_remotely
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(org)
        }
        #[cfg(not(feature = "testing"))]
        {
            let _ = org;
            false
        }
    }

    /// [`Node::reads_org_remotely`], for a test to check. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn reads_org_remotely_for_test(&self, org: &str) -> bool {
        self.reads_org_remotely(org)
    }

    /// [`Node::standing`] of `accounts` in `org`, as a governance command carries it, for a
    /// test to read. Tests only.
    #[cfg(feature = "testing")]
    pub async fn standing_for_test(&self, org: &str, accounts: &[&str]) -> Option<Org> {
        self.standing(org, accounts)
            .await
            .ok()
            .flatten()
            .map(|b| *b)
    }

    /// Whether a command of `account` carries its standing in `org` ([`Node::carried_standing`]),
    /// or the refusal's status. Tests only.
    #[cfg(feature = "testing")]
    pub async fn carries_standing_for_test(&self, org: &str, account: &str) -> Result<bool, u16> {
        let standing = self.carried_standing(org, account, &[]).await;
        standing.map(|s| s.is_some()).map_err(|e| e.status)
    }

    /// [`Node::app_now`]: the organization the app is in and the role `account` holds there, or the
    /// refusal's status. Tests only.
    #[cfg(feature = "testing")]
    pub async fn app_now_for_test(
        &self,
        app_id: &str,
        account: &str,
    ) -> Result<(String, Option<crate::types::OrgRole>), u16> {
        let (app, org) = (self.app_now(app_id, &[account]).await).map_err(|e| e.status)?;
        Ok((app.org, org.and_then(|o| o.role(account))))
    }

    /// Whether organization `org`'s group is asked apart from its leader's others once a leader at
    /// `addr` was asked for its index. Tests only.
    #[cfg(feature = "testing")]
    pub async fn asked_apart_after(&self, addr: &str, org: &str) -> bool {
        let of = super::read_index::IndexOf::Tenant {
            org: org.to_owned(),
        };
        let _index = self.leader_index(addr, of.clone()).await;
        self.leader_indexes.is_unheard(&of)
    }

    /// `req` as this node sends it to another replica of its app. Tests only.
    #[cfg(feature = "testing")]
    pub async fn forwarded_view_for_test(&self, req: &super::ViewRequest) -> serde_json::Value {
        let app = self.app(&req.app_id).await;
        app.map_or(serde_json::Value::Null, |app| {
            self.view_to_forward(&app, req)
        })
    }

    /// [`Node::org_from_leader`], for a test to read the answer itself. Tests only.
    #[cfg(feature = "testing")]
    pub async fn ask_org_leader(&self, org: &str, accounts: &[&str]) -> Option<Option<Org>> {
        self.org_from_leader(org, accounts, true).await
    }

    /// How many organization reads a tenant group's leader answered this node since it started
    /// (`internal/org-read`): the reads of organizations this node holds no copy of.
    #[must_use]
    pub fn remote_org_reads(&self) -> u64 {
        self.org_leaders.answered.load(Ordering::Relaxed)
    }

    /// How many client requests this node passed on to a node that holds their organization
    /// since it started (`api/relay.rs`).
    #[must_use]
    pub fn relayed_requests(&self) -> u64 {
        self.org_leaders.relayed.load(Ordering::Relaxed)
    }

    /// How many times a request asked this node for a fresh read of an organization it holds
    /// no copy of since it started (`Node::org_fresh`): a request that should have been
    /// relayed to a node that holds it. Zero on a cluster whose routes all relay.
    #[must_use]
    pub fn fresh_without_copy(&self) -> u64 {
        self.org_leaders.fresh_without_copy.load(Ordering::Relaxed)
    }

    pub(crate) fn note_fresh_without_copy(&self) {
        let _prev = self
            .org_leaders
            .fresh_without_copy
            .fetch_add(1, Ordering::Relaxed);
        crate::metrics::fresh_without_copy();
    }

    pub(crate) fn note_relayed(&self) {
        let _prev = self.org_leaders.relayed.fetch_add(1, Ordering::Relaxed);
    }

    /// The nodes that hold organization `org`, in the order a request for it goes to them: the
    /// leader that last answered for its tenant group, then its voters, never this node.
    pub(crate) fn org_holders(&self, org: &str) -> Vec<u64> {
        let Some((group, voters)) = self.sys(|s| {
            let g = *s.tenant_groups.get(org)?;
            Some((g, voters_of(s, g).unwrap_or_default()))
        }) else {
            return Vec::new();
        };
        ask_order(self.org_leaders.get(group), &voters, self.config.node_id)
    }

    /// Whether this node reads organization `org` from its tenant group's leader rather than
    /// from a copy of its own: it is not one of the nodes meant to hold one
    /// ([`Node::meant_to_hold`]). A node meant to hold a copy it has not caught up yet waits for
    /// it (`Node::org_fresh`), never asks.
    pub(crate) fn reads_org_remotely(&self, org: &str) -> bool {
        self.told_to_read_remotely(org) || !self.meant_to_hold(org)
    }

    /// Wait (up to `Config::read_wait`) until root names organization `org`'s tenant group's
    /// voters, so whether this node holds it ([`Node::meant_to_hold`]) is settled: an
    /// organization made a moment ago is held everywhere until its group is founded, then only
    /// where meant, and a request must not decide one way and judge the other. At once for an
    /// organization root names no tenant group for.
    pub(crate) async fn await_org_placed(&self, org: &str) {
        let deadline = tokio::time::Instant::now() + self.config.read_wait;
        loop {
            let placed = self.sys(|s| {
                s.tenant_groups
                    .get(org)
                    .is_none_or(|g| voters_of(s, *g).is_some())
            });
            if placed || tokio::time::Instant::now() >= deadline {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }

    /// Whether this node is meant to hold organization `org`'s tenant group
    /// ([design](https://github.com/calimero-network/core/blob/master/docs/design/organizations-on-their-replicas.md),
    /// "Who holds a tenant group"): when root names
    /// this node among the group's voters (`group_voters`, else `founding`), this node's own
    /// copy says it votes and has not been without a leader for `read_wait`, or it is a replica of one of the organization's apps.
    /// An organization root names no group or voters for (deleted, or not founded yet) is held
    /// where it was.
    pub(crate) fn meant_to_hold(&self, org: &str) -> bool {
        self.named_to_hold(org)
            || self
                .hosted_tenant_copy(org)
                .is_some_and(|g| self.votes_by(&g))
    }

    /// [`Node::meant_to_hold`] by root's record alone.
    pub(crate) fn named_to_hold(&self, org: &str) -> bool {
        let me = self.config.node_id;
        self.sys_machine(|m| {
            let s = &m.state;
            let Some(group) = s.tenant_groups.get(org) else {
                return true;
            };
            voters_of(s, *group).is_none_or(|v| v.contains(&me))
                || m.apps_on(me).any(|a| a.org == org)
        })
    }

    /// Whether `copy` says that this node votes, until it has known no leader for `read_wait`:
    /// nobody tells a node that was away that its vote moved, so then root's voters decide.
    fn votes_by(&self, copy: &Group<SystemMachine>) -> bool {
        let now = copy.status();
        let led = now.leader.is_some() || copy.leaderless_for() < self.config.read_wait;
        led && now.voters.contains(&self.config.node_id)
    }

    /// What `f` answers of organization `org` in this node's own copy, for a request that confirmed
    /// it; `503` when this node no longer answers from that copy, never root's mirror. An
    /// organization root names no tenant group for is read from root.
    pub(crate) fn own_copy_of<R>(
        &self,
        org: &str,
        f: impl FnOnce(&Org) -> R,
    ) -> Result<Option<R>, ApiError> {
        if !self.sys(|s| s.tenant_groups.contains_key(org)) {
            return Ok(self.sys(|s| s.orgs.records.get(org).map(f)));
        }
        (self
            .hosted_tenant(org)
            .filter(|_| !self.told_to_read_remotely(org)))
        .and_then(|g| g.read_local(|m, _| m.state.orgs.records.get(org).map(f)))
        .map(Some)
        .ok_or_else(super::not_caught_up)
    }

    /// Hold the next request here once it confirmed an organization, until `on` is `false`.
    /// Tests only.
    #[cfg(feature = "testing")]
    pub fn hold_confirmed(&self, on: bool) {
        self.probes
            .confirmed_held
            .store(u8::from(on), Ordering::SeqCst);
    }

    /// Whether [`Node::hold_confirmed`] holds a request now. Tests only.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn holds_confirmed(&self) -> bool {
        self.probes.confirmed_held.load(Ordering::SeqCst) == 2
    }

    #[cfg(feature = "testing")]
    pub(super) async fn confirmed_held(&self) {
        let held = &self.probes.confirmed_held;
        while held.load(Ordering::SeqCst) != 0 {
            // Fails once the hold was let go: `0` stays `0`.
            let _seen = held.compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst);
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    }

    /// The organizations whose tenant groups this node is meant to hold, of those root names
    /// ([`Node::meant_to_hold`]), read in one pass: each with its group and whether it is meant
    /// here.
    pub(crate) fn tenants_meant_here(&self) -> Vec<(crate::types::OrgId, u64, bool)> {
        let me = self.config.node_id;
        let voting_here: std::collections::BTreeSet<u64> = self
            .tenants
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .values()
            .filter(|g| self.votes_by(g))
            .map(|g| g.id())
            .collect();
        self.sys_machine(|m| {
            let s = &m.state;
            let running: std::collections::BTreeSet<&str> =
                m.apps_on(me).map(|a| a.org.as_str()).collect();
            s.tenant_groups
                .iter()
                .map(|(org, group)| {
                    let meant = voting_here.contains(group)
                        || voters_of(s, *group).is_none_or(|v| v.contains(&me))
                        || running.contains(org.as_str());
                    (org.clone(), *group, meant)
                })
                .collect()
        })
    }

    /// The nodes that should hold tenant group `group` of organization `org` besides its
    /// voters, as its leader adds them as learners: the replicas of the organization's apps,
    /// and the voters root names that are still registered and not draining (a group whose
    /// voters move names the new ones before they join: `Node::tend_placed_voters`; a draining
    /// one is leaving).
    pub(crate) fn tenant_learners_wanted(
        &self,
        org: &str,
        group: u64,
    ) -> std::collections::BTreeSet<u64> {
        self.sys(|s| {
            let mut want: std::collections::BTreeSet<u64> = s
                .apps
                .records
                .values()
                .filter(|a| a.org == org)
                .flat_map(|a| a.replicas.iter().copied())
                .collect();
            want.extend(
                voters_of(s, group)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|v| s.replica_node(v).is_some() && !s.fleet.draining_nodes.contains(v)),
            );
            want
        })
    }

    /// Organization `org` as `accounts` see it, from its tenant group's leader (the module
    /// doc). `None` when no node answered: the caller judges as it would with no organization
    /// (refusing), never from root's mirror. `Some(None)` when the group holds no such
    /// organization.
    pub(crate) async fn org_from_leader(
        &self,
        org: &str,
        accounts: &[&str],
        waits: bool,
    ) -> Option<Option<Org>> {
        let body = OrgReadRequest {
            org: org.to_owned(),
            accounts: accounts.iter().map(|a| (*a).to_owned()).collect(),
            invite: None,
            members: false,
            app: None,
            run: None,
        };
        self.ask_org_leader_for(body, waits).await.map(|a| a.org)
    }

    /// Organization `org`'s invite `key` (`proof::invite_key`), from its tenant group's leader
    /// (the module doc): `None` when no node answered, `Some(None)` when the group holds no
    /// such invite of the organization.
    pub(crate) async fn invite_from_leader(
        &self,
        org: &str,
        key: &str,
    ) -> Option<Option<crate::types::Invite>> {
        let body = OrgReadRequest {
            org: org.to_owned(),
            accounts: Vec::new(),
            invite: Some(key.to_owned()),
            members: false,
            app: None,
            run: None,
        };
        self.ask_org_leader_for(body, true).await.map(|a| a.invite)
    }

    /// App `app_id`'s record, from its organization `org`'s tenant group's leader (the module doc):
    /// `None` when no node answered, `Some(None)` when it names no such app of the organization;
    /// and whether upgrade run `run` upgraded it. A run waits for no group's first leader.
    pub(crate) async fn app_from_leader(
        &self,
        org: &str,
        app_id: &str,
        run: Option<&str>,
    ) -> Option<(Option<crate::types::AppRecord>, bool)> {
        let wait = super::CatchUp::on(self.tenant_group_of(org));
        let body = OrgReadRequest {
            org: org.to_owned(),
            accounts: Vec::new(),
            invite: None,
            members: false,
            app: Some(app_id.to_owned()),
            run: run.map(str::to_owned),
        };
        let answer = self.ask_org_leader_for(body, run.is_none()).await;
        let _heard = wait.ended(answer.is_some());
        answer.map(|a| (a.app, a.upgraded))
    }

    /// Whether `app_id` of organization `org` is deleted for certain: root, read fresh, names it in
    /// no organization, and `org`'s own group, asked at its leader, holds it no more or is gone too.
    pub async fn app_is_deleted(&self, org: &str, app_id: &str) -> bool {
        let named = |s: &crate::system::SystemState| s.apps.records.contains_key(app_id);
        if !self.sys_caught_up().await || self.sys(named) {
            return false;
        }
        let org_is_gone = |s: &crate::system::SystemState| {
            !s.orgs.records.contains_key(org) && !s.tenant_groups.contains_key(org)
        };
        if self.sys(org_is_gone) {
            return true;
        }
        let here = OrgReadRequest {
            org: org.to_owned(),
            accounts: Vec::new(),
            invite: None,
            members: false,
            app: Some(app_id.to_owned()),
            run: None,
        };
        match self.org_read_here(&here).await {
            Ok(answer) => answer.app.is_none(),
            Err(_leads_elsewhere) => {
                let answer = self.app_from_leader(org, app_id, None).await;
                answer.is_some_and(|(app, _)| app.is_none())
            }
        }
    }

    /// Whether organization `org`'s invite `key` is spent (its group holds it no more), and if
    /// so the digest of its member ids (`Org::members_digest`), from its tenant group's
    /// leader: `None` when no node answered or the invite is still held. Asked once: root's
    /// leader comes back to it (`Node::settle_sign_ups`).
    pub(crate) async fn spent_invite_members(&self, org: &str, key: &str) -> Option<String> {
        let a = self
            .ask_org_leader_for(
                OrgReadRequest {
                    org: org.to_owned(),
                    accounts: Vec::new(),
                    invite: Some(key.to_owned()),
                    members: true,
                    app: None,
                    run: None,
                },
                false,
            )
            .await?;
        a.invite
            .is_none()
            .then(|| a.members_digest.unwrap_or_default())
    }

    /// `body` asked of its organization's tenant group's leader ([`Self::ask_org_holders`]), and
    /// asked again for up to `Config::read_wait` while no node answers as that leader, if the
    /// caller `waits`.
    async fn ask_org_leader_for(&self, body: OrgReadRequest, waits: bool) -> Option<OrgReadAnswer> {
        let deadline = tokio::time::Instant::now() + self.config.read_wait;
        let mut pause = LEADER_PAUSE;
        loop {
            let group = self.sys(|s| s.tenant_groups.get(&body.org).copied())?;
            let ask = self.ask_org_holders(group, &body);
            // The first pass has each node's own time limit.
            let answer = if pause == LEADER_PAUSE {
                ask.await
            } else {
                tokio::time::timeout_at(deadline, ask).await.ok().flatten()
            };
            let now = tokio::time::Instant::now();
            if answer.is_some() || !waits || now >= deadline {
                return answer;
            }
            tokio::time::sleep_until(deadline.min(now + pause)).await;
            pause = MAX_LEADER_PAUSE.min(pause * 2);
        }
    }

    /// One pass over the nodes that may lead tenant group `group`: the leader that last answered,
    /// then the group's voters, following a `421` to the leader a voter names.
    async fn ask_org_holders(&self, group: u64, body: &OrgReadRequest) -> Option<OrgReadAnswer> {
        let voters = self.sys(|s| voters_of(s, group)).unwrap_or_default();
        let mut order = ask_order(self.org_leaders.get(group), &voters, self.config.node_id);
        let mut asked: Vec<u64> = Vec::new();
        let mut next = 0;
        while next < order.len() && asked.len() < MAX_ORG_READ_TRIES {
            let id = order[next];
            next += 1;
            if asked.contains(&id) {
                continue;
            }
            asked.push(id);
            let Some(addr) = self.sys(|s| s.fleet.nodes.get(&id).map(|n| n.addr.clone())) else {
                continue;
            };
            let answer = tokio::time::timeout(
                FORWARD_TIMEOUT,
                self.peer_post_answer(&addr, "internal/org-read", body),
            )
            .await;
            match answer {
                Ok(Ok((status, v))) if status.is_success() => {
                    if let Ok(a) = serde_json::from_value::<OrgReadAnswer>(v) {
                        self.org_leaders.set(group, id);
                        let _prev = self.org_leaders.answered.fetch_add(1, Ordering::Relaxed);
                        return Some(a);
                    }
                    self.org_leaders.forget(group, id);
                }
                Ok(Ok((status, v))) if status.as_u16() == 421 => {
                    self.org_leaders.forget(group, id);
                    let named = v["details"]["leader"].as_u64();
                    if let Some(leader) = named.filter(|l| *l != self.config.node_id) {
                        order.insert(next, leader);
                    }
                }
                _ => self.org_leaders.forget(group, id),
            }
        }
        None
    }

    /// What `internal/org-read` answers a peer: the organization as the accounts asked see it, once
    /// this node confirmed it leads the organization's tenant group, from a round begun after
    /// the request arrived (shared with the others asking, `Node::tenant_read_index`) and
    /// applied here. `421 NOT_LEADER` naming the leader this node knows when it does not lead
    /// the group or holds no copy of it.
    pub(crate) async fn org_read_here(
        &self,
        body: &OrgReadRequest,
    ) -> Result<OrgReadAnswer, ApiError> {
        let org = body.org.as_str();
        let Some(g) = self.hosted_tenant(org) else {
            return Err(ApiError::new(
                421,
                "NOT_LEADER",
                "this node holds no copy of the organization",
            ));
        };
        let status = g.status();
        if !status.is_leader {
            return Err(ApiError::new(
                421,
                "NOT_LEADER",
                "this node does not lead the organization's group",
            )
            .with_details(serde_json::json!({ "leader": status.leader })));
        }
        // A group formed a moment ago holds no record yet, which is not one that is gone.
        let deadline = tokio::time::Instant::now() + self.config.read_wait;
        let _known = self.await_tenant_ready(&body.org, deadline).await;
        let index = self
            .tenant_read_index(org)
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))?;
        if !g.wait_applied(index, self.config.read_wait).await {
            return Err(ApiError::unavailable(
                "the organization's group did not apply its read index in time",
            ));
        }
        let formed = g.read_local(|m, _| m.state.orgs.records.contains_key(org));
        if !formed && self.sys(|s| s.orgs.records.contains_key(org)) {
            return Err(ApiError::unavailable(
                "the organization's group is not set up yet",
            ));
        }
        Ok(g.read_local(|m, _| {
            let o = m.state.orgs.records.get(org);
            let accounts = body.accounts.iter().map(String::as_str);
            let invite = body.invite.as_ref();
            let app = body.app.as_ref();
            OrgReadAnswer {
                index,
                org: o.map(|o| o.as_seen_by(accounts)),
                invite: invite
                    .and_then(|k| m.state.orgs.invites.get(k))
                    .filter(|i| i.org == org)
                    .cloned(),
                members_digest: o.filter(|_| body.members).map(Org::members_digest),
                app: app
                    .and_then(|a| m.state.apps.in_use(a))
                    .filter(|a| a.org == org)
                    .cloned(),
                upgraded: (body.run.as_ref().zip(app))
                    .is_some_and(|(run, app)| m.state.run_upgraded(run, app)),
            }
        }))
    }
}

#[cfg(test)]
mod tests {
    use super::ask_order;

    #[test]
    fn the_last_leader_is_asked_first_then_each_voter_once_never_this_node() {
        assert_eq!(ask_order(Some(3), &[1, 2, 3], 9), vec![3, 1, 2]);
        assert_eq!(ask_order(None, &[1, 2, 3], 2), vec![1, 3]);
        assert_eq!(ask_order(Some(2), &[1, 2, 3], 2), vec![1, 3]);
    }
}
