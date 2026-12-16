//! The signed deny-list: release versions their publisher never promoted, which this node
//! refuses to install or to newly run (create an app from, or upgrade an app to).
//!
//! Each list is signed by the key that signs the releases it names
//! (`calimero_bundle::verify_deny_list`), and served by the operator's registry at
//! `GET {--registry-url}/api/deny-list`. A node takes lists only from the signers compiled
//! into it ([`TRUSTED_SIGNERS`]: the trust floor is in the binary, not in the registry or a
//! flag), and a list only judges releases its own signer signed.
//!
//! ```text
//! refresh  GET /api/deny-list ─► each list: verify signature ─► signer compiled in?
//!          ─► sequence above the one held (equal: must be the same list)
//!          ─► kept, and written to this node's store (`deny-lists` row)
//! judge    release signed by a trusted signer?  no ─► allowed (no list governs it)
//!          its signer's list held?  no ─► 503 DENY_LIST_UNAVAILABLE (fail closed)
//!          it names package@version? ─► 409 VERSION_DENIED
//! ```
//!
//! When the registry cannot be reached, answers no list, or answers one that does not verify,
//! the node keeps the last list it verified and judges by it: a registry that drops the route
//! or serves an older list strips nothing. Only a node that never verified one from a release's
//! signer refuses that signer's releases, until it does. A node with no registry configured has
//! nowhere to fetch a list from and judges uploads only by a list it already holds.
//!
//! Spec: [Denied versions](https://calimero-network.github.io/core/protocol/applications/#denied-versions).
//! The registry's side: [app-registry#506](https://github.com/calimero-network/app-registry/pull/506); the signer's: [apps#1138](https://github.com/calimero-network/apps/pull/1138).

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use calimero_bundle::DenyList;
use calimero_log::Engine;
use serde::{Deserialize, Serialize};
use tracing::{debug, info, warn};

use crate::error::ApiError;
use crate::node::Node;

#[cfg(test)]
mod tests;

/// The signers whose deny-lists this node takes: the key that signs Calimero's apps
/// (`apps-signing`, the organization key every app's ApplicationId comes from).
pub const TRUSTED_SIGNERS: &[&str] = &["did:key:z6MkoWkrrFjwC4FXQfyGwwcgTPvRoJZenMEVm9Z332bdkz6B"];

/// The refusal of a release its signer's deny-list names.
pub const VERSION_DENIED: &str = "VERSION_DENIED";

/// The refusal of a release whose signer's deny-list this node never verified.
pub const DENY_LIST_UNAVAILABLE: &str = "DENY_LIST_UNAVAILABLE";

/// This node's store row holding the lists it accepted, by signer.
const ROW: &str = "deny-lists";

/// How long a fetched list serves a create or upgrade before it is fetched again. An install
/// always fetches it again, as it reaches the registry anyway.
const FRESH_FOR: Duration = Duration::from_secs(300);

/// The lists this node accepted, by signer, and when it last fetched them.
pub(crate) struct DenyLists {
    held: Mutex<BTreeMap<String, DenyList>>,
    fetched_at: Mutex<Option<Instant>>,
    /// One fetch at a time; the others wait for it and read what it kept.
    fetching: tokio::sync::Mutex<()>,
}

impl DenyLists {
    /// The lists `engine` holds from before; none on a new node or an unreadable row (logged:
    /// the node then fetches again, and fails closed until it verifies one).
    pub(crate) fn load(engine: &Engine) -> Self {
        let held = engine
            .get_node_meta::<Held>(ROW)
            .unwrap_or_else(|e| {
                warn!("could not read the deny-lists this node accepted before");
                debug!(error = %e, "deny-lists row unreadable");
                None
            })
            .map(|h| h.lists)
            .unwrap_or_default();
        for (signer, list) in &held {
            info!(%signer, sequence = list.sequence, entries = list.entries.len(), "deny-list held");
        }
        Self {
            held: Mutex::new(held),
            fetched_at: Mutex::new(None),
            fetching: tokio::sync::Mutex::new(()),
        }
    }

    fn held(&self) -> std::sync::MutexGuard<'_, BTreeMap<String, DenyList>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The row as stored.
#[derive(Default, Deserialize, Serialize)]
struct Held {
    lists: BTreeMap<String, DenyList>,
}

/// What became of a verified list from a trusted signer.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Accepted {
    /// Newer than the one held, or the first: kept.
    Newer,
    /// The list already held.
    Same,
    /// Older than the one held: a registry serving a stale list. Refused.
    Older { held: u64 },
    /// Another list under the sequence held: the signer signed two. Refused, the first kept.
    Conflicting,
}

/// Keeps `list` in `held` if it moves its signer's sequence forward.
pub(crate) fn accept(held: &mut BTreeMap<String, DenyList>, list: DenyList) -> Accepted {
    let outcome = match held.get(&list.signer_id) {
        None => Accepted::Newer,
        Some(h) if list.sequence > h.sequence => Accepted::Newer,
        Some(h) if list.sequence < h.sequence => Accepted::Older { held: h.sequence },
        Some(h) if *h == list => Accepted::Same,
        Some(_) => Accepted::Conflicting,
    };
    if outcome == Accepted::Newer {
        let _previous = held.insert(list.signer_id.clone(), list);
    }
    outcome
}

