//! The system state's rows ([`super::rows`]): each kind of collection read back within
//! the entry that wrote it (the pending rows), by a later entry of the same batch, from the
//! store once the batch committed, and by a machine opened again on the rows.
//!
//! Spec: [The system group's rows](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-rows)

use std::collections::{BTreeSet, VecDeque};

use calimero_log::{Engine, GroupState, StateTx};

use super::rows::Store;
use super::SystemState;
use crate::types::{Account, ActivityEntry, RefreshRecord};

/// A log transport for a store no group runs on: nothing is sent.
struct Nowhere;

impl calimero_log::Transport for Nowhere {
    fn send(
        &self,
        _t: calimero_log::NodeId,
        _a: String,
        _g: calimero_log::GroupId,
        _r: calimero_log::RpcRequest,
    ) -> calimero_log::BoxFuture<Result<calimero_log::RpcResponse, String>> {
        Box::pin(async { Err("no peers".into()) })
    }
}

/// A store, and a state reading group 1 of it.
fn attached() -> (
    tempfile::TempDir,
    std::sync::Arc<Engine>,
    GroupState,
    SystemState,
) {
    let dir = tempfile::tempdir().unwrap();
    let engine = Engine::open(
        1,
        dir.path(),
        &[5; 32],
        std::sync::Arc::new(Nowhere),
        calimero_log::Config::default(),
    )
    .unwrap();
    let group = engine.group_state(1);
    let mut state = SystemState::default();
    state.attach(Store::new(group.clone()));
    (dir, engine, group, state)
}

/// A state opened again on `group`'s rows: what a restart reads.
fn reopened(group: &GroupState) -> SystemState {
    let mut state = SystemState::default();
    state.attach(Store::new(group.clone()));
    state
}

/// Write with `write` in one entry, read with `read` in that entry, in a later entry of
/// the same batch, after the batch commits and on a state opened again; `read` answers
/// what it saw, which must be `want` each time. The store holds none of it before the
/// batch commits.
fn round_trip<T: PartialEq + std::fmt::Debug>(
    write: impl FnOnce(&mut SystemState),
    read: impl Fn(&SystemState) -> T,
    want: &T,
) {
    let (_dir, _engine, group, mut state) = attached();
    let mut tx = StateTx::new(&group);
    write(&mut state);
    assert_eq!(&read(&state), want, "within the entry that wrote it");
    state.flush(&mut tx);
    assert_eq!(&read(&state), want, "in a later entry of the batch");
    assert_eq!(
        &read(&reopened(&group)),
        &read(&SystemState::default()),
        "nothing reaches the store before the batch commits"
    );
    tx.commit().unwrap();
    state.committed();
    assert_eq!(&read(&state), want, "from the store, once committed");
    assert_eq!(&read(&reopened(&group)), want, "opened again on the rows");
    assert!(state.store().unwrap().take_fault().is_none());
}

fn account(id: &str) -> Account {
    serde_json::from_value(serde_json::json!({
        "accountId": id, "name": id, "createdAt": 1, "passkeys": [],
    }))
    .unwrap()
}

#[test]
fn an_account_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            let _new = s.accounts.insert("alice".into(), account("alice"));
            let _new = s.accounts.insert("bob".into(), account("bob"));
            // Changed in place, then one removed: the guard writes back as it drops.
            s.accounts.get_mut("alice").unwrap().name = "Alice".into();
            let _gone = s.accounts.remove("bob");
        },
        |s| {
            (
                s.accounts.get("alice").map(|a| a.name),
                s.accounts.contains_key("bob"),
                s.accounts.len(),
                s.accounts.keys().collect::<Vec<_>>(),
            )
        },
        &(Some("Alice".to_owned()), false, 1, vec!["alice".to_owned()]),
    );
}

#[test]
fn activity_written_in_an_entry_reads_back_in_it_and_after() {
    let entry: ActivityEntry = serde_json::from_value(serde_json::json!({
        "at": 7, "passkey": "cred-1", "kind": "signIn",
    }))
    .unwrap();
    let want: VecDeque<ActivityEntry> = [entry.clone()].into();
    round_trip(
        |s| {
            let _new = s.accounts.insert("alice".into(), account("alice"));
            s.record_activity("alice", entry.clone());
        },
        |s| s.activity.get("alice").unwrap_or_default(),
        &want,
    );
}

