//! An in-memory node for tests: run groups, a row store, and the faults the library must survive.
//! A decision is atomic by cloning: a test keeps a clone and restores it to drop the decision.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use crate::host::{
    Budget, Caps, GroupInfo, GroupState, Host, Item, ItemState, Policy, Refusal, Room, StartSpec,
    Started, Units,
};

pub(crate) const MAX_ACTIVE_RUNS: u32 = 64; // active runs per app, group runs included
pub(crate) const MAX_STARTS_PER_CALL: u32 = 64; // group starts one invocation may make

#[derive(Clone, Debug)]
pub(crate) struct MockRun {
    pub spec: StartSpec,
    pub grant: Units,
    pub ended: bool,
    /// Flagged by a cancel; it ends through its final, as a node run does.
    pub cancelled: bool,
}

#[derive(Clone, Debug)]
pub(crate) struct MockGroup {
    pub policy: Policy,
    pub state: GroupState,
    pub runs: BTreeMap<(String, u32), MockRun>,
    /// The runs still going, so counting them never walks every run.
    pub live: BTreeSet<(String, u32)>,
    pub ended: Vec<Item>,
    pub used: Units,
    pub held: Units,
    pub end_ok: Option<bool>,
}

impl MockGroup {
    fn next_index(&self, label: &str) -> u32 {
        let range = (label.to_owned(), 0)..=(label.to_owned(), u32::MAX);
        self.runs
            .range(range)
            .next_back()
            .map_or(0, |((_, i), _)| i + 1)
    }

    fn active(&self) -> u32 {
        u32::try_from(self.live.len()).unwrap_or(u32::MAX)
    }
}

/// Counts of what decisions did, for bounds a test asserts.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub(crate) struct Stats {
    pub reads: std::cell::Cell<u64>,
    pub writes: u64,
    pub starts: u64,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct MockHost {
    pub rows: BTreeMap<Vec<u8>, Vec<u8>>,
    pub now_ms: u64,
    pub files: BTreeMap<String, Vec<u8>>,
    pub methods: BTreeMap<Option<String>, BTreeMap<String, Caps>>,
    pub pools: BTreeMap<String, u32>,
    pub groups: BTreeMap<String, MockGroup>,
    /// The runs the queue holds at once, as a small pool does; the room hint is what it has left.
    pub room_cap: Option<u32>,
    /// The next starts are refused with these, in order.
    pub refuse: VecDeque<Refusal>,
    /// Row writes the run may still make; past them a write is refused, as the host's limits do.
    pub writes_left: Option<u64>,
    /// The next group create is refused with this.
    pub refuse_group: Option<Refusal>,
    /// `(method, args)` the memo answers.
    pub memo: BTreeSet<(String, Vec<u8>)>,
    /// Result callbacks not yet delivered, in final order; a test delivers or drops each.
    pub outbox: VecDeque<(String, Item)>,
    /// App events emitted, in order.
    pub events: Vec<(String, serde_json::Value)>,
    pub counts: Stats,
    starts_this_call: u32,
    next_group: u64,
}

impl MockHost {
    /// A new invocation: the per-call start count starts again.
    pub fn new_call(&mut self) {
        self.starts_this_call = 0;
    }

    pub fn active(&self, group: &str) -> Vec<(String, u32)> {
        self.groups
            .get(group)
            .map_or_else(Vec::new, |g| g.live.iter().cloned().collect())
    }

    /// Ends every run flagged cancelled, as their finals would.
    pub fn end_cancelled(&mut self) {
        let flagged: Vec<(String, (String, u32))> = self
            .groups
            .iter()
            .flat_map(|(id, g)| {
                g.live
                    .iter()
                    .filter(|k| g.runs[*k].cancelled)
                    .map(move |k| (id.clone(), k.clone()))
            })
            .collect();
        for (group, key) in flagged {
            let item = self.end_run(&group, &key, ItemState::Cancelled, 0, Units::default());
            self.outbox.push_back((group, item));
        }
    }

    fn spend_write(&mut self) -> Result<(), Refusal> {
        if let Some(left) = &mut self.writes_left {
            *left = left.checked_sub(1).ok_or(Refusal::RunLimit)?;
        }
        self.counts.writes += 1;
        Ok(())
    }

    /// What a run was started with.
    pub fn spec(&self, group: &str, label: &str, index: u32) -> Option<&StartSpec> {
        let run = self
            .groups
            .get(group)?
            .runs
            .get(&(label.to_owned(), index))?;
        Some(&run.spec)
    }

