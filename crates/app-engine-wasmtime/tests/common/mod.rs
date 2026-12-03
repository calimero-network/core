//! What every test binary of this crate (and `benches/guest_memory.rs`) builds its runs
//! from: the guests under `tests/guests/`, an engine, a host core, and the assertions on an
//! outcome.

// Each test binary uses a different part of this module.
#![allow(dead_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use calimero_app_build::{build_in_repo_cache, BuiltApp};
use calimero_app_engine_wasmtime::WasmtimeEngine;
use calimero_app_host::{
    Caller, Directory, HostCore, Invocation, InvocationKind, OrgRole, Outcome, Status, TrapKind,
};

/// The time every run is entered at.
pub const ENTRY_TS_MS: u64 = 1_700_000_000_123;
/// The key the tests' engines authenticate their cache with.
pub const CACHE_KEY: [u8; 32] = [5; 32];

/// The guest crate `tests/guests/<name>` as a component, from the repository's component
/// cache: compiled once, then read by every test process.
pub fn guest(name: &str) -> Vec<u8> {
    built(&format!("tests/guests/{name}")).app.component
}

/// The app crate at `dir` (relative to this crate), built through the repository's cache.
pub fn built(dir: &str) -> BuiltApp {
    let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join(dir);
    build_in_repo_cache(&dir).unwrap_or_else(|e| panic!("build {}: {e}", dir.display()))
}

/// A replica engine caching under `cache_dir`.
pub fn engine(cache_dir: &Path) -> WasmtimeEngine {
    WasmtimeEngine::new(cache_dir.to_path_buf(), &CACHE_KEY).expect("engine")
}

/// The org `acme`, owned by `owner`, with no members or teams. With `panic_on_org`, asking
/// for the org panics, as a broken host would.
#[derive(Default)]
pub struct TestDirectory {
    pub panic_on_org: bool,
}

impl Directory for TestDirectory {
    fn org(&self) -> Option<String> {
        assert!(!self.panic_on_org, "directory blew up");
        Some("acme".to_owned())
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

/// `alice` invoking `method` of `app-1` with `args`.
pub fn invocation(kind: InvocationKind, method: &str, args: &[u8]) -> Invocation {
    Invocation {
        kind,
        method: method.to_owned(),
        args: args.to_vec(),
        caller: Caller::Account("alice".to_owned()),
        entry_ts_ms: ENTRY_TS_MS,
        id_term: 1,
        id_seq: 1,
        seed: [7; 32],
        timer: None,
        compute: None,
    }
}

/// The host core of `inv` on app `app-1` holding `state`, under `directory`.
pub fn host_in(
    inv: Invocation,
    state: BTreeMap<Vec<u8>, Vec<u8>>,
    directory: TestDirectory,
) -> HostCore {
    HostCore::new("app-1", Arc::new(state), 1, inv, Arc::new(directory)).expect("valid invocation")
}

/// The host core of `inv` on app `app-1` holding `state`.
pub fn host_over(inv: Invocation, state: BTreeMap<Vec<u8>, Vec<u8>>) -> HostCore {
    host_in(inv, state, TestDirectory::default())
}

/// The host core of `inv` on an empty app.
pub fn host_of(inv: Invocation) -> HostCore {
    host_over(inv, BTreeMap::new())
}

/// `alice` invoking `method` with `args` on an empty app.
pub fn host(kind: InvocationKind, method: &str, args: &[u8]) -> HostCore {
    host_of(invocation(kind, method, args))
}

/// The kind of trap a run ended with, if it trapped.
pub fn trap_kind(outcome: &Outcome) -> Option<TrapKind> {
    match &outcome.status {
        Status::Trap { kind, .. } => Some(*kind),
        _ => None,
    }
}

/// Fails unless the run ended `Ok`.
#[track_caller]
pub fn assert_ok(outcome: &Outcome) {
    assert_eq!(outcome.status, Status::Ok, "{:?}", outcome.status);
}

/// Fails unless the run trapped with `kind`.
#[track_caller]
pub fn assert_trap(outcome: &Outcome, kind: TrapKind) {
    assert_eq!(trap_kind(outcome), Some(kind), "{:?}", outcome.status);
}

/// The little-endian `u64` at byte `at` of `bytes`.
pub fn u64_at(bytes: &[u8], at: usize) -> u64 {
    u64::from_le_bytes(bytes[at..at + 8].try_into().expect("eight bytes"))
}
