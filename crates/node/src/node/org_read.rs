//! An organization's standings read from its tenant group's leader, for a node that holds no
//! copy of the organization.
//!
//! Once the cluster version brings `TenantsOnReplicas`, an organization's tenant group is meant
//! to live only on its three voters and the nodes that run its apps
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

use serde::{Deserialize, Serialize};

use super::{Node, FORWARD_TIMEOUT};
use crate::error::ApiError;
use crate::types::Org;

/// The most accounts one `internal/org-read` names: a governance command judges its actor and
/// at most an offerer, so a few at a time.
pub const MAX_ORG_READ_ACCOUNTS: usize = 16;

/// The most nodes one read asks before it gives up: the leader this node last heard from, the
/// group's three voters and one leader a voter named.
pub const MAX_ORG_READ_TRIES: usize = 5;

/// The body of `internal/org-read`.
#[derive(Debug, Serialize, Deserialize)]
pub struct OrgReadRequest {
    pub org: String,
    pub accounts: Vec<String>,
}

/// The answer of `internal/org-read`: the organization as the accounts asked see it, at the
/// tenant group's read index `index`; `None` when the group holds no such organization.
#[derive(Debug, Serialize, Deserialize)]
pub struct OrgReadAnswer {
    pub index: u64,
    pub org: Option<Org>,
}

/// The node that last answered for each tenant group, asked first next time.
#[derive(Default)]
pub struct OrgLeaders {
    by_group: Mutex<HashMap<u64, u64>>,
    /// Reads a leader answered (`Node::remote_org_reads`).
    answered: AtomicU64,
    /// Client requests passed on to a node that holds the organization (`Node::relayed_requests`).
    relayed: AtomicU64,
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

    /// [`Node::standing`] of `accounts` in `org`, as a governance command carries it, for a
    /// test to read. Tests only.
    #[cfg(feature = "testing")]
    pub async fn standing_for_test(&self, org: &str, accounts: &[&str]) -> Option<Org> {
        self.standing(org, accounts).await.map(|b| *b)
    }

    /// [`Node::org_from_leader`], for a test to read the answer itself. Tests only.
    #[cfg(feature = "testing")]
    pub async fn ask_org_leader(&self, org: &str, accounts: &[&str]) -> Option<Option<Org>> {
        self.org_from_leader(org, accounts).await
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

    pub(crate) fn note_relayed(&self) {
        let _prev = self.org_leaders.relayed.fetch_add(1, Ordering::Relaxed);
    }

    /// The nodes that hold organization `org`, in the order a request for it goes to them: the
    /// leader that last answered for its tenant group, then its voters, never this node.
    pub(crate) fn org_holders(&self, org: &str) -> Vec<u64> {
        let Some((group, voters)) = self.sys(|s| {
            let g = *s.tenant_groups.get(org)?;
            Some((g, s.group_voters.get(&g).cloned().unwrap_or_default()))
        }) else {
            return Vec::new();
        };
        ask_order(self.org_leaders.get(group), &voters, self.config.node_id)
    }

    /// Whether this node reads organization `org` from its tenant group's leader rather than
    /// from a copy of its own: it holds none, the cluster version brings `TenantsOnReplicas`
    /// and root records where the group votes. Below the version every node holds every
    /// tenant, so this is never true there.
    pub(crate) fn reads_org_remotely(&self, org: &str) -> bool {
        #[cfg(feature = "testing")]
        if self
            .probes
            .orgs_read_remotely
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(org)
        {
            return true;
        }
        !self.tenant_holds(org)
            && self.sys(|s| {
                s.cluster_brings(crate::system::cluster_version::Feature::TenantsOnReplicas)
                    && s.tenant_groups
                        .get(org)
                        .is_some_and(|g| s.group_voters.contains_key(g))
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
    ) -> Option<Option<Org>> {
        let (group, voters) = self.sys(|s| {
            let g = *s.tenant_groups.get(org)?;
            Some((g, s.group_voters.get(&g).cloned().unwrap_or_default()))
        })?;
        let body = OrgReadRequest {
            org: org.to_owned(),
            accounts: accounts.iter().map(|a| (*a).to_owned()).collect(),
        };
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
                self.peer_post_answer(&addr, "internal/org-read", &body),
            )
            .await;
            match answer {
                Ok(Ok((status, v))) if status.is_success() => {
                    if let Ok(a) = serde_json::from_value::<OrgReadAnswer>(v) {
                        self.org_leaders.set(group, id);
                        let _prev = self.org_leaders.answered.fetch_add(1, Ordering::Relaxed);
                        return Some(a.org);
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

    /// What `internal/org-read` answers a peer: organization `org` as `accounts` see it, once
    /// this node confirmed it leads the organization's tenant group, from a round begun after
    /// the request arrived (shared with the others asking, `Node::tenant_read_index`) and
    /// applied here. `421 NOT_LEADER` naming the leader this node knows when it does not lead
    /// the group or holds no copy of it.
    pub(crate) async fn org_read_here(
        &self,
        org: &str,
        accounts: &[String],
    ) -> Result<OrgReadAnswer, ApiError> {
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
        let index = self
            .tenant_read_index(org)
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))?;
        if !g.wait_applied(index, self.config.read_wait).await {
            return Err(ApiError::unavailable(
                "the organization's group did not apply its read index in time",
            ));
        }
        let seen = g.read_local(|m, _| {
            m.state
                .orgs
                .records
                .get(org)
                .map(|o| o.as_seen_by(accounts.iter().map(String::as_str)))
        });
        Ok(OrgReadAnswer { index, org: seen })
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