#[test]
fn a_credential_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            let _new = s.credentials.insert("cred-1".into(), "alice".into());
            let _new = s.credentials.insert("cred-2".into(), "bob".into());
            let _new = s.credentials.insert("cred-2".into(), "carol".into());
        },
        |s| {
            (
                s.credentials.iter().collect::<Vec<_>>(),
                s.credentials.len(),
            )
        },
        &(
            vec![
                ("cred-1".to_owned(), "alice".to_owned()),
                ("cred-2".to_owned(), "carol".to_owned()),
            ],
            2,
        ),
    );
}

#[test]
fn a_session_written_in_an_entry_reads_back_in_it_and_after() {
    let record: RefreshRecord = serde_json::from_value(serde_json::json!({
        "account": "alice", "session": "s1", "expiresAt": 100,
    }))
    .unwrap();
    round_trip(
        |s| {
            let _new = s.refresh.insert("h1".into(), record.clone());
            let _new = s.refresh.insert("h2".into(), record.clone());
            // Revoking the session takes both of its tokens.
            s.revoke_session("s1", 5);
            let _new = s.refresh.insert("h3".into(), record.clone());
        },
        |s| (s.refresh.keys().collect::<Vec<_>>(), s.refresh.len()),
        &(vec!["h3".to_owned()], 1),
    );
}

#[test]
fn a_used_proof_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            assert!(s.used_proofs.insert("p1".into()));
            assert!(!s.used_proofs.insert("p1".into()), "once");
            assert!(s.used_proofs.insert("p2".into()));
            assert!(s.used_proofs.remove("p2"));
        },
        |s| {
            (
                s.used_proofs.contains("p1"),
                s.used_proofs.contains("p2"),
                s.used_proofs.len(),
            )
        },
        &(true, false, 1),
    );
}

#[test]
fn proof_expiry_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            for (at, proof) in [(10, "p1"), (20, "p2"), (30, "p3")] {
                let _new = s.used_proofs.insert(proof.into());
                let _new = s
                    .proof_expiry
                    .entry(at)
                    .or_default()
                    .insert(proof.to_owned());
            }
            // Those that expired by 20 go, with their proofs.
            s.forget_expired_proofs(20);
        },
        |s| {
            (
                s.proof_expiry.iter().collect::<Vec<_>>(),
                s.used_proofs.iter().collect::<Vec<_>>(),
                *s.proofs_forgotten_through,
            )
        },
        &(
            vec![(30, BTreeSet::from(["p3".to_owned()]))],
            vec!["p3".to_owned()],
            20,
        ),
    );
}

/// A small field is one row, written only when an entry took it mutably and its bytes
/// changed.
#[test]
fn a_small_field_is_rewritten_only_when_it_changes() {
    let (_dir, _engine, group, mut state) = attached();
    let mut tx = StateTx::new(&group);
    *state.next_group = 5;
    state.flush(&mut tx);
    tx.commit().unwrap();
    state.committed();
    let key = super::rows::field_key("next_group");
    assert_eq!(group.get(&key), Some(crate::stored::row(&5_u64).unwrap()));
    assert_eq!(*reopened(&group).next_group, 5);

    // Read only: no write. Taken mutably with the same value: no write either.
    let mut tx = StateTx::new(&group);
    let _read = *state.next_group;
    *state.next_group = 5;
    state.flush(&mut tx);
    let before = tx.digest();
    assert_eq!(before, StateTx::new(&group).digest(), "nothing written");
}

fn org(id: &str, name: &str) -> crate::types::Org {
    serde_json::from_value(serde_json::json!({
        "orgId": id, "name": name, "members": { "alice": "owner" }, "teams": {},
    }))
    .unwrap()
}

