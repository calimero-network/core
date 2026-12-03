//! Progress from three triggers that share one path: a run's result callback, the quiet timer,
//! and every library call. Each compares the run's records with the node's list of ended runs,
//! so a lost callback is found by the next trigger, and recording one twice changes nothing.

use crate::host::{Host, Item, ItemState};
use crate::machine::{plus, Run};
use crate::rows::{Meta, RowError, RunState, StepStatus};
use crate::wave::Decision;
use crate::{PipelineError, Pipelines};

pub const MAX_RECONCILE_PER_CALL: u32 = 256; // finals one decision records from the node's list
const ITEMS_UNREADABLE: &str = "ITEMS_UNREADABLE"; // a step whose settled bits cannot be read

impl Pipelines {
    /// The groups' result method: records `item` and moves its run on.
    pub fn on_result(
        &self,
        host: &mut impl Host,
        group: &str,
        item: &Item,
    ) -> Result<(), PipelineError> {
        let mut meta = self.meta(host)?;
        self.writable(&meta)?;
        let Some(mut run) = self.load(host, group)? else {
            return Ok(());
        };
        self.record(host, &mut run, item)?;
        let mut d = Decision::callback();
        self.progress(host, &mut meta, &mut run, &mut d)?;
        // Room this final freed may be what a held wave of another run waits for.
        let other = meta.waiting.iter().find(|id| **id != run.head.id).cloned();
        if let Some(mut waiting) = other.map(|id| self.load(host, &id)).transpose()?.flatten() {
            self.progress(host, &mut meta, &mut waiting, &mut d)?;
        }
        Ok(())
    }

    /// The quiet timer: reconciles and moves on every active run. A tick that finds nothing
    /// new writes nothing.
    pub fn drive(&self, host: &mut impl Host) -> Result<(), PipelineError> {
        let mut meta = self.meta(host)?;
        self.writable(&meta)?;
        let mut d = Decision::call();
        for id in meta.active.clone() {
            if let Some(mut run) = self.load(host, &id)? {
                self.progress(host, &mut meta, &mut run, &mut d)?;
            }
        }
        Ok(())
    }

    /// Reconcile, advance, then write what changed.
    pub(crate) fn progress(
        &self,
        host: &mut impl Host,
        meta: &mut Meta,
        run: &mut Run,
        d: &mut Decision,
    ) -> Result<(), PipelineError> {
        let before = meta.clone();
        if run.head.state == RunState::Running {
            self.reconcile(host, run)?;
            self.advance(host, meta, run, d)?;
        }
        self.save(host, run)?;
        if *meta != before {
            self.put_meta(host, meta)?;
        }
        Ok(())
    }

    /// Records the finals the run has not counted yet, from the node's list after `lw`.
    fn reconcile(&self, host: &mut impl Host, run: &mut Run) -> Result<(), RowError> {
        let ended = host.group(&run.head.id).map_or(0, |g| g.ended);
        if ended <= run.head.lw {
            return Ok(());
        }
        let page = host.list(&run.head.id, run.head.lw, MAX_RECONCILE_PER_CALL);
        for item in &page {
            self.record(host, run, item)?;
        }
        // The list is gapless from `lw`, so every final up to its last is now counted.
        if let Some(last) = page.last() {
            run.head.lw = run.head.lw.max(last.seq);
        }
        Ok(())
    }

    /// Counts one ended run once: its usage always, and while its step runs, its outcome.
    pub(crate) fn record(
        &self,
        host: &mut impl Host,
        run: &mut Run,
        item: &Item,
    ) -> Result<(), RowError> {
        let Some(mut step) = run.steps.get(&item.label).cloned() else {
            return Ok(());
        };
        if item.seq == run.head.lw + 1 {
            run.head.lw = item.seq;
        }
        let fresh = match self.settle_bit(host, &run.head.id, &item.label, item.index) {
            Ok(fresh) => fresh,
            // A step whose item rows cannot be read fails rather than count its runs again.
            Err(RowError::Corrupt) if step.status == StepStatus::Running => {
                self.fail_running(host, run, &item.label, ITEMS_UNREADABLE);
                return Ok(());
            }
            Err(RowError::Corrupt) => return Ok(()),
            Err(e) => return Err(e),
        };
        if !fresh {
            return Ok(());
        }
        step.usage = plus(step.usage, item.usage);
        run.head.usage = plus(run.head.usage, item.usage);
        if step.status == StepStatus::Running {
            step.finished += 1;
            let items = step.fan.items_of(item.index);
            if item.state.ok() {
                step.done += 1;
                step.outputs = step.outputs.saturating_add(item.outputs);
            } else {
                step.failed_items += items;
                let code = item.reason.clone().unwrap_or_else(|| reason_of(item.state));
                let _first = step.reason.get_or_insert(code);
            }
            if item.state == ItemState::Cached {
                step.cached_count += 1;
                step.cached_items += items;
            }
        }
        let _prev = run.steps.insert(item.label.clone(), step);
        self.settle_step(host, run, &item.label);
        Ok(())
    }
}