    fn app_active(&self) -> u32 {
        self.groups.values().map(MockGroup::active).sum()
    }

    /// Ends an active run: settles its grant, gives it the group's next `seq` and queues its
    /// callback. Usage past the grant is cut to it, as the node charges.
    pub fn finish(
        &mut self,
        group: &str,
        label: &str,
        index: u32,
        state: ItemState,
        outputs: u32,
        usage: Units,
    ) -> Item {
        let item = self.end_run(group, &(label.to_owned(), index), state, outputs, usage);
        self.outbox.push_back((group.to_owned(), item.clone()));
        item
    }

    fn end_run(
        &mut self,
        group: &str,
        key: &(String, u32),
        state: ItemState,
        outputs: u32,
        usage: Units,
    ) -> Item {
        let g = self
            .groups
            .get_mut(group)
            .expect("a test ends a run of its own group");
        let run = g.runs.get_mut(key).expect("a test ends a run it started");
        assert!(!run.ended, "a run ends once");
        run.ended = true;
        let _was = g.live.remove(key);
        let charged = Units {
            fuel: usage.fuel.min(run.grant.fuel),
            wall_ms: usage.wall_ms.min(run.grant.wall_ms),
        };
        g.held = minus(g.held, run.grant);
        g.used = plus(g.used, charged);
        let item = Item {
            label: key.0.clone(),
            index: key.1,
            state,
            reason: (!state.ok()).then(|| format!("{state:?}").to_lowercase()),
            outputs: if state.ok() { outputs } else { 0 },
            usage: charged,
            seq: g.ended.len() as u64 + 1,
        };
        g.ended.push(item.clone());
        if g.state == GroupState::Cancelling && g.active() == 0 {
            g.state = GroupState::Ended;
            g.end_ok = Some(false);
        }
        item
    }

    fn cancel_where(&mut self, group: &str, label: Option<&str>) -> Result<(), Refusal> {
        let g = self.groups.get_mut(group).ok_or_else(no_group)?;
        for key in g.live.iter().filter(|k| label.is_none_or(|l| k.0 == l)) {
            if let Some(run) = g.runs.get_mut(key) {
                run.cancelled = true;
            }
        }
        Ok(())
    }
}

fn plus(a: Units, b: Units) -> Units {
    Units {
        fuel: a.fuel.saturating_add(b.fuel),
        wall_ms: a.wall_ms.saturating_add(b.wall_ms),
    }
}

fn minus(a: Units, b: Units) -> Units {
    Units {
        fuel: a.fuel.saturating_sub(b.fuel),
        wall_ms: a.wall_ms.saturating_sub(b.wall_ms),
    }
}

fn no_group() -> Refusal {
    Refusal::Other("NO_SUCH_GROUP".into())
}

fn not_open() -> Refusal {
    Refusal::Other("GROUP_NOT_OPEN".into())
}

impl Host for MockHost {
    fn read(&self, key: &[u8]) -> Option<Vec<u8>> {
        self.counts.reads.set(self.counts.reads.get() + 1);
        self.rows.get(key).cloned()
    }

    fn write(&mut self, key: &[u8], value: &[u8]) -> Result<(), Refusal> {
        self.spend_write()?;
        let _prev = self.rows.insert(key.to_vec(), value.to_vec());
        Ok(())
    }

    fn remove(&mut self, key: &[u8]) -> Result<(), Refusal> {
        self.spend_write()?;
        let _prev = self.rows.remove(key);
        Ok(())
    }

    fn now_ms(&self) -> u64 {
        self.now_ms
    }

    fn release_file(&self, path: &str) -> Option<Vec<u8>> {
        self.files.get(path).cloned()
    }

    fn methods(&self, module: Option<&str>) -> Option<BTreeMap<String, Caps>> {
        self.methods.get(&module.map(str::to_owned)).cloned()
    }

    fn pools(&self) -> BTreeMap<String, u32> {
        self.pools.clone()
    }

    fn create_group(&mut self, policy: &Policy) -> Result<String, Refusal> {
        if let Some(r) = self.refuse_group.take() {
            return Err(r);
        }
        self.next_group += 1;
        let id = format!("g{}", self.next_group);
        let group = MockGroup {
            policy: policy.clone(),
            state: GroupState::Open,
            runs: BTreeMap::new(),
            live: BTreeSet::new(),
            ended: Vec::new(),
            used: Units::default(),
            held: Units::default(),
            end_ok: None,
        };
        let _prev = self.groups.insert(id.clone(), group);
        Ok(id)
    }

