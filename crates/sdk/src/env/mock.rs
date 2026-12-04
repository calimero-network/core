//! A thread-local stand-in for the host, for tests on the host target.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};

use rand::Rng;
use serde_json::json;
use sha2::{Digest, Sha256};

use crate::env::{Audience, Caller, OrgRole};
use crate::error::{AppError, Result};

/// What the mock host says and records.
pub struct MockState {
    /// The caller of the run.
    pub caller: Caller,
    /// The app a person's call came through (`env::via`).
    pub via: Option<String>,
    /// The app id.
    pub app_id: String,
    /// The apps linked by name (`env::linked`).
    pub links: HashMap<String, String>,
    /// The instance whose unit this app is a member of (`env::unit_of`).
    pub unit_of: Option<String>,
    /// The scope of the caller's grant, JSON text (`env::grant_scope`).
    pub grant_scope: Option<String>,
    /// The app owner's account.
    pub owner: String,
    /// The app's org.
    pub org: Option<String>,
    /// Roles by account.
    pub roles: HashMap<String, OrgRole>,
    /// `(account, team)` pairs that are in a team.
    pub teams: HashSet<(String, String)>,
    /// The applied log index.
    pub applied_index: u64,
    /// The clock, when pinned; the system clock otherwise.
    pub now_ms: Option<u64>,
    /// Next `unique_id` position.
    pub unique_n: u64,
    /// The `<term>.<seq>` prefix of unique ids.
    pub id_prefix: String,
    /// Events emitted: name, JSON data, audience.
    pub events: Vec<(String, Vec<u8>, Audience)>,
    /// The app's blobs by id (hex), as the node would record them at upload.
    pub blobs: HashMap<String, crate::BlobInfo>,
    /// xcalls sent: target app, method, JSON arguments.
    pub xcalls: Vec<(String, String, Vec<u8>)>,
    /// The refs each xcall in [`Self::xcalls`] carried, by its index there (`xcall_with_bytes`).
    pub xcall_refs: Vec<(usize, Vec<String>)>,
    /// What `search_query` answers, by table; a table not listed is not searchable.
    pub search: HashMap<String, crate::search::RawPage>,
    /// What answers synchronous xcalls (the JSON result, or the failure as text); without
    /// one each is refused.
    pub sync_xcalls: Option<SyncXcallHandler>,
    /// Every batch of synchronous xcalls sent (`xcall.batch`), in order.
    pub sync_batches: Vec<Vec<crate::xcall::Request>>,
}

/// What answers the mock's synchronous xcalls.
pub type SyncXcallHandler =
    std::sync::Arc<dyn Fn(&crate::xcall::Request) -> std::result::Result<Vec<u8>, String>>;

impl Default for MockState {
    fn default() -> Self {
        Self {
            caller: Caller::System,
            via: None,
            app_id: "app".into(),
            links: HashMap::new(),
            unit_of: None,
            grant_scope: None,
            owner: "owner".into(),
            org: None,
            roles: HashMap::new(),
            teams: HashSet::new(),
            applied_index: 0,
            now_ms: None,
            unique_n: 0,
            id_prefix: "1.1".into(),
            events: Vec::new(),
            blobs: HashMap::new(),
            search: HashMap::new(),
            xcalls: Vec::new(),
            xcall_refs: Vec::new(),
            sync_xcalls: None,
            sync_batches: Vec::new(),
        }
    }
}

thread_local! {
    static STATE: RefCell<MockState> = RefCell::new(MockState::default());
}

/// Change the mock host's state.
pub fn with_mut<R>(f: impl FnOnce(&mut MockState) -> R) -> R {
    STATE.with(|s| f(&mut s.borrow_mut()))
}

/// Back to the default state.
pub fn reset() {
    with_mut(|s| *s = MockState::default());
}

fn read<R>(f: impl FnOnce(&MockState) -> R) -> R {
    STATE.with(|s| f(&s.borrow()))
}

pub fn caller() -> Caller {
    read(|s| s.caller.clone())
}

pub fn via() -> Option<String> {
    read(|s| s.via.clone())
}

pub fn app_id() -> String {
    read(|s| s.app_id.clone())
}

pub fn linked(name: &str) -> Option<String> {
    read(|s| s.links.get(name).cloned())
}

pub fn unit_of() -> Option<String> {
    read(|s| s.unit_of.clone())
}

pub fn grant_scope() -> Option<String> {
    read(|s| s.grant_scope.clone())
}

pub fn app_owner() -> String {
    read(|s| s.owner.clone())
}

pub fn org() -> Option<String> {
    read(|s| s.org.clone())
}

pub fn org_role(account: &str) -> Option<OrgRole> {
    read(|s| s.roles.get(account).copied())
}

pub fn in_team(account: &str, team: &str) -> bool {
    read(|s| s.teams.contains(&(account.to_owned(), team.to_owned())))
}

