//! `emit`: audiences, soft errors and the run byte cap.

use std::sync::Arc;

use calimero_app_host::{
    Audience, Directory, Event, HostCore, InvocationKind, OrgRole, Status, Usage,
    EMIT_BAD_AUDIENCE, EMIT_DATA_TOO_LARGE, EMIT_FOREIGN_ORG, EMIT_NAME_TOO_LONG, EMIT_TOO_MANY,
    EMIT_TOO_MANY_ACCOUNTS, EMIT_UNKNOWN_TEAM, MAX_AUDIENCE_ACCOUNTS, MAX_EVENTS,
    MAX_EVENT_DATA_BYTES, MAX_EVENT_NAME_BYTES, MAX_RUN_BYTES,
};

use crate::common::{base, core_for, event, inv};

/// An event's audience is kept with it, so its account strings count against the run's
/// bytes, and one event names at most `MAX_AUDIENCE_ACCOUNTS` accounts: 100 events, each
/// naming one 1 MiB account, must not all be kept.
#[test]
fn audience_accounts_count_against_the_run_and_are_capped() {
    let state = base(&[]);
    let inv = inv(InvocationKind::Call);
    let mut host = core_for(&state, &inv);
    let huge = "a".repeat(MAX_RUN_BYTES);
    let mut kept = 0usize;
    for _ in 0..100 {
        let mut e = event();
        e.audience = Audience::Accounts(vec![huge.clone()]);
        match host.emit(e) {
            Ok(Ok(())) => kept += huge.len(),
            Ok(Err(soft)) if soft.starts_with("entry too large: ") => break,
            other => panic!("not the run-bytes soft error: {other:?}"),
        }
    }
    assert!(kept <= MAX_RUN_BYTES, "kept {kept} bytes of audience");
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.events.is_empty());

    // Small accounts add up too: the run's budget is shared with writes.
    let mut host = core_for(&state, &inv);
    host.storage_put(b"k", &vec![0u8; MAX_RUN_BYTES - 32])
        .unwrap()
        .unwrap();
    let mut e = event();
    e.audience = Audience::Accounts(vec!["x".repeat(64)]);
    assert!(matches!(host.emit(e), Ok(Err(soft)) if soft.starts_with("entry too large: ")));

    // The count cap is a soft error; at the cap the event is kept.
    let mut host = core_for(&state, &inv);
    let mut e = event();
    e.audience = Audience::Accounts((0..=MAX_AUDIENCE_ACCOUNTS).map(|i| i.to_string()).collect());
    assert_eq!(host.emit(e), Ok(Err(EMIT_TOO_MANY_ACCOUNTS.to_owned())));
    assert_eq!(EMIT_TOO_MANY_ACCOUNTS, "too many audience accounts");
    let mut e = event();
    e.audience = Audience::Accounts((0..MAX_AUDIENCE_ACCOUNTS).map(|i| i.to_string()).collect());
    assert_eq!(host.emit(e), Ok(Ok(())));
}

#[test]
fn emit_checks_the_audience() {
    let refused = |reason: &str| Err(reason.to_owned());
    assert_eq!(emitted(Audience::All), Ok(()));
    assert_eq!(emitted(Audience::Caller), Ok(()));
    assert_eq!(emitted(Audience::Accounts(vec!["ada".to_owned()])), Ok(()));
    assert_eq!(emitted(Audience::Team("ops".to_owned())), Ok(()));
    assert_eq!(emitted(Audience::OrgMembers("acme".to_owned())), Ok(()));
    assert_eq!(emitted(Audience::OrgAdmins("acme".to_owned())), Ok(()));

    assert_eq!(
        emitted(Audience::Accounts(Vec::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::Accounts(vec![String::new()])),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::Team(String::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::OrgMembers(String::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::OrgAdmins(String::new())),
        refused(EMIT_BAD_AUDIENCE)
    );
    assert_eq!(
        emitted(Audience::Team("devs".to_owned())),
        refused(EMIT_UNKNOWN_TEAM)
    );
    assert_eq!(
        emitted(Audience::OrgMembers("other".to_owned())),
        refused(EMIT_FOREIGN_ORG)
    );
    assert_eq!(
        emitted(Audience::OrgAdmins("other".to_owned())),
        refused(EMIT_FOREIGN_ORG)
    );
}

#[test]
fn emit_bounds_names_data_and_count() {
    let mut host = org_core();
    let sized = |name: usize, data: usize| Event {
        name: "n".repeat(name),
        data: vec![0; data],
        audience: Audience::All,
    };
    assert_eq!(host.emit(sized(MAX_EVENT_NAME_BYTES, 0)), Ok(Ok(())));
    assert_eq!(
        host.emit(sized(MAX_EVENT_NAME_BYTES + 1, 0)),
        Ok(Err(EMIT_NAME_TOO_LONG.to_owned()))
    );
    assert_eq!(host.emit(sized(1, MAX_EVENT_DATA_BYTES)), Ok(Ok(())));
    assert_eq!(
        host.emit(sized(1, MAX_EVENT_DATA_BYTES + 1)),
        Ok(Err(EMIT_DATA_TOO_LARGE.to_owned()))
    );
    for _ in 2..MAX_EVENTS {
        assert_eq!(host.emit(sized(1, 0)), Ok(Ok(())));
    }
    assert_eq!(MAX_EVENTS, 1_000);
    assert_eq!(
        host.emit(sized(1, 0)),
        Ok(Err(EMIT_TOO_MANY.to_owned())),
        "the 1,001st event"
    );
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(out.events.len(), MAX_EVENTS);
}

fn org_core() -> HostCore {
    HostCore::new(
        "app",
        Arc::new(base(&[])),
        0,
        inv(InvocationKind::Call),
        Arc::new(OrgDirectory),
    )
    .unwrap()
}

fn emitted(audience: Audience) -> Result<(), String> {
    let mut host = org_core();
    let result = host
        .emit(Event {
            name: "e".to_owned(),
            data: Vec::new(),
            audience,
        })
        .unwrap();
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert_eq!(
        out.events.len(),
        usize::from(result.is_ok()),
        "a refused event is not recorded"
    );
    result
}

struct OrgDirectory;

impl Directory for OrgDirectory {
    fn org(&self) -> Option<String> {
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
    fn team_exists(&self, team: &str) -> bool {
        team == "ops"
    }
    fn orgs_of(&self, _account: &str) -> Vec<(String, OrgRole)> {
        Vec::new()
    }
}
