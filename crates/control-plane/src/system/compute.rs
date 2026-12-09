//! System commands for the compute queue and file-byte charges.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of
//! [`apply`] is one call to a function of its own, in the order of the arms.
//! `AcquireRun` answers its refusals as codes in its result
//! (`acquire_refused`), not as a [`Rejection`].
//! The `SystemState` queries only this area calls are in its `impl SystemState` block.
//!
//! This area owns its tables ([`Compute`]): the compute runs queued or granted and their counters.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;

/// The compute area's tables. [`SystemState`] holds them flattened (`compute`), so the state's rows
/// and its JSON are what they were when these were its own fields: each keeps its row name.
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Compute {
    /// The compute runs queued or granted, by app and run id.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    #[serde(rename = "compute")]
    pub runs: TrackedMap<AppId, BTreeMap<String, RunSlot>>,
    /// The `seq` the next queued run gets.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub next_run_seq: Tracked<u64>,
    /// When each payer last got a place, as a count of grants: free places go to the payer
    /// served longest ago. Only payers that still have runs are kept.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub run_served: TrackedMap<String, u64>,
    /// Places granted so far, the clock of `run_served`.
    #[serde(default, skip_serializing_if = "rows::skip::zero")]
    pub run_grants: Tracked<u64>,
    /// The last run ids released per app, oldest first.
    #[serde(default, skip_serializing_if = "rows::skip::empty_map")]
    pub released_runs: TrackedMap<AppId, VecDeque<String>>,
}

impl Compute {
    /// Read `store`: each field as it holds it ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.runs = TrackedMap::load(store, "compute");
        self.next_run_seq = Tracked::load(store, "next_run_seq");
        self.run_served = TrackedMap::load(store, "run_served");
        self.run_grants = Tracked::load(store, "run_grants");
        self.released_runs = TrackedMap::load(store, "released_runs");
    }

    /// Hand what changed to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.runs.flush("compute", store);
        self.next_run_seq.flush("next_run_seq", store);
        self.run_served.flush("run_served", store);
        self.run_grants.flush("run_grants", store);
        self.released_runs.flush("released_runs", store);
    }

    /// Every row of these fields, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.runs.write_all("compute", out);
        self.next_run_seq.write("next_run_seq", out);
        self.run_served.write_all("run_served", out);
        self.run_grants.write("run_grants", out);
        self.released_runs.write_all("released_runs", out);
    }
}

/// Judge the proof a command of this area carries ([`super::authorize`]):
/// none carries one.
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    let _ = (proofs, cmd);
    Ok(None)
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::ChargeFileBytes { app_id, delta } => charge_file_bytes(state, &app_id, delta),
        SystemCmd::AcquireRun {
            app,
            run,
            payer,
            fuel,
            memory_mib,
            pool: named_pool,
        } => acquire_run(state, app, run, payer, fuel, memory_mib, named_pool),
        SystemCmd::ReleaseRun { app, run } => release_run(state, &app, run),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached compute::apply"),
    }
}

/// Charge (or, with a negative `delta`, refund) an app's file bytes; a charge
/// stays within its payer's file-byte quota.
fn charge_file_bytes(
    state: &mut SystemState,
    app_id: &str,
    delta: i64,
) -> Result<Value, Rejection> {
    let app = state.apps.records.get(app_id).ok_or(NO_SUCH_APP)?;
    let held = state.apps.app_file_bytes.get(app_id).copied().unwrap_or(0);
    let now = if delta >= 0 {
        let payer = crate::usage::payer(app);
        if state
            .file_bytes(&payer)
            .saturating_add(delta.unsigned_abs())
            > state.payer_quotas(&payer).2
        {
            return Err(Rejection::quota("file bytes"));
        }
        held.saturating_add(delta.unsigned_abs())
    } else {
        held.saturating_sub(delta.unsigned_abs())
    };
    state.set_app_file_bytes(app_id, now);
    Ok(json!({ "fileBytes": now }))
}

