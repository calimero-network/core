//! Ephemeral presence (the awareness channel, `presence-intents`): what each
//! member's device says about itself right now (online, a cursor, a
//! selection), for the app's frontends. Never persisted and never in the log.
//!
//! Each node keeps every app's presence in memory and passes each update to
//! every other node (`internal/presence`), so a client on any node sees the
//! whole cluster. One entry per (account, device), the
//! highest `seq` wins (a retract is an entry with no state, so an older set
//! cannot bring it back), an entry not refreshed within [`PRESENCE_TTL_MS`]
//! is swept, at most [`MAX_AUTHORS_PER_APP`] per app (a new author evicts the
//! stalest). Authors are authenticated by the node that took the update.
//!
//! A public link's visitor may publish too, as `(visitor:<key>, link:<link>)`, at most
//! [`MAX_VISITOR_AUTHORS_PER_APP`] of them per app (a new one evicts the stalest visitor, never
//! a member); members see its entry, other visitors never do. A member's entry may be addressed
//! to visitors (`to`), and a visitor sees only the entries addressed to it ([`Viewer`]).
//!
//! Spec: [Presence](https://calimero-network.github.io/core/protocol/presence/)

use std::collections::{BTreeMap, HashMap};
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use tokio::sync::broadcast::{self, error::RecvError};

/// An entry not refreshed for this long is gone.
pub const PRESENCE_TTL_MS: u64 = 7_000;

/// The most authors one app's presence holds.
pub const MAX_AUTHORS_PER_APP: usize = 512;

/// The most visitor authors one app's presence holds, out of [`MAX_AUTHORS_PER_APP`]: visitors
/// never crowd out members
/// ([Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors)).
pub const MAX_VISITOR_AUTHORS_PER_APP: usize = 128;

/// The most visitors one entry is addressed to (`to`).
pub const MAX_ADDRESSED: usize = 16;

/// The most bytes of state one entry carries.
pub const MAX_STATE_BYTES: usize = 4096;

/// One author's update, as nodes pass it on (`internal/presence`). `to` and `visitor` are left
/// out when empty, so an update without them is the bytes a node before them sends and reads;
/// the routes make neither until the logged cluster version brings `visitorPresence`
/// ([Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors)).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Update {
    pub app: String,
    pub account: String,
    /// The passkey (or API key) the update came through: one account's
    /// devices are separate entries.
    pub device: String,
    pub seq: u64,
    /// Hex; `None` retracts.
    pub state: Option<String>,
    /// The visitor keys a member's entry is addressed to, at most [`MAX_ADDRESSED`]: those
    /// visitors see it, as every member does.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub to: Vec<String>,
    /// Its author is a public link's visitor: members see it, no visitor does, and it counts
    /// toward [`MAX_VISITOR_AUTHORS_PER_APP`].
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub visitor: bool,
}

/// What [`Presence::apply`] did with an update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Applied {
    /// It changed an entry, and the app's streams were told.
    Changed,
    /// A heartbeat: the entry stays alive, nothing to report.
    Refreshed,
    /// Older than what is here, too large, or a visitor with no room left.
    Ignored,
}

impl Applied {
    /// Whether the other nodes need it too.
    #[must_use]
    pub const fn spreads(self) -> bool {
        !matches!(self, Self::Ignored)
    }
}

/// A change a stream reports: an author's new state, or `None` when they left.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PresenceDiff {
    pub account: String,
    pub device: String,
    pub state: Option<String>,
}

/// Who reads an app's presence: a member sees every entry, a visitor (by its key) only the
/// members' entries addressed to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Viewer<'a> {
    Member,
    Visitor(&'a str),
}

/// A change as the app's streams receive it: the diff, and whom it is shown to
/// ([`Change::seen_by`]).
#[derive(Clone, Debug)]
pub struct Change {
    diff: PresenceDiff,
    visitor: bool,
    /// The visitors the entry is addressed to now.
    to: Vec<String>,
    /// The visitors it was addressed to before: one no longer addressed sees its author leave.
    was_to: Vec<String>,
}

