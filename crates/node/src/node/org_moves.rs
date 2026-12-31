//! The end of an app's move to another organization, once its target judged it (`SystemCmd::MoveApp`):
//! the source lets the app go, then it lands in the target. The move's own request ends it; a move
//! whose request did not is ended by the node that leads the target's group, a while later. Both
//! ask the source what it did, so both end it the same way
//! ([design](https://github.com/calimero-network/core/blob/master/docs/design/system-group-sharding.md)).
//!
//! Spec: [Moving an app to another organization](https://calimero-network.github.io/core/protocol/instance-lifecycle/#moving-an-app-to-another-organization)

use std::sync::PoisonError;
use std::time::Duration;

use calimero_log::Group;
use futures_util::StreamExt;
use serde_json::Value;
use tokio::time::Instant;

use super::Node;
use crate::error::ApiError;
use crate::system::{SystemCmd, SystemMachine};
use crate::types::OrgId;

const END_MOVES_AFTER: Duration = Duration::from_secs(30); // the most the writes of a request take
const MOVES_ENDED_AT_ONCE: usize = 16; // of one organization, on its leader

/// When this node first saw a move wait, and when it last tried to end it.
pub(crate) struct Seen {
    since: Instant,
    tried: Option<Instant>,
}

/// A move that waits in its target.
pub(crate) struct Move {
    pub app_id: String,
    pub from: OrgId,
    pub to: OrgId,
    pub nonce: String,
}

impl Node {
    /// Asks the source to let the app of the move `m`, judged by its target, go: `cmd` is its
    /// `ReleaseApp`, and nothing else sends one of a move that waits. Only once root is ready for
    /// it (`SystemState::may_let_go`); what the source has yet to report is reported first.
    pub(crate) async fn release(&self, m: &Move, cmd: &SystemCmd) -> Result<Value, ApiError> {
        super::require_caught_up(self.sys_caught_up().await)?;
        let ready = || self.sys(|s| s.may_let_go(&m.app_id, &m.from, &m.to, &m.nonce));
        if !ready() && !self.is_the_targets(m) {
            self.remirror(&m.from).await;
        }
        if !ready() {
            return Err(super::rejected(crate::system::MOVE_ENDED));
        }
        self.sys_write(cmd).await
    }

    /// Ends the move `m` in its target: answers what landed there, `None` where the app stayed.
    /// `released` is the source's own answer where the caller has it.
    pub(crate) async fn end_move(
        &self,
        m: Move,
        released: bool,
    ) -> Result<Option<Value>, ApiError> {
        let released = released || self.let_go(&m).await?;
        if released && !self.is_the_targets(&m) {
            self.remirror(&m.from).await;
            super::require_caught_up(self.sys_caught_up().await && self.is_the_targets(&m))?;
        }
        let land = SystemCmd::LandApp {
            org: m.to,
            app_id: m.app_id,
            nonce: m.nonce,
            released,
        };
        let landed = self.sys_write(&land).await?;
        Ok(released.then_some(landed))
    }

    /// Whether root names the target of `m` for its app: until then the source's deletion would
    /// take the app along.
    fn is_the_targets(&self, m: &Move) -> bool {
        self.sys(|s| {
            let app = s.apps.records.get(&m.app_id);
            app.is_some_and(|a| a.org == m.to)
        })
    }

    /// Whether the source of `m` let its app go; if it did not, it never will for `m`.
    async fn let_go(&self, m: &Move) -> Result<bool, ApiError> {
        super::require_caught_up(self.sys_caught_up().await)?;
        // Handed over on root, it was let go, whatever became of the source since: deleted, or
        // another organization under its id that knows nothing of the move. An app the target has
        // by another move was not: the source holds it no more.
        let (handed, lives) = self.sys(|s| {
            let by = s.apps.moved_in.get(&m.app_id);
            (by == Some(&m.nonce), s.tenant_groups.contains_key(&m.from))
        });
        if handed || !lives || self.is_the_targets(m) {
            return Ok(handed);
        }
        let keep = SystemCmd::KeepApp {
            org: m.from.clone(),
            app_id: m.app_id.clone(),
            nonce: m.nonce.clone(),
        };
        Ok(self.sys_write(&keep).await?["released"] == true)
    }

    /// On the leader of `org`'s group `g`: ends the moves into it that their requests left.
    pub(super) async fn end_left_moves(&self, g: &Group<SystemMachine>, org: &OrgId) {
        let waiting: Vec<Move> = g.read_local(|m, _| {
            let waiting = m.state.apps.waiting_moves.iter();
            let waiting = waiting.map(|(app_id, w)| Move {
                app_id: app_id.clone(),
                from: w.judged.app.org.clone(),
                to: org.clone(),
                nonce: w.judged.nonce.clone(),
            });
            waiting.collect()
        });
        // The ones tried longest ago first: a source that does not answer holds up no other.
        let left: Vec<Move> = {
            let mut seen = (self.moves_seen.lock()).unwrap_or_else(PoisonError::into_inner);
            seen.retain(|(o, nonce), _| o != org || waiting.iter().any(|m| m.nonce == *nonce));
            let mut left = Vec::new();
            for m in waiting {
                let first = || Seen {
                    since: Instant::now(),
                    tried: None,
                };
                let at = seen.entry((org.clone(), m.nonce.clone()));
                let at = at.or_insert_with(first);
                if at.since.elapsed() >= self.end_moves_after() {
                    left.push((at.tried, m));
                }
            }
            longest_ago_first(left)
        };
        let end = |m: Move| async move {
            let app_id = m.app_id.clone();
            self.note_tried(org, &m);
            match self.end_move(m, false).await {
                Ok(landed) => {
                    tracing::info!(app = %app_id, landed = landed.is_some(), "ended a move its request left");
                }
                Err(e) => {
                    tracing::warn!(app = %app_id, status = e.status, "a move its request left waits on");
                }
            }
        };
        futures_util::stream::iter(left)
            .for_each_concurrent(MOVES_ENDED_AT_ONCE, end)
            .await;
    }

    fn note_tried(&self, org: &OrgId, m: &Move) {
        let mut seen = (self.moves_seen.lock()).unwrap_or_else(PoisonError::into_inner);
        if let Some(at) = seen.get_mut(&(org.clone(), m.nonce.clone())) {
            at.tried = Some(Instant::now());
        }
    }

    #[allow(clippy::unused_self, reason = "a test gives each node its own")]
    fn end_moves_after(&self) -> Duration {
        #[cfg(feature = "testing")]
        if let Some(after) = crate::testing::END_MOVES_AFTER.get(&self.config.data_dir) {
            return after;
        }
        END_MOVES_AFTER
    }
}

/// Moves in the order to try them in, by when each was last tried: never first, then longest ago.
fn longest_ago_first<T>(mut left: Vec<(Option<Instant>, T)>) -> Vec<T> {
    left.sort_by_key(|(tried, _)| *tried);
    left.into_iter().map(|(_, m)| m).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_move_never_tried_or_tried_longest_ago_goes_first() {
        let now = Instant::now();
        let tried = |ago| now.checked_sub(Duration::from_secs(ago));
        let left = vec![
            (tried(1), "just now"),
            (tried(9), "long ago"),
            (None, "never"),
        ];
        assert_eq!(longest_ago_first(left), ["never", "long ago", "just now"]);
    }
}