/// The signers this node takes lists from: [`TRUSTED_SIGNERS`], and in a test build those a
/// test adds for one node (`testing::trust_deny_list_signer`).
fn trusted(node: &Node, signer: &str) -> bool {
    #[cfg(feature = "testing")]
    if crate::testing::DENY_LIST_SIGNERS
        .get(&node.config.data_dir)
        .is_some_and(|s| s.iter().any(|t| t == signer))
    {
        return true;
    }
    let _ = node;
    TRUSTED_SIGNERS.contains(&signer)
}

impl Node {
    /// Fetches the registry's deny-lists and keeps each newer verified one from a trusted
    /// signer; `force`: even when fetched within [`FRESH_FOR`]. A failure is logged and
    /// changes nothing: the lists held stay.
    async fn refresh_deny_lists(&self, force: bool) {
        let fresh = |d: &DenyLists| {
            d.fetched_at
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .is_some_and(|at| at.elapsed() < FRESH_FOR)
        };
        if self.config.registry.is_none() || (!force && fresh(&self.deny_lists)) {
            return;
        }
        let _fetching = self.deny_lists.fetching.lock().await;
        // Another caller fetched while this one waited.
        if !force && fresh(&self.deny_lists) {
            return;
        }
        let served = match self.registry(false) {
            Ok(registry) => registry.deny_lists().await,
            Err(e) => Err(eyre::eyre!(e.message)),
        };
        let documents = match served {
            Ok(d) => d,
            Err(e) => {
                // The registry's status, if it answered one; its text stays at debug.
                let status = e
                    .downcast_ref::<calimero_app_downloader::RegistryStatus>()
                    .map(|r| r.status.as_u16());
                warn!(
                    ?status,
                    "could not fetch the registry's deny-lists; judging by the ones held"
                );
                debug!(error = %format!("{e:#}"), "deny-list fetch failed");
                return;
            }
        };
        let mut changed = false;
        for doc in documents {
            let list = match calimero_bundle::verify_deny_list(&doc) {
                Ok(l) => l,
                Err(e) => {
                    warn!("the registry served a deny-list that does not verify; ignored");
                    debug!(error = %format!("{e:#}"), "deny-list refused");
                    continue;
                }
            };
            if !trusted(self, &list.signer_id) {
                continue;
            }
            let (signer, sequence) = (list.signer_id.clone(), list.sequence);
            match accept(&mut self.deny_lists.held(), list) {
                Accepted::Newer => {
                    info!(%signer, sequence, "deny-list accepted");
                    changed = true;
                }
                Accepted::Same => {}
                Accepted::Older { held } => warn!(
                    %signer, sequence, held,
                    "the registry served an older deny-list than this node accepted; kept the newer"
                ),
                Accepted::Conflicting => warn!(
                    %signer, sequence,
                    "the registry served another deny-list under the sequence this node accepted; kept the first"
                ),
            }
        }
        if changed {
            let row = Held {
                lists: self.deny_lists.held().clone(),
            };
            if let Err(e) = self.disk().put_node_meta(ROW, &row) {
                // Held in memory; a restart fetches again, refusing an older one only from then.
                warn!("could not store the deny-lists accepted");
                debug!(error = %e, "deny-lists row not written");
            }
        }
        *self
            .deny_lists
            .fetched_at
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
    }

    /// Refuses `package@version`, signed by `signer`, if its signer's deny-list names it, or
    /// if its signer is trusted and this node never verified a list from it (with a registry
    /// to fetch one from). `fetch`: fetch the lists again first, whenever they were fetched.
    pub(crate) async fn refuse_denied(
        &self,
        package: &str,
        version: &str,
        signer: &str,
        fetch: bool,
    ) -> Result<(), ApiError> {
        if !trusted(self, signer) {
            return Ok(());
        }
        self.refresh_deny_lists(fetch).await;
        let held = self.deny_lists.held();
        let Some(list) = held.get(signer) else {
            if self.config.registry.is_none() {
                return Ok(());
            }
            return Err(ApiError::new(
                503,
                DENY_LIST_UNAVAILABLE,
                &format!(
                    "{package}@{version} is signed by {signer}, and this node has not yet verified that signer's \
                     deny-list (GET /api/deny-list on its registry); it installs and runs none of that signer's \
                     releases until it does"
                ),
            )
            .with_details(serde_json::json!({ "signer": signer })));
        };
        let Some(entry) = list.denies(package, version) else {
            return Ok(());
        };
        let why = entry
            .reason
            .as_deref()
            .map_or_else(String::new, |r| format!(" ({r})"));
        Err(ApiError::new(
            409,
            VERSION_DENIED,
            &format!(
                "{package}@{version} is on its publisher's signed deny-list{why}: it was never promoted, \
                 and this node installs and newly runs none of it; use another version"
            ),
        )
        .with_details(serde_json::json!({
            "package": package,
            "version": version,
            "signer": signer,
            "sequence": list.sequence,
            "reason": entry.reason,
        })))
    }

    /// [`Self::refuse_denied`] for a recorded release about to be newly run, judged by its
    /// package's pinned signer; `None` (a raw bundle) is never denied.
    pub(crate) async fn refuse_denied_release(
        &self,
        release: Option<&crate::system::PackageRef>,
    ) -> Result<(), ApiError> {
        let Some(r) = release else {
            return Ok(());
        };
        let signer = self.sys(|s| {
            s.packages
                .records
                .get(&r.package)
                .map(|p| p.signer_id.clone())
        });
        match signer {
            Some(signer) => {
                self.refuse_denied(&r.package, &r.version, &signer, false)
                    .await
            }
            None => Ok(()),
        }
    }
}