impl Change {
    /// What `viewer` sees of this change, if anything.
    #[must_use]
    pub fn seen_by(&self, viewer: Viewer<'_>) -> Option<PresenceDiff> {
        let Viewer::Visitor(key) = viewer else {
            return Some(self.diff.clone());
        };
        if self.visitor {
            return None;
        }
        if self.to.iter().any(|k| k == key) {
            return Some(self.diff.clone());
        }
        self.was_to.iter().any(|k| k == key).then(|| PresenceDiff {
            state: None,
            ..self.diff.clone()
        })
    }

    /// An entry `key` names leaving.
    fn gone(key: (String, String), slot: Slot) -> Self {
        Self {
            diff: PresenceDiff {
                account: key.0,
                device: key.1,
                state: None,
            },
            visitor: slot.visitor,
            to: Vec::new(),
            was_to: slot.to,
        }
    }
}

/// What a presence stream sends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Frame {
    /// Everyone present now, in place of all the stream sent before.
    Snapshot(Vec<PresenceDiff>),
    Change(PresenceDiff),
}

#[derive(Clone, Debug)]
struct Slot {
    seq: u64,
    state: Option<String>,
    at_ms: u64,
    to: Vec<String>,
    visitor: bool,
}

impl Slot {
    fn seen_by(&self, viewer: Viewer<'_>) -> bool {
        match viewer {
            Viewer::Member => true,
            Viewer::Visitor(key) => !self.visitor && self.to.iter().any(|k| k == key),
        }
    }
}

struct AppPresence {
    entries: BTreeMap<(String, String), Slot>,
    tx: broadcast::Sender<Change>,
}

impl AppPresence {
    fn new() -> Self {
        Self {
            entries: BTreeMap::new(),
            tx: broadcast::channel(256).0,
        }
    }

    /// Drops the stalest entry `which` admits, telling the streams if it was present; false
    /// when none is admitted.
    fn evict_stalest(&mut self, which: impl Fn(&Slot) -> bool) -> bool {
        let stalest = self
            .entries
            .iter()
            .filter(|(_, s)| which(s))
            .min_by_key(|(_, s)| s.at_ms)
            .map(|(k, _)| k.clone());
        let Some(k) = stalest else {
            return false;
        };
        if let Some(gone) = self.entries.remove(&k) {
            if gone.state.is_some() {
                let _n = self.tx.send(Change::gone(k, gone));
            }
        }
        true
    }
}

/// Every app's presence on this node.
#[derive(Default)]
pub struct Presence {
    apps: Mutex<HashMap<String, AppPresence>>,
}

impl Presence {
    /// Apply `u` received at `now_ms`.
    pub fn apply(&self, u: &Update, now_ms: u64) -> Applied {
        if u.state
            .as_ref()
            .is_some_and(|s| s.len() > 2 * MAX_STATE_BYTES)
            || u.to.len() > MAX_ADDRESSED
            || (u.visitor && !u.to.is_empty())
        {
            return Applied::Ignored;
        }
        let mut apps = self
            .apps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let app = apps.entry(u.app.clone()).or_insert_with(AppPresence::new);
        let key = (u.account.clone(), u.device.clone());
        match app.entries.get_mut(&key) {
            Some(slot) if u.seq < slot.seq => return Applied::Ignored,
            Some(slot) if u.seq == slot.seq => {
                // A heartbeat: the same statement again keeps it alive.
                if slot.state == u.state && slot.to == u.to {
                    slot.at_ms = now_ms;
                    return Applied::Refreshed;
                }
                return Applied::Ignored;
            }
            Some(_) => {}
            None if u.visitor => {
                let visitors = app.entries.values().filter(|s| s.visitor).count();
                if (visitors >= MAX_VISITOR_AUTHORS_PER_APP
                    || app.entries.len() >= MAX_AUTHORS_PER_APP)
                    && !app.evict_stalest(|s| s.visitor)
                {
                    return Applied::Ignored;
                }
            }
            None => {
                if app.entries.len() >= MAX_AUTHORS_PER_APP {
                    let _evicted = app.evict_stalest(|_| true);
                }
            }
        }
        let prev = app.entries.insert(
            key,
            Slot {
                seq: u.seq,
                state: u.state.clone(),
                at_ms: now_ms,
                to: u.to.clone(),
                visitor: u.visitor,
            },
        );
        let _n = app.tx.send(Change {
            diff: PresenceDiff {
                account: u.account.clone(),
                device: u.device.clone(),
                state: u.state.clone(),
            },
            visitor: u.visitor,
            to: u.to.clone(),
            was_to: prev.map(|p| p.to).unwrap_or_default(),
        });
        Applied::Changed
    }