/// Every organization is its own row: an entry that changes one organization writes that
/// row alone, never the others (one row for every organization rewrote them all: about 9 MiB
/// at 100,000 people for one membership change), and a removed organization's row goes.
#[test]
fn an_organization_is_its_own_row_and_a_change_rewrites_only_it() {
    let row = |id: &str| {
        let mut k = b"r/orgs/".to_vec();
        k.extend_from_slice(id.as_bytes());
        k
    };
    let (_dir, _engine, group, mut state) = attached();
    let mut tx = StateTx::new(&group);
    let _new = state.orgs.insert("acme".into(), org("acme", "Acme"));
    let _new = state.orgs.insert("globex".into(), org("globex", "Globex"));
    state.flush(&mut tx);
    tx.commit().unwrap();
    state.committed();
    assert!(group.get(&row("acme")).is_some() && group.get(&row("globex")).is_some());
    assert!(
        group.get(&super::rows::field_key("orgs")).is_none(),
        "no whole-map row"
    );
    let names = |s: &SystemState| s.orgs.values().map(|o| o.name.clone()).collect::<Vec<_>>();
    assert_eq!(names(&reopened(&group)), vec!["Acme", "Globex"]);

    // One organization renamed: its row alone is written.
    let mut tx = StateTx::new(&group);
    state.orgs.get_mut("acme").unwrap().name = "Acme Corp".into();
    state.flush(&mut tx);
    let mut only_acme = StateTx::new(&group);
    only_acme.put(
        row("acme"),
        crate::stored::row(&state.orgs["acme"]).unwrap(),
    );
    assert_eq!(
        tx.digest(),
        only_acme.digest(),
        "globex's row was not written"
    );
    tx.commit().unwrap();
    state.committed();
    assert_eq!(reopened(&group).orgs["acme"].name, "Acme Corp");

    // Taken mutably and left as it was: nothing is written.
    let mut tx = StateTx::new(&group);
    let _same = state.orgs.get_mut("globex").unwrap();
    state.flush(&mut tx);
    assert_eq!(
        tx.digest(),
        StateTx::new(&group).digest(),
        "nothing written"
    );

    // One removed: its row goes, the other stays.
    let mut tx = StateTx::new(&group);
    let _gone = state.orgs.remove("globex");
    state.flush(&mut tx);
    tx.commit().unwrap();
    state.committed();
    assert!(group.get(&row("globex")).is_none());
    let back = reopened(&group);
    assert_eq!(back.orgs.keys().collect::<Vec<_>>(), vec!["acme"]);

    // A whole map put in its place: rows of organizations it no longer has go too.
    let mut tx = StateTx::new(&group);
    state
        .orgs
        .replace([("initech".to_owned(), org("initech", "Initech"))].into());
    state.flush(&mut tx);
    tx.commit().unwrap();
    state.committed();
    assert!(group.get(&row("acme")).is_none());
    assert_eq!(
        reopened(&group).orgs.keys().collect::<Vec<_>>(),
        vec!["initech"]
    );
}

/// A store written by a build between the system rows and one row per organization holds
/// every organization in one small-field row (`f/orgs`): it is read, not lost, and the next
/// entry writes each organization's row and deletes the old one.
#[test]
fn organizations_kept_as_one_small_field_are_read_and_moved_to_their_rows() {
    let (_dir, _engine, group, _state) = attached();
    let mut tx = StateTx::new(&group);
    let old: std::collections::BTreeMap<String, crate::types::Org> =
        [("acme".to_owned(), org("acme", "Acme"))].into();
    tx.put(
        super::rows::field_key("orgs"),
        crate::stored::row(&old).unwrap(),
    );
    tx.commit().unwrap();

    let mut state = reopened(&group);
    assert_eq!(state.orgs["acme"].name, "Acme", "read from the old row");
    let mut tx = StateTx::new(&group);
    state.flush(&mut tx);
    tx.commit().unwrap();
    state.committed();
    assert!(
        group.get(&super::rows::field_key("orgs")).is_none(),
        "the old row went"
    );
    assert!(group.get(b"r/orgs/acme").is_some(), "its own row");
    assert_eq!(reopened(&group).orgs["acme"].name, "Acme");
}

fn session_token(account: &str, session: &str) -> RefreshRecord {
    serde_json::from_value(serde_json::json!({
        "account": account, "session": session, "expiresAt": 9_999, "openedAt": 1,
    }))
    .unwrap()
}