pub fn applied_index() -> u64 {
    read(|s| s.applied_index)
}

pub fn unique_id() -> String {
    with_mut(|s| {
        let id = format!("{}.{}", s.id_prefix, s.unique_n);
        s.unique_n += 1;
        id
    })
}

pub fn time_now_ms() -> Option<u64> {
    read(|s| s.now_ms)
}

pub fn random_bytes(len: usize) -> Vec<u8> {
    let mut out = vec![0; len];
    rand::rng().fill_bytes(&mut out);
    out
}

pub fn emit(name: &str, data: Vec<u8>, audience: Audience) -> Result<()> {
    if matches!(audience, Audience::Org | Audience::OrgAdmins) && org().is_none() {
        return Err(AppError::with_fields(
            "Emit",
            json!({ "message": "the app has no org" }),
        ));
    }
    with_mut(|s| s.events.push((name.to_owned(), data, audience)));
    Ok(())
}

pub fn blob_info(id: &str) -> Option<crate::BlobInfo> {
    read(|s| s.blobs.get(id).cloned())
}

/// `"grant:<id>:<ttl>"`; panics, as the host traps, for an unknown blob or a TTL out of range.
pub fn blob_grant(id: &str, ttl_seconds: u32) -> String {
    // SAFETY: mirrors the host's trap (`HostDenied`), which ends the run.
    assert!(
        (1..=86_400).contains(&ttl_seconds) && blob_info(id).is_some(),
        "host denied: unknown blob or grant ttl out of range"
    );
    format!("grant:{id}:{ttl_seconds}")
}

/// `"tag:<app id>:<hex SHA-256 of data>"`, so a tag is of its data and its app.
pub fn crypto_sign(data: &[u8]) -> std::result::Result<Vec<u8>, String> {
    let app = read(|s| s.app_id.clone());
    Ok(format!("tag:{app}:{}", hex::encode(Sha256::digest(data))).into_bytes())
}

pub fn crypto_verify(data: &[u8], tag: &[u8]) -> std::result::Result<bool, String> {
    Ok(crypto_sign(data)? == tag)
}

pub fn search_query(
    table: &str,
    _text: &str,
    _mode: crate::SearchMode,
    _cursor: u32,
    _limit: u32,
) -> std::result::Result<crate::search::RawPage, String> {
    read(|s| s.search.get(table).cloned())
        .ok_or_else(|| format!("table {table:?} declares no search fields"))
}

pub fn xcall_with_bytes(
    app: &str,
    method: &str,
    args: &[u8],
    refs: &[String],
) -> std::result::Result<(), String> {
    with_mut(|s| {
        s.xcall_refs.push((s.xcalls.len(), refs.to_vec()));
        s.xcalls
            .push((app.to_owned(), method.to_owned(), args.to_vec()));
    });
    Ok(())
}

pub fn xcall(app: &str, method: &str, args: &[u8]) -> std::result::Result<(), String> {
    with_mut(|s| {
        s.xcalls
            .push((app.to_owned(), method.to_owned(), args.to_vec()))
    });
    Ok(())
}

/// Without `MockState::sync_xcalls`, synchronous xcalls reach no other app here (the
/// harness's `mock_app` answers them in a component).
const NO_SYNC_XCALLS: &str = "synchronous xcalls run only in a component (use the testing harness)";

pub fn xcall_batch(
    requests: &[crate::xcall::Request],
) -> Vec<std::result::Result<Vec<u8>, String>> {
    let handler = with_mut(|s| {
        s.sync_batches.push(requests.to_vec());
        s.sync_xcalls.clone()
    });
    requests
        .iter()
        .map(|r| match &handler {
            Some(answer) => answer(r),
            None => Err(NO_SYNC_XCALLS.to_owned()),
        })
        .collect()
}

/// Actions run only in a component on the engine (the harness); the host target has none.
const NO_ACTIONS: &str = "actions run only in a component (use the testing harness)";

pub fn start_action(method: &str, _args: &[u8]) -> std::result::Result<String, String> {
    Ok(format!("a.mock.{method}"))
}

pub fn action_key() -> String {
    "a.mock".to_owned()
}

pub fn action_view(_method: &str, _args: &[u8]) -> std::result::Result<Vec<u8>, String> {
    Err(NO_ACTIONS.to_owned())
}

pub fn action_usage(_unit: &str, _amount: u64) -> std::result::Result<(), String> {
    Err(NO_ACTIONS.to_owned())
}

pub fn action_call(_method: &str, _args: &[u8]) -> std::result::Result<Vec<u8>, String> {
    Err(NO_ACTIONS.to_owned())
}

pub fn fetch(
    _request: &crate::action::Request,
) -> std::result::Result<crate::action::Response, String> {
    Err(NO_ACTIONS.to_owned())
}