    /// Drop every entry not refreshed since `now_ms - PRESENCE_TTL_MS`, and
    /// every app left with none and no listener.
    pub fn sweep(&self, now_ms: u64) {
        let mut apps = self
            .apps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for app in apps.values_mut() {
            let expired: Vec<(String, String)> = app
                .entries
                .iter()
                .filter(|(_, s)| {
                    s.at_ms + PRESENCE_TTL_MS <= now_ms || s.at_ms > now_ms + PRESENCE_TTL_MS
                })
                .map(|(k, _)| k.clone())
                .collect();
            for k in expired {
                if let Some(gone) = app.entries.remove(&k) {
                    if gone.state.is_some() {
                        let _n = app.tx.send(Change::gone(k, gone));
                    }
                }
            }
        }
        apps.retain(|_, a| !a.entries.is_empty() || a.tx.receiver_count() > 0);
    }

    /// Who in `app` is present to `viewer` now, and a receiver for what changes after (each
    /// change shown through [`Change::seen_by`]).
    pub fn subscribe(
        &self,
        app: &str,
        viewer: Viewer<'_>,
    ) -> (Vec<PresenceDiff>, broadcast::Receiver<Change>) {
        let mut apps = self
            .apps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let a = apps.entry(app.to_owned()).or_insert_with(AppPresence::new);
        (snapshot_of(a, viewer), a.tx.subscribe())
    }

