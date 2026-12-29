//! Sweeping the segments of sealed files that no app references.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use super::{off_workers, Node};
use crate::backup::SegmentHash;
use crate::types::AppId;

/// How long a segment no app references stays before it is deleted: an upload's or a push's
/// segments reach a node before the entry that lists them.
pub const SEGMENT_GRACE: Duration = Duration::from_secs(24 * 60 * 60);
/// How often every node sweeps its segments.
pub const SWEEP_EVERY: Duration = Duration::from_secs(10 * 60);

/// Segments fetched at most per repair pass, one at a time: a pass moves at most 256 MiB.
pub(super) const REPAIR_PER_PASS: usize = 16;

/// How long a peer has to give a segment an entry just listed.
const LISTED_WAIT: Duration = Duration::from_secs(5);
/// How often such a segment is asked for, and the pause between: a peer that has not applied the
/// entry yet does not serve it.
const LISTED_TRIES: usize = 5;
const LISTED_PAUSE: Duration = Duration::from_millis(500);

/// The segments applied entries listed, by app, until this node looked whether it holds them.
#[derive(Default)]
pub(crate) struct NewlyListed {
    by_app: Mutex<BTreeMap<AppId, Vec<String>>>,
    added: Notify,
}

impl NewlyListed {
    pub(crate) fn add(&self, app: &AppId, hashes: Vec<String>) {
        let mut by_app = (self.by_app.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
        by_app.entry(app.clone()).or_default().extend(hashes);
        drop(by_app);
        self.added.notify_one();
    }

    /// Waits for entries to list new segments and takes them.
    pub(crate) async fn next(&self) -> BTreeMap<AppId, Vec<String>> {
        loop {
            let listed = std::mem::take(
                &mut *(self.by_app.lock()).unwrap_or_else(std::sync::PoisonError::into_inner),
            );
            if !listed.is_empty() {
                return listed;
            }
            self.added.notified().await;
        }
    }
}

/// The `listed` hashes not in `stored`, once each.
fn missing(listed: Vec<String>, stored: &HashSet<String>) -> HashSet<String> {
    listed.into_iter().filter(|h| !stored.contains(h)).collect()
}

/// Adds `hashes` to `wanted`, with each of `peers` not yet there to ask for them.
pub(super) fn want(
    wanted: &mut HashMap<String, Vec<String>>,
    hashes: HashSet<String>,
    peers: &[String],
) {
    for hash in hashes {
        let asked = wanted.entry(hash).or_default();
        for peer in peers {
            if !asked.contains(peer) {
                asked.push(peer.clone());
            }
        }
    }
}

/// Up to `max` of `wanted` that have a peer to ask: one with none cannot be fetched.
pub(super) fn to_fetch(
    wanted: HashMap<String, Vec<String>>,
    max: usize,
) -> Vec<(String, Vec<String>)> {
    (wanted.into_iter())
        .filter(|(_, peers)| !peers.is_empty())
        .take(max)
        .collect()
}

/// When each segment was first seen listed by no app, and which were written again while
/// stored; in memory only.
#[derive(Default)]
pub(super) struct Sweep {
    unreferenced: HashMap<String, Instant>,
    /// Segments with more than one writer: only the sweep may delete them.
    shared: HashSet<String>,
}

impl Sweep {
    /// Forgets when `hash` was first seen unlisted: a write restarts its grace.
    pub(super) fn forget(&mut self, hash: &str) {
        let _gone = self.unreferenced.remove(hash);
    }

    /// Records that `hash` was written while stored already.
    pub(super) fn share(&mut self, hash: &str) {
        let _new = self.shared.insert(hash.to_owned());
    }

    pub(super) fn is_shared(&self, hash: &str) -> bool {
        self.shared.contains(hash)
    }
}

/// Segments a body session or a pending entry holds, by the number of holders.
pub(super) type Pinned = Arc<Mutex<HashMap<String, usize>>>;

/// Keeps segments out of the sweep until it drops.
pub struct SegmentPin {
    pinned: Pinned,
    hashes: Vec<String>,
}

impl Drop for SegmentPin {
    fn drop(&mut self) {
        let mut pinned = self
            .pinned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for hash in &self.hashes {
            if let Some(n) = pinned.get_mut(hash) {
                *n -= 1;
                if *n == 0 {
                    let _gone = pinned.remove(hash);
                }
            }
        }
    }
}

impl Node {
    /// [`Self::repair_segments_up_to`] with `REPAIR_PER_PASS`.
    pub async fn repair_segments(&self) {
        self.repair_segments_up_to(REPAIR_PER_PASS).await;
    }

