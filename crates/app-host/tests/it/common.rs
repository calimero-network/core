//! Fixtures every area's tests share: a directory that knows nothing, the standard
//! invocation, and hosts built over a given state.

use std::collections::BTreeMap;
use std::fmt::Debug;
use std::sync::Arc;

use calimero_app_host::{
    parse_blob_id, stored_key, Audience, Caller, ComputeCtx, Directory, Event, HostCore,
    HostDenied, Invocation, InvocationKind, OrgRole, Outcome, Status, TimerCtx, Usage,
    BLOB_REF_TAG, GENERATION,
};

/// A directory with no org, no teams and the app owned by `"owner"`.
pub(crate) struct NoDirectory;

impl Directory for NoDirectory {
    fn org(&self) -> Option<String> {
        None
    }
    fn app_owner(&self) -> String {
        "owner".to_owned()
    }
    fn org_role(&self, _account: &str) -> Option<OrgRole> {
        None
    }
    fn in_team(&self, _account: &str, _team: &str) -> bool {
        false
    }
    fn team_exists(&self, _team: &str) -> bool {
        false
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        Vec::new()
    }
}

/// An invocation of method `m` by account `ada` at term 3, sequence 42, entry time 1 s; a
/// timer tick carries [`timer_slot`].
pub(crate) fn inv(kind: InvocationKind) -> Invocation {
    Invocation {
        kind,
        method: "m".to_owned(),
        args: Vec::new(),
        caller: Caller::Account("ada".to_owned()),
        entry_ts_ms: 1_000,
        id_term: 3,
        id_seq: 42,
        seed: [7; 32],
        timer: (kind == InvocationKind::Timer).then(timer_slot),
        compute: None,
    }
}

/// The slot of a timer tick scheduled at 1 ms with no previous tick.
pub(crate) fn timer_slot() -> TimerCtx {
    TimerCtx {
        scheduled_ms: 1,
        previous_ms: None,
    }
}

/// Compute run `run_id` of `"owner"` that may read `inputs`.
pub(crate) fn compute_run(run_id: &str, inputs: &[&str]) -> ComputeCtx {
    ComputeCtx {
        run_id: run_id.to_owned(),
        owner: "owner".to_owned(),
        inputs: owned(inputs),
    }
}

/// A host core of app `"app"` over `state`, with [`NoDirectory`].
pub(crate) fn core_for(state: &BTreeMap<Vec<u8>, Vec<u8>>, inv: &Invocation) -> HostCore {
    HostCore::new(
        "app",
        Arc::new(state.clone()),
        0,
        inv.clone(),
        Arc::new(NoDirectory),
    )
    .unwrap()
}

/// [`core_for`] over empty state.
pub(crate) fn empty_host(inv: &Invocation) -> HostCore {
    core_for(&BTreeMap::new(), inv)
}

/// A compute run's invocation: [`inv`] of an action carrying `run`.
pub(crate) fn compute_inv(run: ComputeCtx) -> Invocation {
    Invocation {
        compute: Some(run),
        ..inv(InvocationKind::Action)
    }
}

/// Committed state holding `entries` under their stored keys.
pub(crate) fn base(entries: &[(&[u8], &[u8])]) -> BTreeMap<Vec<u8>, Vec<u8>> {
    entries
        .iter()
        .map(|(k, v)| (stored_key(GENERATION, k), v.to_vec()))
        .collect()
}

/// `n` as deterministic CBOR.
pub(crate) fn cbor(n: i64) -> Vec<u8> {
    calimero_cbor::to_vec(&n).unwrap()
}

/// An empty event `"e"` for everyone.
pub(crate) fn event() -> Event {
    Event {
        name: "e".to_owned(),
        data: Vec::new(),
        audience: Audience::All,
    }
}

/// A stored value that is only a `BlobRef` to `id`.
pub(crate) fn blob_ref(id: [u8; 32]) -> Vec<u8> {
    calimero_cbor::to_vec(&calimero_cbor::Value::Tag(
        BLOB_REF_TAG,
        Box::new(calimero_cbor::Value::Bytes(id.to_vec())),
    ))
    .unwrap()
}

/// [`blob_ref`] to a blob named by its hex id.
pub(crate) fn blob_ref_to(id: &str) -> Vec<u8> {
    blob_ref(parse_blob_id(id).unwrap())
}

/// Ends the run with `status`, no result and no usage.
pub(crate) fn finish(host: HostCore, status: Status) -> Outcome {
    host.finish(status, Vec::new(), Usage::default())
}

/// [`finish`] with `Ok`.
pub(crate) fn finish_ok(host: HostCore) -> Outcome {
    finish(host, Status::Ok)
}

/// Asserts the call was refused by policy.
pub(crate) fn denied<T: Debug>(result: Result<T, HostDenied>) {
    result.expect_err("expected HostDenied");
}

/// `items` as owned strings.
pub(crate) fn owned(items: &[&str]) -> Vec<String> {
    items.iter().map(|i| (*i).to_owned()).collect()
}