    /// The next frame `viewer` sees of a stream of `app` that reads `rx`; a stream that missed
    /// changes gets everyone present again and goes on from there.
    pub async fn next(
        &self,
        app: &str,
        viewer: Viewer<'_>,
        rx: &mut broadcast::Receiver<Change>,
    ) -> Option<Frame> {
        loop {
            match rx.recv().await {
                Ok(change) => {
                    if let Some(seen) = change.seen_by(viewer) {
                        return Some(Frame::Change(seen));
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    let (now, fresh) = self.subscribe(app, viewer);
                    *rx = fresh;
                    return Some(Frame::Snapshot(now));
                }
                Err(RecvError::Closed) => return None,
            }
        }
    }

    /// Who in `app` is present to `viewer` now.
    pub fn snapshot(&self, app: &str, viewer: Viewer<'_>) -> Vec<PresenceDiff> {
        let apps = self
            .apps
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        apps.get(app)
            .map(|a| snapshot_of(a, viewer))
            .unwrap_or_default()
    }
}

fn snapshot_of(a: &AppPresence, viewer: Viewer<'_>) -> Vec<PresenceDiff> {
    a.entries
        .iter()
        .filter(|(_, s)| s.state.is_some() && s.seen_by(viewer))
        .map(|((account, device), s)| PresenceDiff {
            account: account.clone(),
            device: device.clone(),
            state: s.state.clone(),
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(account: &str, device: &str, seq: u64, state: Option<&str>) -> Update {
        Update {
            app: "app".into(),
            account: account.into(),
            device: device.into(),
            seq,
            state: state.map(str::to_owned),
            to: Vec::new(),
            visitor: false,
        }
    }

    fn visitor(key: &str, seq: u64, state: Option<&str>) -> Update {
        Update {
            visitor: true,
            ..up(&format!("visitor:{key}"), "link:l", seq, state)
        }
    }

    fn addressed(account: &str, seq: u64, state: Option<&str>, to: &[&str]) -> Update {
        Update {
            to: to.iter().map(|k| (*k).to_owned()).collect(),
            ..up(account, "d", seq, state)
        }
    }

    fn members(p: &Presence) -> Vec<PresenceDiff> {
        p.snapshot("app", Viewer::Member)
    }

    #[test]
    fn the_highest_seq_wins_and_a_retract_does_not_come_back() {
        let p = Presence::default();
        assert_eq!(Applied::Changed, p.apply(&up("a", "d", 2, Some("aa")), 0));
        assert_eq!(
            Applied::Ignored,
            p.apply(&up("a", "d", 1, Some("bb")), 1),
            "an older set"
        );
        assert_eq!(members(&p)[0].state.as_deref(), Some("aa"));
        assert_eq!(Applied::Changed, p.apply(&up("a", "d", 3, None), 2));
        assert!(members(&p).is_empty());
        assert_eq!(
            Applied::Ignored,
            p.apply(&up("a", "d", 2, Some("aa")), 3),
            "a replay of the old set"
        );
        assert!(members(&p).is_empty());
    }

    #[test]
    fn two_devices_of_one_account_are_two_entries() {
        let p = Presence::default();
        assert_eq!(
            Applied::Changed,
            p.apply(&up("a", "laptop", 1, Some("01")), 0)
        );
        assert_eq!(
            Applied::Changed,
            p.apply(&up("a", "phone", 1, Some("02")), 0)
        );
        assert_eq!(members(&p).len(), 2);
    }

    #[test]
    fn entries_expire_unless_refreshed() {
        let p = Presence::default();
        let (_now, mut rx) = p.subscribe("app", Viewer::Member);
        assert_eq!(Applied::Changed, p.apply(&up("a", "d", 1, Some("01")), 0));
        assert_eq!(Applied::Changed, p.apply(&up("b", "d", 1, Some("02")), 0));
        // A heartbeat (same seq, same state) keeps b alive.
        assert_eq!(
            Applied::Refreshed,
            p.apply(&up("b", "d", 1, Some("02")), 5_000)
        );
        p.sweep(PRESENCE_TTL_MS + 1);
        let left: Vec<String> = members(&p).into_iter().map(|d| d.account).collect();
        assert_eq!(left, vec!["b".to_owned()]);
        let mut seen = Vec::new();
        while let Ok(c) = rx.try_recv() {
            let d = c.seen_by(Viewer::Member).unwrap();
            seen.push((d.account, d.state));
        }
        assert!(seen.contains(&("a".to_owned(), None)), "{seen:?}");
    }

    #[tokio::test]
    async fn a_stream_that_missed_changes_gets_everyone_present_then_only_what_is_new() {
        let p = Presence::default();
        let _set = p.apply(&up("gone", "d", 1, Some("01")), 0);
        let (_now, mut rx) = p.subscribe("app", Viewer::Member);
        let _left = p.apply(&up("gone", "d", 2, None), 0);
        for seq in 0..300 {
            let _set = p.apply(&up("busy", "d", seq, Some("02")), 0);
        }
        let everyone = Frame::Snapshot(p.snapshot("app", Viewer::Member));
        assert_eq!(p.next("app", Viewer::Member, &mut rx).await, Some(everyone));
        let _set = p.apply(&up("new", "d", 1, Some("03")), 0);
        let Some(Frame::Change(change)) = p.next("app", Viewer::Member, &mut rx).await else {
            panic!("a change follows");
        };
        assert_eq!(change.account, "new");
    }

    #[test]
    fn a_full_app_evicts_the_stalest_author() {
        let p = Presence::default();
        for i in 0..MAX_AUTHORS_PER_APP {
            assert_eq!(
                Applied::Changed,
                p.apply(&up(&format!("a{i}"), "d", 1, Some("00")), i as u64)
            );
        }
        assert_eq!(
            Applied::Changed,
            p.apply(&up("new", "d", 1, Some("00")), 10_000)
        );
        let snap = members(&p);
        assert_eq!(snap.len(), MAX_AUTHORS_PER_APP);
        assert!(!snap.iter().any(|d| d.account == "a0"), "the stalest went");
        assert!(snap.iter().any(|d| d.account == "new"));
    }

    #[test]
    fn oversized_state_is_refused() {
        let p = Presence::default();
        let big = "00".repeat(MAX_STATE_BYTES + 1);
        assert_eq!(Applied::Ignored, p.apply(&up("a", "d", 1, Some(&big)), 0));
    }

    #[test]
    fn a_visitors_entry_is_shown_to_members_and_no_visitor() {
        let p = Presence::default();
        let (_now, mut rx) = p.subscribe("app", Viewer::Member);
        assert_eq!(Applied::Changed, p.apply(&visitor("k1", 1, Some("01")), 0));
        assert_eq!(members(&p).len(), 1);
        assert!(p.snapshot("app", Viewer::Visitor("k1")).is_empty());
        assert!(p.snapshot("app", Viewer::Visitor("k2")).is_empty());
        let c = rx.try_recv().unwrap();
        assert!(c.seen_by(Viewer::Member).is_some());
        assert!(c.seen_by(Viewer::Visitor("k2")).is_none());
        // A visitor addresses nobody.
        let mut to = visitor("k3", 1, Some("01"));
        to.to = vec!["k1".to_owned()];
        assert_eq!(Applied::Ignored, p.apply(&to, 0));
    }

    #[test]
    fn an_addressed_entry_reaches_its_visitors_who_see_it_leave_when_no_longer_addressed() {
        let p = Presence::default();
        let (_now, mut rx) = p.subscribe("app", Viewer::Visitor("k1"));
        assert_eq!(
            Applied::Changed,
            p.apply(&addressed("dee", 1, Some("01"), &["k1"]), 0)
        );
        assert_eq!(p.snapshot("app", Viewer::Visitor("k1")).len(), 1);
        assert!(p.snapshot("app", Viewer::Visitor("k2")).is_empty());
        assert_eq!(members(&p).len(), 1, "members see it as usual");
        let c = rx.try_recv().unwrap();
        assert_eq!(
            c.seen_by(Viewer::Visitor("k1")).unwrap().state.as_deref(),
            Some("01")
        );
        assert!(c.seen_by(Viewer::Visitor("k2")).is_none());
        // Addressed to k2 instead: k1 sees dee leave, k2 sees the new state.
        assert_eq!(
            Applied::Changed,
            p.apply(&addressed("dee", 2, Some("02"), &["k2"]), 1)
        );
        let c = rx.try_recv().unwrap();
        assert_eq!(c.seen_by(Viewer::Visitor("k1")).unwrap().state, None);
        assert_eq!(
            c.seen_by(Viewer::Visitor("k2")).unwrap().state.as_deref(),
            Some("02")
        );
        // A heartbeat must say the same `to`.
        assert_eq!(
            Applied::Ignored,
            p.apply(&addressed("dee", 2, Some("02"), &["k1"]), 2)
        );
        let too_many: Vec<String> = (0..=MAX_ADDRESSED).map(|n| format!("k{n}")).collect();
        let refs: Vec<&str> = too_many.iter().map(String::as_str).collect();
        assert_eq!(
            Applied::Ignored,
            p.apply(&addressed("eve", 1, Some("01"), &refs), 0)
        );
    }

    #[test]
    fn visitors_past_their_share_evict_the_stalest_visitor_never_a_member() {
        let p = Presence::default();
        assert_eq!(Applied::Changed, p.apply(&up("old", "d", 1, Some("00")), 0));
        for i in 0..MAX_VISITOR_AUTHORS_PER_APP {
            assert_eq!(
                Applied::Changed,
                p.apply(&visitor(&format!("v{i}"), 1, Some("00")), 1 + i as u64)
            );
        }
        assert_eq!(
            Applied::Changed,
            p.apply(&visitor("late", 1, Some("00")), 10_000)
        );
        let snap = members(&p);
        assert_eq!(snap.len(), 1 + MAX_VISITOR_AUTHORS_PER_APP);
        assert!(snap.iter().any(|d| d.account == "old"), "the member stays");
        assert!(
            !snap.iter().any(|d| d.account == "visitor:v0"),
            "the stalest visitor went"
        );
        assert!(snap.iter().any(|d| d.account == "visitor:late"));
    }

    #[test]
    fn a_full_app_of_members_has_no_room_for_a_visitor() {
        let p = Presence::default();
        for i in 0..MAX_AUTHORS_PER_APP {
            assert_eq!(
                Applied::Changed,
                p.apply(&up(&format!("a{i}"), "d", 1, Some("00")), i as u64)
            );
        }
        assert_eq!(
            Applied::Ignored,
            p.apply(&visitor("v", 1, Some("00")), 10_000)
        );
        assert_eq!(members(&p).len(), MAX_AUTHORS_PER_APP);
    }

    #[test]
    fn the_new_fields_stay_off_the_wire_when_empty() {
        let u = up("a", "d", 1, Some("01"));
        assert_eq!(
            serde_json::to_string(&u).unwrap(),
            r#"{"app":"app","account":"a","device":"d","seq":1,"state":"01"}"#,
            "what a node before `visitorPresence` sends and reads"
        );
        let old: Update = serde_json::from_str(
            r#"{"app":"app","account":"a","device":"d","seq":1,"state":"01"}"#,
        )
        .unwrap();
        assert_eq!(old, u);
    }
}