/// The session indexes and the revocations are rows, one per entry, never a whole map
/// rewritten (as small fields, a refresh rewrote every session's index of its shard): a
/// session's tokens, its account's sessions, its exchanged tokens and a revocation each
/// write their own rows.
#[test]
fn the_session_indexes_and_revocations_are_rows_one_per_entry() {
    let (_dir, _engine, group, mut state) = attached();
    *state.cluster_version = Some(
        super::cluster_version::Feature::IndexedSessions
            .since()
            .to_owned(),
    );
    let mut tx = StateTx::new(&group);
    state.insert_refresh("h1".into(), session_token("alice", "s1"));
    state.insert_refresh("h2".into(), session_token("bob", "s2"));
    state.note_rotated("h0".into(), session_token("alice", "s1"));
    state.revoke_session("s2", 10);
    state.flush(&mut tx);
    tx.commit().unwrap();
    state.committed();
    for key in [
        "r/refreshBySession/s1",
        "r/sessionsByAccount/alice",
        "r/rotated/h0",
        "r/rotatedBySession/s1",
        "r/revokedSessions/s2",
        "r/revokedAt/s2",
    ] {
        assert!(group.get(key.as_bytes()).is_some(), "{key}");
    }
    for field in [
        "refresh_by_session",
        "rotated_refresh",
        "rotated_by_session",
        "rotated_expiry",
        "revoked_sessions",
        "revoked_at",
    ] {
        assert!(
            group.get(&super::rows::field_key(field)).is_none(),
            "no whole-map row for {field}"
        );
    }
    let back = reopened(&group);
    assert_eq!(back.session_tokens("s1").len(), 1);
    assert!(back.revoked_sessions.contains("s2"));
}

/// A store written by a build between the system rows and these collections' rows holds them
/// as small fields (`f/<field>`): they are read, not lost, and the next entry writes their rows
/// and deletes the old ones.
#[test]
fn session_collections_kept_as_small_fields_are_read_and_moved_to_their_rows() {
    let (_dir, _engine, group, _state) = attached();
    let mut tx = StateTx::new(&group);
    let put = |tx: &mut StateTx<'_>, field: &str, value: serde_json::Value| {
        tx.put(
            super::rows::field_key(field),
            crate::stored::row(&value).unwrap(),
        );
    };
    put(&mut tx, "revoked_sessions", serde_json::json!(["s9"]));
    put(&mut tx, "revoked_at", serde_json::json!({ "s9": 7 }));
    put(
        &mut tx,
        "refresh_by_session",
        serde_json::json!({ "s1": ["h1"] }),
    );
    tx.commit().unwrap();

    let mut state = reopened(&group);
    assert!(
        state.revoked_sessions.contains("s9"),
        "read from the old row"
    );
    assert_eq!(state.revoked_at.get("s9"), Some(7));
    assert_eq!(
        state.refresh_by_session.get("s1"),
        Some(["h1".to_owned()].into())
    );
    let mut tx = StateTx::new(&group);
    state.flush(&mut tx);
    tx.commit().unwrap();
    state.committed();
    for field in ["revoked_sessions", "revoked_at", "refresh_by_session"] {
        assert!(
            group.get(&super::rows::field_key(field)).is_none(),
            "{field} went"
        );
    }
    let back = reopened(&group);
    assert!(back.revoked_sessions.contains("s9"));
    assert_eq!(back.revoked_by_time.get(&7), Some(["s9".to_owned()].into()));
}

/// A row the machine cannot decode reads as absent and is kept as a fault, which fails the
/// entry applying ([`calimero_log::StateTx::fail`]) rather than letting it apply
/// differently from the other replicas.
#[test]
fn a_row_that_does_not_decode_is_a_fault() {
    let (_dir, _engine, group, state) = attached();
    let mut tx = StateTx::new(&group);
    tx.put(b"r/accounts/alice".to_vec(), b"\xff not cbor".to_vec());
    tx.commit().unwrap();
    assert!(state.accounts.get("alice").is_none());
    assert!(state.store().unwrap().take_fault().is_some());
    assert!(state.store().unwrap().take_fault().is_none(), "taken once");
}