/// Queue a compute run (once: a known run is answered as it stands) and run
/// the grant pass; answer whether it is granted, queued or refused.
fn acquire_run(
    state: &mut SystemState,
    app: AppId,
    run: String,
    payer: String,
    fuel: u64,
    memory_mib: u32,
    named_pool: Option<String>,
) -> Result<Value, Rejection> {
    let Some(record) = state.apps.records.get(&app) else {
        return Ok(acquire_refused(RUN_NO_SUCH_APP, false));
    };
    if state.run_slot(&app, &run).is_none() {
        let pool = match named_pool {
            Some(name) => state.named_pool_for(name, memory_mib),
            None => state.pool_for(memory_mib),
        };
        let app_payer = crate::usage::payer(record);
        let refusal = acquire_refusal(state, &app, &run, &app_payer, &payer, fuel, pool.is_some());
        if let Some((code, retryable)) = refusal {
            return Ok(acquire_refused(code, retryable));
        }
        let seq = *state.compute.next_run_seq;
        *state.compute.next_run_seq += 1;
        let _prev = state.compute.runs.entry(app.clone()).or_default().insert(
            run.clone(),
            RunSlot {
                payer,
                fuel,
                seq,
                granted: false,
                refused: false,
                pool: pool.unwrap_or_default(),
            },
        );
        state.grant_runs();
    }
    let slot = state.run_slot(&app, &run);
    if slot.is_some_and(|slot| slot.refused) {
        return Ok(acquire_refused(RUN_FUEL_OVER_QUOTA, false));
    }
    let granted = slot.is_some_and(|slot| slot.granted);
    Ok(json!({
        "state": if granted { "granted" } else { "queued" },
        "code": null,
        "retryable": false,
    }))
}

/// Why a new run is not queued, as `(code, retryable)`, judged in this order:
/// the payer is not the app's, its fuel passes a run's most or the payer's
/// quota, no pool fits it, its id was released before, or the app's queue is full.
fn acquire_refusal(
    state: &SystemState,
    app: &str,
    run: &str,
    app_payer: &str,
    payer: &str,
    fuel: u64,
    fits_a_pool: bool,
) -> Option<(&'static str, bool)> {
    if payer != app_payer {
        Some((RUN_NOT_PAYER, true))
    } else if fuel > crate::limits::MAX_COMPUTE_FUEL {
        Some((RUN_FUEL_OVER_MAX, false))
    } else if fuel > state.payer_quotas(payer).1 {
        Some((RUN_FUEL_OVER_QUOTA, false))
    } else if !fits_a_pool {
        Some((RUN_NO_POOL, false))
    } else if state
        .compute
        .released_runs
        .get(app)
        .is_some_and(|released| released.iter().any(|id| id == run))
    {
        Some((RUN_RELEASED, false))
    } else if state.compute.runs.get(app).map_or(0, BTreeMap::len) >= crate::limits::MAX_ACTIVE_RUNS
    {
        Some((RUN_APP_QUEUE_FULL, true))
    } else {
        None
    }
}

/// Release a run's slot (a run never queued is released too), remember its
/// id among the app's last [`RELEASED_RUNS_KEPT`], and run the grant pass.
fn release_run(state: &mut SystemState, app: &str, run: String) -> Result<Value, Rejection> {
    if !state.apps.records.contains_key(app) {
        return Ok(json!({ "released": false }));
    }
    let released = state
        .compute
        .runs
        .get_mut(app)
        .is_some_and(|slots| slots.remove(&run).is_some());
    let ring = state
        .compute
        .released_runs
        .entry(app.to_owned())
        .or_default();
    if !ring.contains(&run) {
        ring.push_back(run);
    }
    while ring.len() > RELEASED_RUNS_KEPT {
        let _old = ring.pop_front();
    }
    if released {
        if state.compute.runs.get(app).is_some_and(BTreeMap::is_empty) {
            let _gone = state.compute.runs.remove(app);
        }
        state.grant_runs();
    }
    Ok(json!({ "released": released }))
}

impl SystemState {
    /// `name` when the cluster defines that pool and a run of `memory_mib` fits it.
    fn named_pool_for(&self, name: String, memory_mib: u32) -> Option<String> {
        named_pool_for(&self.fleet.pools, name, memory_mib)
    }
}