    /// Fetches, one at a time, up to `max` of the segments the apps hosted here list and this node
    /// lacks, from the other replicas of the apps that list them; records how many are missing.
    pub async fn repair_segments_up_to(&self, max: usize) {
        let stored = match off_workers(|| self.engine.list_segments()) {
            Ok(stored) => stored.into_iter().collect::<HashSet<_>>(),
            Err(e) => {
                warn!(error = %e, "the stored segments could not be listed");
                return;
            }
        };
        let apps: Vec<_> = self.sys(|s| s.apps.records.values().cloned().collect());
        // Peers by hash: the map's order is fresh each pass, so an unobtainable segment does not
        // hold the limit's places for good.
        let mut wanted: HashMap<String, Vec<String>> = HashMap::new();
        for app in apps {
            let Some(g) = self.replica_group(&app) else {
                continue;
            };
            let listed = g.read_local(|m, _| m.listed_segments().cloned().collect());
            want(
                &mut wanted,
                missing(listed, &stored),
                &self.other_replicas(&app),
            );
        }
        let (mut missed, mut repaired) = (wanted.len(), 0);
        for (hash, peers) in to_fetch(wanted, max) {
            // On disk since the listing (an upload's part): nothing to fetch.
            if self.local_segment(&hash).is_some() {
                missed -= 1;
                continue;
            }
            if self.segment_from(&hash, &peers).await.is_ok() {
                repaired += 1;
                missed -= 1;
            }
        }
        self.segments_missing
            .store(missed as u64, Ordering::Relaxed);
        if repaired > 0 || missed > 0 {
            info!(repaired, missed, "segment repair pass");
        }
    }

    /// Fetches the `listed` segments this node lacks: a push need not have reached it. One that no
    /// replica gives within `LISTED_TRIES` is left to the repair pass.
    pub(crate) async fn fetch_listed(&self, listed: BTreeMap<AppId, Vec<String>>) {
        let mut wanted: Vec<(String, Vec<String>)> = Vec::new();
        for (app_id, hashes) in listed {
            if let Some(app) = self.sys(|s| s.apps.records.get(&app_id).cloned()) {
                let peers = self.other_replicas(&app);
                wanted.extend(hashes.into_iter().map(|hash| (hash, peers.clone())));
            }
        }
        let mut silent = HashSet::new();
        for left in (0..LISTED_TRIES).rev() {
            let mut missed = Vec::new();
            if left == 0 {
                silent.clear();
            }
            for (hash, peers) in wanted {
                if !self.fetch_from_one(&hash, &peers, &mut silent).await {
                    missed.push((hash, peers));
                }
            }
            if missed.is_empty() || left == 0 {
                return;
            }
            wanted = missed;
            tokio::time::sleep(LISTED_PAUSE).await;
        }
    }

    /// Whether segment `hash` is settled: held here, listed no more, or given by one of `peers`.
    /// `silent` is [`Self::fetch_in_turn`]'s.
    async fn fetch_from_one(
        &self,
        hash: &str,
        peers: &[String],
        silent: &mut HashSet<String>,
    ) -> bool {
        let lacks = off_workers(|| !self.engine.has_segment(hash).unwrap_or(false));
        if !lacks || !self.holds_segment(hash) {
            return true;
        }
        self.fetch_in_turn(hash, peers, silent).await
    }

    /// Whether one of `peers` gave segment `hash`, kept here after. A peer that takes longer than
    /// [`LISTED_WAIT`] joins `silent`, whose nodes are not asked.
    pub(super) async fn fetch_in_turn(
        &self,
        hash: &str,
        peers: &[String],
        silent: &mut HashSet<String>,
    ) -> bool {
        for peer in peers {
            if silent.contains(peer) {
                continue;
            }
            match tokio::time::timeout(LISTED_WAIT, self.ask_segment(peer, hash)).await {
                Ok(Ok(Some(bytes))) => return self.keep_segment(hash, bytes).await.is_ok(),
                Ok(Ok(None) | Err(_)) => {}
                Err(_) => {
                    let _new = silent.insert(peer.clone());
                }
            }
        }
        false
    }

    /// [`Self::repair_segments`], ended when `stop` is cancelled.
    pub async fn repair_segments_until(&self, stop: &CancellationToken) {
        tokio::select! {
            () = stop.cancelled() => {}
            () = self.repair_segments() => {}
        }
    }

    /// Holds `hashes` out of the sweep until the returned pin drops.
    pub fn pin_segments(&self, hashes: &[String]) -> SegmentPin {
        let mut pinned = self
            .pinned_segments
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for hash in hashes {
            *pinned.entry(hash.clone()).or_default() += 1;
        }
        SegmentPin {
            pinned: Arc::clone(&self.pinned_segments),
            hashes: hashes.to_vec(),
        }
    }