    fn group(&self, group: &str) -> Option<GroupInfo> {
        let g = self.groups.get(group)?;
        Some(GroupInfo {
            state: g.state,
            started: u32::try_from(g.runs.len()).unwrap_or(u32::MAX),
            active: g.active(),
            ended: g.ended.len() as u64,
        })
    }

    fn end_group(&mut self, group: &str, ok: bool, _reason: &str) -> Result<(), Refusal> {
        let g = self.groups.get_mut(group).ok_or_else(no_group)?;
        if g.state != GroupState::Open {
            return Err(not_open());
        }
        if g.active() > 0 {
            return Err(Refusal::RunsActive);
        }
        g.state = GroupState::Ended;
        g.end_ok = Some(ok);
        Ok(())
    }

    fn cancel_group(&mut self, group: &str) -> Result<(), Refusal> {
        let g = self.groups.get_mut(group).ok_or_else(no_group)?;
        if g.state == GroupState::Ended {
            return Err(not_open());
        }
        g.state = GroupState::Cancelling;
        if g.active() == 0 {
            g.state = GroupState::Ended;
            g.end_ok = Some(false);
        }
        self.cancel_where(group, None)
    }

    fn cancel_label(&mut self, group: &str, label: &str) -> Result<(), Refusal> {
        self.cancel_where(group, Some(label))
    }

    fn start(&mut self, group: &str, spec: &StartSpec) -> Result<Started, Refusal> {
        if let Some(r) = self.refuse.pop_front() {
            return Err(r);
        }
        let app_active = self.app_active();
        let caps = self
            .methods
            .get(&spec.module)
            .and_then(|m| m.get(&spec.method))
            .copied()
            .ok_or_else(|| Refusal::Other("NOT_A_COMPUTE_METHOD".into()))?;
        let memo = spec.cache
            && self
                .memo
                .contains(&(spec.method.clone(), spec.args.clone()));
        let g = self.groups.get_mut(group).ok_or_else(no_group)?;
        if g.state != GroupState::Open {
            return Err(not_open());
        }
        if spec.index != g.next_index(&spec.label) {
            return Err(Refusal::IndexTaken);
        }
        let key = (spec.label.clone(), spec.index);
        let mut run = MockRun {
            spec: spec.clone(),
            grant: Units::default(),
            ended: false,
            cancelled: false,
        };
        if memo {
            run.ended = true;
            let item = Item {
                label: spec.label.clone(),
                index: spec.index,
                state: ItemState::Cached,
                reason: None,
                outputs: 1,
                usage: Units::default(),
                seq: g.ended.len() as u64 + 1,
            };
            g.ended.push(item.clone());
            let _prev = g.runs.insert(key, run);
            self.counts.starts += 1;
            return Ok(Started { cached: Some(item) });
        }
        let lowered = spec.limits.unwrap_or(caps);
        let unit = Units {
            fuel: lowered.fuel.min(caps.fuel),
            wall_ms: u64::from(lowered.wall_secs.min(caps.wall_secs)) * 1000,
        };
        let grant = match g.policy.max_usage {
            None => unit,
            Some(max) => {
                let left = minus(max, plus(g.used, g.held));
                Units {
                    fuel: unit.fuel.min(left.fuel),
                    wall_ms: unit.wall_ms.min(left.wall_ms / 1000 * 1000),
                }
            }
        };
        if grant.fuel == 0 || grant.wall_ms == 0 {
            return Err(Refusal::OverBudget);
        }
        if self.starts_this_call >= MAX_STARTS_PER_CALL {
            return Err(Refusal::TooManyStarts);
        }
        if app_active >= MAX_ACTIVE_RUNS {
            return Err(Refusal::NoRoom);
        }
        run.grant = grant;
        let _new = g.live.insert(key.clone());
        g.held = plus(g.held, grant);
        let _prev = g.runs.insert(key, run);
        self.starts_this_call += 1;
        self.counts.starts += 1;
        Ok(Started { cached: None })
    }

    fn list(&self, group: &str, after: u64, max: u32) -> Vec<Item> {
        let Some(g) = self.groups.get(group) else {
            return Vec::new();
        };
        let from = usize::try_from(after).unwrap_or(usize::MAX);
        g.ended
            .iter()
            .skip(from)
            .take(max as usize)
            .cloned()
            .collect()
    }

