//! The file holds of compute runs: the pins its inputs keep on the app's sealed files, and when
//! a sweep is due.

use std::collections::BTreeMap;

use calimero_log::StateTx;

use super::parse_hex32;
use super::runs::RunInputRef;
use crate::app::AppMachine;

impl AppMachine {
    #[allow(dead_code)] // the compute-run start reads its inputs through it
    /// The marks of `ids` as the app's sealed files hold them; none when one is not held.
    pub(super) fn file_refs<'a>(
        &self,
        ids: impl IntoIterator<Item = &'a String>,
    ) -> Option<Vec<RunInputRef>> {
        let blobs = &self.state.component.blobs.records;
        ids.into_iter()
            .map(|id| {
                let record = blobs.get(&parse_hex32(id)?)?;
                let seal = Some(&record.file).filter(|f| !f.log)?;
                Some(RunInputRef {
                    id: id.clone(),
                    size: record.size,
                    sha256: hex::encode(&seal.sha256.0),
                })
            })
            .collect()
    }

    #[allow(dead_code)] // a run's inputs are pinned through it
    /// Adds `delta` references to each distinct file in `ids`.
    pub(super) fn pin_files<'a>(
        &mut self,
        tx: &mut StateTx<'_>,
        ids: impl IntoIterator<Item = &'a String>,
        delta: i64,
        ts_ms: u64,
    ) {
        let mut deltas = BTreeMap::new();
        for id in ids.into_iter().filter_map(|i| parse_hex32(i)) {
            *deltas.entry(id).or_insert(0) += delta;
        }
        self.state.component.blobs.count(tx, &deltas, ts_ms);
    }

    /// The least time from the last sweep to the next.
    #[must_use]
    pub fn sweep_every_ms(&self) -> u64 {
        if self.state.component.head.releasing.is_empty() {
            super::SWEEP_EVERY_MS
        } else {
            super::RELEASE_EVERY_MS
        }
    }

    /// Whether a sweep at `now_ms` would release an idle blob or an open job's life whose time came, a job's rows or a slimmed job row,
    /// and the last sweep was
    /// [`super::SWEEP_EVERY_MS`] ago, or [`super::RELEASE_EVERY_MS`] while ended jobs are left to release.
    #[must_use]
    pub fn sweep_due(&self, now_ms: u64) -> bool {
        let c = &self.state.component;
        c.head.last_sweep_ms.saturating_add(self.sweep_every_ms()) <= now_ms
            && (c.blobs.idle_due(now_ms)
                || self.job_expiry_due(now_ms)
                || !c.head.releasing.is_empty()
                || c.head
                    .kept_files
                    .first()
                    .is_some_and(|(at, _)| *at <= now_ms)
                || c.head
                    .slim_jobs
                    .first()
                    .is_some_and(|(at, _)| *at <= now_ms))
    }
}