/// The code of an ended run the node gave no reason for.
fn reason_of(state: ItemState) -> String {
    match state {
        ItemState::Cancelled => "cancelled",
        ItemState::Dropped => "dropped",
        _ => "failed",
    }
    .to_owned()
}

#[cfg(test)]
mod tests {
    use crate::host::{GroupState, Host, ItemState};
    use crate::rows::{FanOut, RunState, StepStatus};
    use crate::testkit::{fan, Sim, USED};
    use crate::{FINISHED_PIPELINE_RUNS_KEPT, MAX_RECONCILE_PER_CALL};

    #[test]
    fn a_callback_settles_its_step_and_ends_the_run_and_its_group() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", FanOut::SINGLE)]);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        sim.deliver_all();
        let step = sim.step(&g, "a");
        assert_eq!(
            (step.status, step.finished, step.done, step.outputs),
            (StepStatus::Succeeded, 1, 1, 1)
        );
        let head = sim.head(&g);
        assert_eq!(
            (head.state, head.lw, head.usage),
            (RunState::Succeeded, 1, USED)
        );
        assert_eq!(sim.host.group(&g).unwrap().state, GroupState::Ended);
        let meta = sim.lib.meta(&sim.host).unwrap();
        assert!(meta.active.is_empty());
        assert_eq!(meta.finished, [g]);
    }

    #[test]
    fn a_repeated_callback_counts_once() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(2, 0))]);
        let item = sim.finish(&g, "a", 0, ItemState::Done);
        sim.host.outbox.push_back((g.clone(), item));
        sim.deliver_all();
        let step = sim.step(&g, "a");
        assert_eq!((step.finished, step.usage), (1, USED));
        assert_eq!(step.status, StepStatus::Running);
    }

    #[test]
    fn a_lost_callback_is_recorded_by_the_next_one() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(3, 0))]);
        let _i = sim.finish(&g, "a", 2, ItemState::Done);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        sim.lose();
        sim.deliver();
        let step = sim.step(&g, "a");
        assert_eq!((step.finished, sim.head(&g).lw), (2, 2));
    }

    #[test]
    fn a_lost_callback_is_recorded_by_the_tick() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", FanOut::SINGLE)]);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        sim.lose();
        assert_eq!(sim.step(&g, "a").finished, 0);
        sim.tick().unwrap();
        assert_eq!(sim.head(&g).state, RunState::Succeeded);
    }

    #[test]
    fn a_callback_dropped_whole_is_replayed_by_the_tick() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", FanOut::SINGLE)]);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        let snapshot = sim.host.clone();
        sim.deliver();
        sim.host = snapshot;
        let _lost = sim.host.outbox.pop_front();
        assert_eq!(sim.step(&g, "a").finished, 0);
        sim.tick().unwrap();
        sim.tick().unwrap();
        let step = sim.step(&g, "a");
        assert_eq!((step.finished, step.status), (1, StepStatus::Succeeded));
    }

    #[test]
    fn a_tick_records_a_bounded_page_and_the_next_tick_the_rest() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(300, 0))]);
        for i in 0..300 {
            if i >= crate::mock::MAX_ACTIVE_RUNS {
                sim.start(&g, "a", i);
            }
            let _i = sim.finish(&g, "a", i, ItemState::Done);
            sim.lose();
        }
        sim.tick().unwrap();
        assert_eq!(sim.step(&g, "a").finished, MAX_RECONCILE_PER_CALL);
        assert_eq!(sim.head(&g).lw, u64::from(MAX_RECONCILE_PER_CALL));
        sim.tick().unwrap();
        assert_eq!(sim.head(&g).state, RunState::Succeeded);
    }

    #[test]
    fn a_tick_that_finds_nothing_writes_nothing() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(2, 0))]);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        sim.deliver_all();
        let writes = sim.host.counts.writes;
        sim.tick().unwrap();
        assert_eq!(sim.host.counts.writes, writes);
    }

    #[test]
    fn a_failure_with_no_allowance_fails_the_step_with_its_reason_and_cancels_the_rest() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(3, 0))]);
        let _i = sim.finish(&g, "a", 1, ItemState::Failed);
        sim.deliver_all();
        assert!(sim.host.active(&g).is_empty());
        sim.deliver_all();
        let step = sim.step(&g, "a");
        assert_eq!(
            (step.status, step.reason.as_deref()),
            (StepStatus::Failed, Some("failed"))
        );
        assert_eq!(sim.head(&g).state, RunState::Failed);
    }

    #[test]
    fn failures_past_an_allowance_fail_the_step_as_too_many() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(4, 1))]);
        let _i = sim.finish(&g, "a", 0, ItemState::Failed);
        sim.deliver_all();
        assert_eq!(sim.host.active(&g).len(), 3);
        let _i = sim.finish(&g, "a", 1, ItemState::Failed);
        sim.deliver_all();
        let step = sim.step(&g, "a");
        assert_eq!(step.status, StepStatus::Failed);
        assert_eq!(step.reason.as_deref(), Some("TOO_MANY_FAILURES"));
    }

    #[test]
    fn failures_within_the_allowance_succeed_with_failures() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(3, 1))]);
        let _i = sim.finish(&g, "a", 0, ItemState::Failed);
        let _i = sim.finish(&g, "a", 1, ItemState::Done);
        let _i = sim.finish(&g, "a", 2, ItemState::Cached);
        sim.deliver_all();
        let step = sim.step(&g, "a");
        assert_eq!(step.status, StepStatus::Succeeded);
        assert_eq!(
            (
                step.failed_items,
                step.done,
                step.cached_count,
                step.cached_items
            ),
            (1, 2, 1, 1)
        );
        assert_eq!(sim.head(&g).state, RunState::SucceededWithFailures);
    }

    #[test]
    fn a_batch_failure_counts_every_item_it_carried() {
        let mut sim = Sim::new();
        let batched = FanOut {
            total: 2,
            items: 5,
            batch: 3,
            allowed: 3,
        };
        let g = sim.open_running(&[("a", batched)]);
        let _i = sim.finish(&g, "a", 1, ItemState::Failed);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        sim.deliver_all();
        let step = sim.step(&g, "a");
        assert_eq!((step.failed_items, step.status), (2, StepStatus::Succeeded));
    }

    #[test]
    fn a_final_after_its_step_settled_adds_its_usage_only() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(2, 0))]);
        let mut settled = sim.step(&g, "a");
        settled.status = StepStatus::Failed;
        sim.lib.put_step(&mut sim.host, &g, "a", &settled).unwrap();
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        sim.deliver_all();
        let late = sim.step(&g, "a");
        assert_eq!(
            (late.status, late.finished, late.done),
            (StepStatus::Failed, 0, 0)
        );
        assert_eq!((late.usage, sim.head(&g).usage), (USED, USED));
    }

    #[test]
    fn fail_fast_stops_the_run_at_the_first_failed_step() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", FanOut::SINGLE), ("b", fan(2, 0))]);
        let mut head = sim.head(&g);
        head.fail_fast = true;
        sim.lib.put_head(&mut sim.host, &head).unwrap();
        let _i = sim.finish(&g, "a", 0, ItemState::Failed);
        sim.deliver();
        assert!(sim.head(&g).stopping);
        assert!(sim.all_flagged(&g));
        sim.deliver_all();
        let b = sim.step(&g, "b");
        assert_eq!(
            (b.status, b.reason.as_deref()),
            (StepStatus::Failed, Some("cancelled"))
        );
        assert_eq!(sim.head(&g).state, RunState::Failed);
    }

    #[test]
    fn a_cancelled_run_stops_pending_steps_and_ends_cancelled() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(1, 0))]);
        let mut head = sim.head(&g);
        head.cancel_requested = true;
        head.steps.push("b".into());
        sim.lib.put_head(&mut sim.host, &head).unwrap();
        sim.host.cancel_group(&g).unwrap();
        sim.deliver_all();
        assert_eq!(sim.step(&g, "b").status, StepStatus::Cancelled);
        assert_eq!(sim.head(&g).state, RunState::Cancelled);
    }

    #[test]
    fn a_run_ends_even_when_the_node_already_ended_its_group() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", FanOut::SINGLE)]);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        sim.lose();
        sim.host.groups.get_mut(&g).unwrap().state = GroupState::Ended;
        sim.tick().unwrap();
        assert_eq!(sim.head(&g).state, RunState::Succeeded);
    }

    #[test]
    fn a_callback_for_a_dropped_record_or_an_unknown_step_is_ignored() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(2, 0))]);
        let mut item = sim.finish(&g, "a", 0, ItemState::Done);
        let _lost = sim.host.outbox.pop_front();
        let writes = sim.host.counts.writes;
        sim.decide(|lib, host| lib.on_result(host, "gone", &item))
            .unwrap();
        assert_eq!(sim.host.counts.writes, writes);
        item.label = "nope".into();
        sim.decide(|lib, host| lib.on_result(host, &g, &item))
            .unwrap();
        assert_eq!(sim.step(&g, "a").finished, 1);
    }

    #[test]
    fn the_oldest_finished_record_is_dropped_past_the_window() {
        let mut sim = Sim::new();
        let mut ids = Vec::new();
        for _ in 0..=FINISHED_PIPELINE_RUNS_KEPT {
            let g = sim.open_running(&[("a", FanOut::SINGLE)]);
            let _i = sim.finish(&g, "a", 0, ItemState::Done);
            sim.deliver_all();
            ids.push(g);
        }
        let meta = sim.lib.meta(&sim.host).unwrap();
        assert_eq!(meta.finished.len(), FINISHED_PIPELINE_RUNS_KEPT);
        assert_eq!(meta.finished.front(), ids.get(1));
        assert!(sim.lib.head(&sim.host, &ids[0]).unwrap().is_none());
        assert!(sim.lib.step(&sim.host, &ids[0], "a").unwrap().is_none());
        let rows_per_run = 3; // head, step, one bitmap chunk
        assert_eq!(
            sim.host.rows.len(),
            1 + rows_per_run * FINISHED_PIPELINE_RUNS_KEPT
        );
    }

    #[test]
    fn an_older_library_records_nothing_and_a_newer_one_resumes() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", FanOut::SINGLE)]);
        let mut meta = sim.lib.meta(&sim.host).unwrap();
        let newer = crate::Pipelines::with_format("p", crate::rows::FORMAT + 1);
        newer.put_meta(&mut sim.host, &mut meta).unwrap();
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        let (group, item) = sim.host.outbox.pop_front().unwrap();
        let refused = sim.decide(|lib, host| lib.on_result(host, &group, &item));
        assert_eq!(refused.unwrap_err().code, "UNSUPPORTED_FORMAT");
        assert_eq!(sim.step(&g, "a").finished, 0);
        sim.lib = newer;
        sim.tick().unwrap();
        assert_eq!(sim.step(&g, "a").finished, 1);
    }

    #[test]
    fn a_final_without_a_reason_fails_its_step_with_its_state() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", FanOut::SINGLE)]);
        let mut item = sim.finish(&g, "a", 0, ItemState::Dropped);
        let _queued = sim.host.outbox.pop_front();
        item.reason = None;
        sim.decide(|lib, host| lib.on_result(host, &g, &item))
            .unwrap();
        assert_eq!(sim.step(&g, "a").reason.as_deref(), Some("dropped"));
    }

    #[test]
    fn a_bitmap_of_a_newer_format_drops_the_decision_whole() {
        let mut sim = Sim::new();
        let g = sim.open_running(&[("a", fan(2, 0))]);
        let key = format!("p/bits/{g}/a/0").into_bytes();
        let mut newer = (crate::rows::FORMAT + 1).to_be_bytes().to_vec();
        newer.extend([0; 512]);
        let _prev = sim.host.rows.insert(key, newer);
        let _i = sim.finish(&g, "a", 0, ItemState::Done);
        let (group, item) = sim.host.outbox.pop_front().unwrap();
        let failed = sim.decide(|lib, host| lib.on_result(host, &group, &item));
        assert_eq!(failed.unwrap_err().code, "UNSUPPORTED_FORMAT");
        assert_eq!(sim.step(&g, "a").finished, 0);
        assert_eq!(sim.head(&g).lw, 0);
    }
}