    fn budget(&self, group: &str) -> Option<Budget> {
        let g = self.groups.get(group)?;
        let max = g.policy.max_usage?;
        Some(Budget {
            max,
            left: minus(max, plus(g.used, g.held)),
        })
    }

    fn emit(&mut self, kind: &str, data: &serde_json::Value) -> Result<(), Refusal> {
        self.events.push((kind.to_owned(), data.clone()));
        Ok(())
    }

    fn room(&self, _pool: Option<&str>) -> Room {
        let free = MAX_ACTIVE_RUNS.saturating_sub(self.app_active());
        let queue = self
            .room_cap
            .map(|cap| cap.saturating_sub(self.app_active()));
        Room {
            runs: queue.map_or(free, |q| q.min(free)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPS: Caps = Caps {
        fuel: 100,
        memory_mib: 64,
        wall_secs: 10,
    };

    fn host() -> MockHost {
        let mut h = MockHost::default();
        let _prev = h
            .methods
            .insert(None, BTreeMap::from([("m".to_owned(), CAPS)]));
        h
    }

    fn spec(label: &str, index: u32) -> StartSpec {
        StartSpec {
            label: label.into(),
            index,
            method: "m".into(),
            ..StartSpec::default()
        }
    }

    fn group(h: &mut MockHost, max_usage: Option<Units>) -> String {
        h.create_group(&Policy {
            max_usage,
            ..Policy::default()
        })
        .unwrap()
    }

    const DONE: Units = Units {
        fuel: 10,
        wall_ms: 1000,
    };

    #[test]
    fn a_start_takes_the_next_index_of_its_label_only() {
        let mut h = host();
        let g = group(&mut h, None);
        assert!(h.start(&g, &spec("a", 0)).is_ok());
        assert_eq!(h.start(&g, &spec("a", 0)), Err(Refusal::IndexTaken));
        assert_eq!(h.start(&g, &spec("a", 2)), Err(Refusal::IndexTaken));
        assert!(h.start(&g, &spec("b", 0)).is_ok());
        assert!(h.start(&g, &spec("a", 1)).is_ok());
        assert_eq!(h.counts.starts, 3);
        assert_eq!(h.spec(&g, "a", 1), Some(&spec("a", 1)));
        assert!(h.group(&g).is_some_and(|i| i.started == 3 && i.active == 3));
    }

    #[test]
    fn finals_are_numbered_in_order_and_listed_in_pages() {
        let mut h = host();
        let g = group(&mut h, None);
        for i in 0..3 {
            let _s = h.start(&g, &spec("a", i)).unwrap();
        }
        let a = h.finish(&g, "a", 2, ItemState::Done, 1, DONE);
        let b = h.finish(&g, "a", 0, ItemState::Failed, 0, DONE);
        assert_eq!((a.seq, b.seq), (1, 2));
        assert_eq!(h.outbox.len(), 2);
        assert_eq!(h.list(&g, 0, 1), vec![a.clone()]);
        assert_eq!(h.list(&g, 1, 10), vec![b]);
        assert!(h.list(&g, 2, 10).is_empty());
        assert!(h.group(&g).is_some_and(|i| i.ended == 2 && i.active == 1));
    }

    #[test]
    fn a_start_past_the_active_runs_or_the_call_is_refused() {
        let mut h = host();
        let g = group(&mut h, None);
        for i in 0..MAX_STARTS_PER_CALL {
            let _s = h.start(&g, &spec("a", i)).unwrap();
        }
        assert_eq!(h.start(&g, &spec("a", 64)), Err(Refusal::TooManyStarts));
        h.new_call();
        assert_eq!(h.room(None), Room { runs: 0 });
        assert_eq!(h.start(&g, &spec("a", 64)), Err(Refusal::NoRoom));
    }

    #[test]
    fn the_room_hint_is_the_free_slots_or_the_queue_cap() {
        let mut h = host();
        let g = group(&mut h, None);
        let _s = h.start(&g, &spec("a", 0)).unwrap();
        assert_eq!(h.room(None).runs, MAX_ACTIVE_RUNS - 1);
        h.room_cap = Some(5);
        assert_eq!(h.room(None).runs, 4);
    }

    #[test]
    fn an_injected_refusal_refuses_the_next_start_once() {
        let mut h = host();
        let g = group(&mut h, None);
        h.refuse.push_back(Refusal::NoRoom);
        assert_eq!(h.start(&g, &spec("a", 0)), Err(Refusal::NoRoom));
        assert!(h.start(&g, &spec("a", 0)).is_ok());
    }

    #[test]
    fn a_budget_grants_what_is_left_and_settles_what_ran() {
        let mut h = host();
        let max = Units {
            fuel: 150,
            wall_ms: 60_000,
        };
        let g = group(&mut h, Some(max));
        let _s = h.start(&g, &spec("a", 0)).unwrap();
        assert_eq!(h.budget(&g).unwrap().left.fuel, 50);
        let _s = h.start(&g, &spec("a", 1)).unwrap();
        assert_eq!(h.budget(&g).unwrap().left.fuel, 0);
        assert_eq!(h.start(&g, &spec("a", 2)), Err(Refusal::OverBudget));
        let _i = h.finish(&g, "a", 0, ItemState::Done, 0, DONE);
        assert_eq!(h.budget(&g).unwrap().left.fuel, 90);
        let open = group(&mut h, None);
        assert_eq!(h.budget(&open), None);
    }

    #[test]
    fn a_memo_hit_ends_at_once_with_no_callback() {
        let mut h = host();
        let g = group(&mut h, None);
        let _new = h.memo.insert(("m".into(), b"x".to_vec()));
        let mut s = spec("a", 0);
        s.args = b"x".to_vec();
        s.cache = true;
        let hit = h.start(&g, &s).unwrap().cached.unwrap();
        assert_eq!((hit.state, hit.seq, hit.index), (ItemState::Cached, 1, 0));
        assert!(h.outbox.is_empty());
        assert_eq!(h.list(&g, 0, 10), vec![hit]);
        s.index = 1;
        s.cache = false;
        assert_eq!(h.start(&g, &s).unwrap().cached, None);
    }

    #[test]
    fn cancelled_runs_end_through_their_finals_and_then_the_group() {
        let mut h = host();
        let g = group(&mut h, None);
        let _s = h.start(&g, &spec("a", 0)).unwrap();
        let _s = h.start(&g, &spec("b", 0)).unwrap();
        h.cancel_label(&g, "a").unwrap();
        assert_eq!(h.active(&g).len(), 2);
        h.end_cancelled();
        assert_eq!(h.active(&g), vec![("b".to_owned(), 0)]);
        h.cancel_group(&g).unwrap();
        assert_eq!(h.group(&g).unwrap().state, GroupState::Cancelling);
        assert!(h.start(&g, &spec("a", 1)).is_err());
        h.end_cancelled();
        let ended = h.list(&g, 0, 10);
        assert!(ended.iter().all(|i| i.state == ItemState::Cancelled));
        assert_eq!((ended.len(), h.outbox.len()), (2, 2));
        assert_eq!(h.group(&g).unwrap().state, GroupState::Ended);
    }

    #[test]
    fn a_group_ends_only_with_no_active_run() {
        let mut h = host();
        let g = group(&mut h, None);
        let _s = h.start(&g, &spec("a", 0)).unwrap();
        assert_eq!(h.end_group(&g, true, ""), Err(Refusal::RunsActive));
        let _i = h.finish(&g, "a", 0, ItemState::Done, 0, DONE);
        h.end_group(&g, true, "").unwrap();
        assert_eq!(h.group(&g).unwrap().state, GroupState::Ended);
        assert!(h.end_group(&g, true, "").is_err());
        assert!(h.group("nope").is_none());
    }

    #[test]
    fn restoring_a_clone_drops_a_decision_whole() {
        let mut h = host();
        let g = group(&mut h, None);
        let before = h.clone();
        h.write(b"k", b"v").unwrap();
        let _s = h.start(&g, &spec("a", 0)).unwrap();
        assert_eq!(h.read(b"k"), Some(b"v".to_vec()));
        h = before;
        assert_eq!(h.read(b"k"), None);
        assert!(h.active(&g).is_empty());
        assert!(h.start(&g, &spec("a", 0)).is_ok());
    }

    #[test]
    fn rows_count_their_reads_and_writes() {
        let mut h = host();
        h.write(b"a", b"1").unwrap();
        h.write(b"b", b"2").unwrap();
        h.remove(b"a").unwrap();
        assert_eq!(h.read(b"a"), None);
        assert_eq!(h.read(b"b"), Some(b"2".to_vec()));
        assert_eq!((h.counts.writes, h.counts.reads.get()), (3, 2));
    }
}