    /// [`Self::sweep_segments_at`] now.
    pub fn sweep_segments(&self) {
        self.sweep_segments_at(Instant::now());
    }

    /// Deletes the stored segments no app hosted here lists, no undo needs
    /// (`held_for_undo`) and nothing pins, once unlisted for
    /// [`SEGMENT_GRACE`] since first seen so (the earliest `now` a sweep saw it unlisted at); a pin
    /// restarts that time, and a backup that waits to copy the segment only puts off its deletion.
    pub fn sweep_segments_at(&self, now: Instant) {
        let stored = match self.engine.list_segments() {
            Ok(stored) => stored,
            Err(e) => {
                warn!(error = %e, "the stored segments could not be listed");
                return;
            }
        };
        if self.apps.is_poisoned() {
            warn!("the hosted apps could not be read: segments not swept");
            return;
        }
        let for_undo = self.held_for_undo();
        let mut seen = self
            .segment_sweep
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let backups = self.held_for_backups();
        let mut held = 0_u64;
        let present: HashSet<&String> = stored.iter().collect();
        self.placed
            .retain(|h| present.contains(&h.to_owned()) && !self.holds_segment(h));
        seen.unreferenced.retain(|h, _| present.contains(h));
        for hash in &stored {
            let pinned = (self.pinned_segments.lock())
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .contains_key(hash);
            if pinned || for_undo.contains(hash) || self.holds_segment(hash) {
                let _gone = seen.unreferenced.remove(hash);
                continue;
            }
            // The earliest sweep that saw it unlisted, whatever order the sweeps' times came in:
            // a time later than a following sweep's would hold the segment back for good.
            let first = *seen
                .unreferenced
                .entry(hash.clone())
                .and_modify(|first| *first = (*first).min(now))
                .or_insert(now);
            if backups
                .as_ref()
                .is_none_or(|b| SegmentHash::parse(hash).is_some_and(|h| b.contains(&h)))
            {
                held += 1;
                continue;
            }
            if now.saturating_duration_since(first) < SEGMENT_GRACE {
                continue;
            }
            #[cfg(feature = "testing")]
            if let Some(then) = crate::testing::BEFORE_SEGMENT_DELETION.get(&self.config.data_dir) {
                then();
            }
            // Pinned meanwhile, by an undo's check: it stays, and a pin waits for this deletion.
            let pins =
                (self.pinned_segments.lock()).unwrap_or_else(std::sync::PoisonError::into_inner);
            if pins.contains_key(hash) {
                continue;
            }
            match self.disk().delete_segment(hash) {
                Ok(()) => {
                    let _gone = seen.unreferenced.remove(hash);
                    let _gone = seen.shared.remove(hash);
                }
                Err(e) => warn!(segment = %hash, error = %e, "segment not deleted"),
            }
        }
        self.backup_files.held.store(held, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_is_what_is_listed_and_not_stored_once_each() {
        let stored: HashSet<String> = ["a".to_owned()].into();
        let listed = vec!["a".to_owned(), "b".to_owned(), "b".to_owned()];
        assert_eq!(missing(listed, &stored), HashSet::from(["b".to_owned()]));
        assert!(missing(Vec::new(), &stored).is_empty());
    }

    fn set(hashes: &[&str]) -> HashSet<String> {
        hashes.iter().map(|h| (*h).to_owned()).collect()
    }

    #[test]
    fn a_segment_two_apps_list_is_asked_of_both_apps_replicas_once_each() {
        let mut wanted = HashMap::new();
        want(&mut wanted, set(&["h"]), &["a".to_owned(), "b".to_owned()]);
        want(&mut wanted, set(&["h"]), &["b".to_owned(), "c".to_owned()]);
        let mut peers = wanted.remove("h").unwrap();
        peers.sort();
        assert_eq!(peers, ["a", "b", "c"]);
    }

    #[test]
    fn segments_with_no_peer_to_ask_do_not_take_the_places_of_the_limit() {
        let mut wanted: HashMap<String, Vec<String>> = HashMap::new();
        for i in 0..100 {
            let _none = wanted.insert(format!("lonely{i}"), Vec::new());
        }
        for i in 0..16 {
            let _some = wanted.insert(format!("held{i}"), vec!["a".to_owned()]);
        }
        let picked = to_fetch(wanted, 16);
        assert_eq!(picked.len(), 16);
        assert!(picked.iter().all(|(_, peers)| !peers.is_empty()));
    }
}
