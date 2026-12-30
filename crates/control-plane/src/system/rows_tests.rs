//! The system state's tables ([`super::rows`]): each kind of table, map, set and field read
//! back within the entry that wrote it (the pending rows), by a later entry of the same
//! batch, from the store once the batch committed, and by a machine opened again on the
//! rows; what an index reads, what a change writes, and a row that does not decode.
//!
//! Spec: [The system group's tables](https://calimero-network.github.io/core/protocol/storage/#the-system-groups-tables)

use std::collections::{BTreeMap, VecDeque};

use calimero_collections::encoding::key;
use calimero_collections::KeyPart;

use super::rows::{MemGroup, RowWrites, Store, Tracked};
use super::{rows, shard, MovedOut, SystemState};
use crate::types::{Account, ActivityEntry, Org, OrgRole, RefreshRecord};

/// A group, and a state reading it.
fn attached() -> (MemGroup, SystemState) {
    let group = MemGroup::new(1);
    let state = reopened(&group);
    (group, state)
}

/// A state opened again on `group`'s rows: what a restart reads.
fn reopened(group: &MemGroup) -> SystemState {
    let mut state = SystemState::default();
    state.attach(Store::new(std::sync::Arc::new(group.clone())));
    state
}

/// Commit what `state`'s entry wrote, as a batch of one entry.
fn commit(group: &MemGroup, state: &mut SystemState) {
    let mut tx = group.tx();
    state.flush(&mut tx);
    tx.commit();
    state.committed();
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
    let (group, mut state) = attached();
    let mut tx = group.tx();
    write(&mut state);
    assert_eq!(&read(&state), want, "within the entry that wrote it");
    state.flush(&mut tx);
    assert_eq!(&read(&state), want, "in a later entry of the batch");
    assert_eq!(
        &read(&reopened(&group)),
        &read(&SystemState::default()),
        "nothing reaches the store before the batch commits"
    );
    tx.commit();
    state.committed();
    assert_eq!(&read(&state), want, "from the store, once committed");
    assert_eq!(&read(&reopened(&group)), want, "opened again on the rows");
    let copy = SystemState::from_rows(
        state
            .to_rows()
            .unwrap()
            .iter()
            .map(|(k, v)| (k.as_slice(), v.as_slice())),
    )
    .unwrap();
    assert_eq!(&read(&copy), want, "read whole from its rows");
    assert!(state.store().unwrap().take_fault().is_none());
}

fn account(id: &str) -> Account {
    serde_json::from_value(serde_json::json!({
        "accountId": id, "name": id, "createdAt": 1, "passkeys": [],
    }))
    .unwrap()
}

fn session(account: &str, session: &str) -> RefreshRecord {
    serde_json::from_value(serde_json::json!({
        "account": account, "session": session, "expiresAt": 100,
    }))
    .unwrap()
}

fn org(id: &str, members: &[&str]) -> Org {
    let members: BTreeMap<String, OrgRole> = members
        .iter()
        .map(|m| ((*m).to_owned(), OrgRole::Member))
        .collect();
    let mut o: Org = serde_json::from_value(serde_json::json!({
        "orgId": id, "name": id, "members": {}, "teams": {},
    }))
    .unwrap();
    o.members = members;
    o
}

#[test]
fn an_account_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            let _new = s.accounts.records.insert("alice".into(), account("alice"));
            let _new = s.accounts.records.insert("bob".into(), account("bob"));
            // Changed in place, then one removed: the guard writes back as it drops.
            s.accounts.records.get_mut("alice").unwrap().name = "Alice".into();
            let _gone = s.accounts.records.remove("bob");
        },
        |s| {
            (
                s.accounts.records.get("alice").map(|a| a.name),
                s.accounts.records.contains_key("bob"),
                s.accounts.records.len(),
                s.accounts.records.keys().collect::<Vec<_>>(),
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
            let _new = s.accounts.records.insert("alice".into(), account("alice"));
            s.record_activity("alice", entry.clone());
        },
        |s| s.accounts.activity.get("alice").unwrap_or_default(),
        &want,
    );
}

#[test]
fn a_credential_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            let _new = s
                .accounts
                .credentials
                .insert("cred-1".into(), "alice".into());
            let _new = s.accounts.credentials.insert("cred-2".into(), "bob".into());
            let _new = s
                .accounts
                .credentials
                .insert("cred-2".into(), "carol".into());
        },
        |s| {
            (
                s.accounts.credentials.iter().collect::<Vec<_>>(),
                s.accounts.credentials.len(),
                // The account index moved with the change: bob's entry went.
                s.accounts
                    .credentials
                    .find(
                        "account",
                        &rows::owned(shard::Family::Accounts, "bob"),
                        None,
                        None,
                    )
                    .len(),
                s.accounts.credentials.find(
                    "account",
                    &rows::owned(shard::Family::Accounts, "carol"),
                    None,
                    None,
                ),
            )
        },
        &(
            vec![
                ("cred-1".to_owned(), "alice".to_owned()),
                ("cred-2".to_owned(), "carol".to_owned()),
            ],
            2,
            0,
            vec![("cred-2".to_owned(), "carol".to_owned())],
        ),
    );
}

#[test]
fn a_session_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            let _new = s
                .sessions
                .refresh
                .insert("h1".into(), session("alice", "s1"));
            let _new = s
                .sessions
                .refresh
                .insert("h2".into(), session("alice", "s1"));
            let _new = s.sessions.refresh.insert("h4".into(), session("bob", "s2"));
            // Revoking the session takes both of its tokens.
            s.sessions.revoke("s1", 5);
            let _new = s
                .sessions
                .refresh
                .insert("h3".into(), session("alice", "s3"));
        },
        |s| {
            (
                s.sessions.refresh.keys().collect::<Vec<_>>(),
                s.sessions.refresh.len(),
                s.sessions
                    .refresh
                    .find(
                        "account",
                        &rows::owned(shard::Family::Accounts, "alice"),
                        None,
                        None,
                    )
                    .into_iter()
                    .map(|(h, _)| h)
                    .collect::<Vec<_>>(),
            )
        },
        &(
            vec!["h3".to_owned(), "h4".to_owned()],
            2,
            vec!["h3".to_owned()],
        ),
    );
}

#[test]
fn a_used_proof_written_in_an_entry_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            assert!(s.used_proofs.insert("p1".into(), None));
            assert!(!s.used_proofs.insert("p1".into(), None), "once");
            assert!(s.used_proofs.insert("p2".into(), Some(9)));
            assert!(s.used_proofs.remove("p2").is_some());
        },
        |s| {
            (
                s.used_proofs.contains_key("p1"),
                s.used_proofs.contains_key("p2"),
                s.used_proofs.len(),
            )
        },
        &(true, false, 1),
    );
}

#[test]
fn expired_proofs_are_a_range_of_their_index() {
    round_trip(
        |s| {
            for (at, proof) in [(10, "p1"), (20, "p2"), (30, "p3")] {
                let _new = s.used_proofs.insert(proof.into(), Some(at));
            }
            // Kept for good: no expiry, never forgotten.
            let _new = s.used_proofs.insert("p0".into(), None);
            // Those that expired by 20 go.
            s.forget_expired_proofs(20);
        },
        |s| {
            (
                s.used_proofs.iter().collect::<Vec<_>>(),
                *s.proofs_forgotten_through,
            )
        },
        &(
            vec![("p0".to_owned(), None), ("p3".to_owned(), Some(30))],
            20,
        ),
    );
}

#[test]
fn an_organization_and_its_members_read_back_in_it_and_after() {
    round_trip(
        |s| {
            let _new = s
                .orgs
                .records
                .insert("o1".into(), org("o1", &["alice", "bob"]));
            let o = s.orgs.records.get_mut("o1").unwrap();
            let _gone = o.members.remove("bob");
            let _new = o.capabilities.insert("alice".into(), 7);
            let _new = s.orgs.records.insert("o2".into(), org("o2", &["carol"]));
            let _gone = s.orgs.records.remove("o2");
        },
        |s| {
            (
                s.orgs.records.keys().cloned().collect::<Vec<_>>(),
                s.orgs
                    .records
                    .get("o1")
                    .map(|o| (o.members.clone(), o.capabilities.clone())),
            )
        },
        &(
            vec!["o1".to_owned()],
            Some((
                BTreeMap::from([("alice".to_owned(), OrgRole::Member)]),
                BTreeMap::from([("alice".to_owned(), 7)]),
            )),
        ),
    );
}

#[test]
fn a_map_and_a_set_field_read_back_in_it_and_after() {
    round_trip(
        |s| {
            let _new = s.tenant_groups.insert("o1".into(), 100);
            let _new = s.tenant_groups.insert("o2".into(), 101);
            *s.tenant_groups.get_mut("o1").unwrap() = 102;
            let _gone = s.tenant_groups.remove("o2");
            let _new = s.formed_groups.insert(7);
            let _new = s.formed_groups.insert(8);
            let _gone = s.formed_groups.remove(&7);
        },
        |s| {
            (
                s.tenant_groups.clone().into_inner(),
                s.formed_groups.clone().into_inner(),
            )
        },
        &(
            BTreeMap::from([("o1".to_owned(), 102)]),
            [8].into_iter().collect(),
        ),
    );
}

#[test]
fn where_a_clean_up_of_sign_ins_stopped_reads_back_in_it_and_after() {
    round_trip(
        |s| {
            for i in 0..40 {
                s.sessions.insert(format!("h{i}"), session("alice", "s1"));
            }
            s.sessions.forget_expired(1);
        },
        |s| s.sessions.refresh_checked.is_some(),
        &true,
    );
}

/// A small field is one row, written only when an entry took it mutably and its bytes
/// changed.
#[test]
fn a_small_field_is_rewritten_only_when_it_changes() {
    let (group, mut state) = attached();
    *state.apps.next_group = 5;
    commit(&group, &mut state);
    let key = Tracked::<u64>::key("next_group");
    assert_eq!(
        group.get(&key),
        Some(calimero_collections::encoding::value::to_vec(&5_u64).unwrap())
    );
    assert_eq!(*reopened(&group).apps.next_group, 5);

    // Read only: no write. Taken mutably with the same value: no write either.
    let mut tx = group.tx();
    let _read = *state.apps.next_group;
    *state.apps.next_group = 5;
    state.flush(&mut tx);
    assert_eq!(tx.written(), 0, "nothing written");
}

/// A membership change writes the member's row, not the organization's or its other
/// members': the rows it hands its batch do not grow with the organization.
#[test]
fn a_membership_change_writes_a_few_rows_however_large_the_organization() {
    let (group, mut state) = attached();
    let members: Vec<String> = (0..1000).map(|i| format!("m{i:04}")).collect();
    let names: Vec<&str> = members.iter().map(String::as_str).collect();
    for m in &names {
        let _new = state.accounts.records.insert((*m).into(), account(m));
    }
    let _new = state.orgs.records.insert("o1".into(), org("o1", &names));
    commit(&group, &mut state);
    assert_eq!(reopened(&group).orgs.records["o1"].members.len(), 1000);

    let store = state.store().unwrap().clone();
    let before = store.handed();
    let _new = state
        .orgs
        .records
        .get_mut("o1")
        .unwrap()
        .members
        .insert("newcomer".into(), OrgRole::Member);
    commit(&group, &mut state);
    // The member's row and the members' count, and root's row of the organization's
    // members waiting for an account and that map's count: the newcomer has none yet.
    assert_eq!(store.handed() - before, 4);

    let before = store.handed();
    let _gone = state
        .orgs
        .records
        .get_mut("o1")
        .unwrap()
        .members
        .remove("m0500");
    commit(&group, &mut state);
    assert_eq!(store.handed() - before, 2);
    let back = reopened(&group);
    assert!(back.orgs.records["o1"].members.contains_key("newcomer"));
    assert!(!back.orgs.records["o1"].members.contains_key("m0500"));
    assert_eq!(back.orgs.records["o1"].members.len(), 1000);
}

/// Revoking an account's sessions reads that account's sessions through the indexes, not
/// every session the group holds.
#[test]
fn revoking_an_accounts_sessions_reads_only_its_sessions() {
    let (group, mut state) = attached();
    for i in 0..2000 {
        let _new = state.sessions.refresh.insert(
            format!("h{i:05}"),
            session(&format!("a{}", i % 500), &format!("s{i}")),
        );
    }
    commit(&group, &mut state);
    let store = state.store().unwrap().clone();
    let before = store.reads();
    // a7 holds 4 sessions of one token each.
    assert_eq!(state.revoke_account_sessions("a7", 50), 4);
    let read = store.reads() - before;
    assert!(read < 100, "{read} rows read to revoke 4 sessions of 2000");
    commit(&group, &mut state);
    let back = reopened(&group);
    assert_eq!(back.sessions.refresh.len(), 1996);
    assert!(back
        .sessions
        .refresh
        .find(
            "account",
            &rows::owned(shard::Family::Accounts, "a7"),
            None,
            None
        )
        .is_empty());
}

/// A prune forgets the revocations no token can outlive by reading the time index's range of
/// them, not every revocation the group holds.
#[test]
fn a_prune_reads_only_the_revocations_it_forgets() {
    let (group, mut state) = attached();
    for i in 0..2000u64 {
        let session = format!("s{i:05}");
        let _new = state.sessions.revoked_sessions.insert(session.clone());
        let _new = state.sessions.revoked_at.insert(session, 10_000 + i);
    }
    commit(&group, &mut state);
    let store = state.store().unwrap().clone();
    let before = store.reads();
    // Revoked at 10,000 through 10,004: the five old enough to forget.
    state.prune_sessions(10_004 + super::REVOKED_SESSION_KEEP_SECS);
    let read = store.reads() - before;
    assert!(
        read < 100,
        "{read} rows read to forget 5 revocations of 2000"
    );
    commit(&group, &mut state);
    let back = reopened(&group);
    assert_eq!(back.sessions.revoked_at.len(), 1995);
    assert!(
        back.sessions.revoked_at.get("s00004").is_none()
            && back.sessions.revoked_at.get("s00005").is_some()
    );
    assert!(
        !back.sessions.revoked_sessions.contains("s00000")
            && back.sessions.revoked_sessions.contains("s00005")
    );
}

/// A row the machine cannot decode reads as absent and is kept as a fault, which fails the
/// entry applying ([`RowWrites::fail`]) rather than letting it apply
/// differently from the other replicas.
#[test]
fn a_row_that_does_not_decode_is_a_fault() {
    let (group, state) = attached();
    let row = key::encode(&[
        KeyPart::Str("accounts".into()),
        KeyPart::Str("r".into()),
        rows::lead(shard::Family::Accounts, "alice"),
        KeyPart::Str("alice".into()),
    ]);
    let mut tx = group.tx();
    tx.put(row, b"\xff not cbor".to_vec());
    tx.commit();
    assert!(state.accounts.records.get("alice").is_none());
    assert!(state.store().unwrap().take_fault().is_some());
    assert!(state.store().unwrap().take_fault().is_none(), "taken once");
}

/// Where the clean-up of expired sign-ins stopped, and a sign-in it reads on the way: a replica
/// that took either for absent would forget other ones than the rest.
#[test]
fn a_clean_up_that_reads_a_row_that_does_not_decode_is_a_fault() {
    let position = Tracked::<Option<String>>::key("refresh_checked");
    let sign_in = key::encode(&[
        KeyPart::Str("refresh".into()),
        KeyPart::Str("r".into()),
        rows::lead(shard::Family::Sessions, "hash"),
        KeyPart::Str("hash".into()),
    ]);
    for row in [position, sign_in] {
        let (group, _) = attached();
        let mut tx = group.tx();
        tx.put(row, b"\xff not cbor".to_vec());
        tx.commit();
        let mut state = reopened(&group);
        state.sessions.forget_expired(1);
        assert!(state.store().unwrap().take_fault().is_some());
    }
}

/// The rows `write` adds to an empty state, as `(key, value)`, sorted.
fn added_rows(write: impl FnOnce(&mut SystemState)) -> Vec<(Vec<u8>, Vec<u8>)> {
    let before = SystemState::default().to_rows().unwrap();
    let mut s = SystemState::default();
    write(&mut s);
    let mut added: Vec<_> = s
        .to_rows()
        .unwrap()
        .into_iter()
        .filter(|row| !before.contains(row))
        .collect();
    added.sort();
    added
}

/// The sessions area's tables are stored under the names they had as `SystemState`'s own
/// fields: a live token, an exchanged one, the exchange counter, a revoked session and when it
/// was revoked are the same bytes as before the area owned them, so a store or snapshot written
/// before reads back as it was. Their keys are led by their owners' hash since the 1.0 cutover ([`shard::owner_hash`]), which
/// changed them: the digest was taken then, and pins them from that release on.
#[test]
fn the_sessions_rows_are_the_bytes_they_were_before_the_area_owned_them() {
    let rows = added_rows(|s| {
        let _new = s
            .sessions
            .refresh
            .insert("h1".into(), session("alice", "s1"));
        let _new = s.sessions.refresh.insert("h2".into(), session("bob", "s2"));
        s.note_rotated("h0".into(), session("alice", "s1"));
        s.sessions.revoke("s2", 7);
    });
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (k, v) in &rows {
        digest.update(&(k.len() as u64).to_le_bytes());
        digest.update(k);
        digest.update(&(v.len() as u64).to_le_bytes());
        digest.update(v);
    }
    assert_eq!(
        (rows.len(), hex::encode(digest.finish())),
        (
            17,
            "c45100258159c3e7baf252d36d42216fc165181d16b74bc55f9ec2932ac00b47".to_owned()
        )
    );
}

/// The accounts area's tables are stored under the names they had as `SystemState`'s own
/// fields: an account, its activity, a credential and an API key are the same bytes as before
/// the area owned them, so a store or snapshot written before reads back as it was. Their keys are led by their owners' hash since the 1.0 cutover ([`shard::owner_hash`]), which
/// changed them: the digest was taken then, and pins them from that release on.
#[test]
fn the_accounts_rows_are_the_bytes_they_were_before_the_area_owned_them() {
    let rows = added_rows(|s| {
        let _new = s.accounts.records.insert("alice".into(), account("alice"));
        let _new = s.accounts.activity.insert(
            "alice".into(),
            VecDeque::from([ActivityEntry {
                at: 3,
                passkey: "pk1".into(),
                what: crate::types::Activity::SignIn {
                    app: None,
                    origin: None,
                },
            }]),
        );
        let _new = s.accounts.credentials.insert("pk1".into(), "alice".into());
        let _new = s.accounts.api_keys.insert(
            "kh1".into(),
            serde_json::from_value(serde_json::json!({
                "keyId": "k1", "account": "alice", "label": "ci", "expiresAt": 9,
            }))
            .unwrap(),
        );
    });
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (k, v) in &rows {
        digest.update(&(k.len() as u64).to_le_bytes());
        digest.update(k);
        digest.update(&(v.len() as u64).to_le_bytes());
        digest.update(v);
    }
    assert_eq!(
        (rows.len(), hex::encode(digest.finish())),
        (
            12,
            "00575f8307675b9803358a33003c40bf61a62829940054481e1e6cdd1479359b".to_owned()
        )
    );
}

/// The recovery area's maps are stored under the names they had as `SystemState`'s own fields:
/// a recovery code, an account recovery under way and a backup key are the same bytes as before
/// the area owned them, so a store or snapshot written before reads back as it was. The digest
/// was taken on the release before the move.
#[test]
fn the_recovery_rows_are_the_bytes_they_were_before_the_area_owned_them() {
    let rows = added_rows(|s| {
        let _new = s.recovery.codes.insert("c0de".into(), "alice".into());
        let _new = s.recovery.pending.insert(
            "alice".into(),
            crate::types::PendingAccountRecovery {
                credential: calimero_identity::Credential {
                    id: "pk2".into(),
                    public_key: calimero_identity::PublicKey::EdDsa("AAAA".into()),
                    sign_count: 0,
                },
                started_at: 5,
                ready_at: 9,
            },
        );
        let holder = super::BackupHolder::Org("o1".into());
        let _new = s.recovery.backup_keys.insert(
            holder.key(),
            super::BackupKey {
                holder,
                public_key: "x25519".into(),
                set_at: 4,
                set_by: "alice".into(),
            },
        );
    });
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (k, v) in &rows {
        digest.update(&(k.len() as u64).to_le_bytes());
        digest.update(k);
        digest.update(&(v.len() as u64).to_le_bytes());
        digest.update(v);
    }
    assert_eq!(
        (rows.len(), hex::encode(digest.finish())),
        (
            6,
            "d3db0c15b3c239b9f567877561bbdf70d5a2fa50d33630994d66e13e2fe7e312".to_owned()
        )
    );
}

/// The sign-up area's invites are stored under the name they had as `SystemState`'s own field:
/// an invite is the same bytes as before the area owned it, so a store or snapshot written
/// before reads back as it was. The digest was taken on the release before the move.
#[test]
fn the_sign_up_rows_are_the_bytes_they_were_before_the_area_owned_them() {
    let rows = added_rows(|s| {
        let _new = s.sign_up.invites.insert(
            "1d".repeat(32),
            serde_json::from_value(serde_json::json!({
                "createdBy": "alice", "createdAt": 2, "expiresAt": 9, "usesLeft": 3,
            }))
            .unwrap(),
        );
    });
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (k, v) in &rows {
        digest.update(&(k.len() as u64).to_le_bytes());
        digest.update(k);
        digest.update(&(v.len() as u64).to_le_bytes());
        digest.update(v);
    }
    assert_eq!(
        (rows.len(), hex::encode(digest.finish())),
        (
            2,
            "117d9d50dfa99468fa1ecea1d36faad572724863c58c53d2a05dc63624d932ef".to_owned()
        )
    );
}

/// The orgs area's maps are stored under the names they had as `SystemState`'s own fields: an
/// organization with its members, an invite, the invite's directory entry and an organization
/// deleted lately are the same bytes as before the area owned them, so a store or snapshot
/// written before reads back as it was. Their keys are led by their owners' hash since the 1.0 cutover ([`shard::owner_hash`]), which
/// changed them: the digest was taken then, and pins them from that release on.
#[test]
fn the_orgs_rows_are_the_bytes_they_were_before_the_area_owned_them() {
    let rows = added_rows(|s| {
        let _new = s
            .orgs
            .records
            .insert("o1".into(), org("o1", &["alice", "bob"]));
        let _new = s.orgs.invites.insert(
            "1e".repeat(32),
            serde_json::from_value(serde_json::json!({
                "org": "o1", "role": OrgRole::Member, "expiresAt": 9, "usesLeft": 2,
            }))
            .unwrap(),
        );
        let _new = s.orgs.invite_org.insert("1e".repeat(32), "o1".into());
        let _new = s.orgs.held_deleted.insert(
            "o0".into(),
            super::HeldDeletedOrg {
                owner: "alice".into(),
                at: 3,
            },
        );
    });
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (k, v) in &rows {
        digest.update(&(k.len() as u64).to_le_bytes());
        digest.update(k);
        digest.update(&(v.len() as u64).to_le_bytes());
        digest.update(v);
    }
    assert_eq!(
        (rows.len(), hex::encode(digest.finish())),
        (
            11,
            "cbf22fcd64ee621c429ba5a0a86a6502ec36b0ab9878fc836b10a403ba9dd979".to_owned()
        )
    );
}

/// One entry in each map, and each small field set, of the fleet, packages, apps, compute,
/// approvals and deployments areas.
fn fill_remaining_areas(s: &mut SystemState) {
    fn any<T: serde::de::DeserializeOwned>(v: serde_json::Value) -> T {
        serde_json::from_value(v).unwrap()
    }
    use serde_json::json;
    let _new = s.fleet.org_quotas.insert("p".into(), Default::default());
    let _new = s.fleet.pools.insert(
        "big".into(),
        any(json!({"runsPerNode": 1, "maxMemoryMib": 64})),
    );
    let _new = s
        .fleet
        .nodes
        .insert(7, any(json!({"id": 7, "addr": "n7:1"})));
    let _new = s.fleet.removed_nodes.insert(8);
    let _new = s.fleet.draining_nodes.insert(9);
    let _new = s.fleet.node_epoch.insert(7, 2);
    let _new = s.packages.records.insert(
        "pkg".into(),
        any(json!({"name": "pkg", "signerId": "s", "owner": "alice", "versions": {}})),
    );
    let _new = s.packages.bundles.insert(
        "b1".into(),
        any(json!({"hash": "b1", "size": 3, "uploadedBy": "alice"})),
    );
    let _new = s
        .packages
        .publishers
        .insert("pub".into(), Default::default());
    let _new = s.packages.unbound_publishers.insert("pub2".into(), 4);
    let _new = s.packages.package_origins.insert(
        "pkg".into(),
        any(json!({"package": "pkg", "rpId": "x.com", "addedBy": "alice", "addedAt": 1})),
    );
    let _new = s.apps.records.insert("app".into(), any(json!({"appId": "app", "name": "a", "group": 3, "bundle": "b1", "owner": "alice", "org": "o1", "replicas": [1], "createdAt": 1})));
    *s.apps.next_group = 11;
    let _new = s.apps.delegations.insert("alice".into(), BTreeMap::new());
    let _new = s
        .apps
        .moved_out
        .insert("app2".into(), MovedOut::To("o1".into()));
    let _new = s.apps.app_invites.insert(
        "inv".into(),
        any(json!({"app": "app", "expiresAt": 9, "usesLeft": 1})),
    );
    let _new = s.apps.app_file_bytes.insert("app".into(), 5);
    let _new = s.apps.payer_file_bytes.insert("p".into(), 6);
    let _new = s.compute.runs.insert("app".into(), BTreeMap::new());
    *s.compute.next_run_seq = 12;
    let _new = s.compute.run_served.insert("r".into(), 3);
    *s.compute.run_grants = 13;
    let _new = s
        .compute
        .released_runs
        .insert("app".into(), VecDeque::from(["r0".to_owned()]));
    let _new = s
        .approvals
        .operator_outbound
        .insert("signer".into(), Default::default());
    let _new = s.approvals.release_deadlines.insert("1.0.0".into(), 99);
    let _new = s.approvals.operator_releases.insert("1.0.0".into());
    let _new = s.deployments.deployers.insert(
        "alice".into(),
        any(json!({"grantedAt": 1, "grantedBy": "op"})),
    );
    let _new = s.deployments.records.insert("d1".into(), any(json!({"id": "d1", "name": "d", "owner": super::Deployer::Account("alice".into()), "apps": {}, "createdBy": "alice", "createdAt": 1})));
    let _new = s
        .deployments
        .deployment_secrets
        .insert("d1".into(), Default::default());
    let _new = s.deployments.operator_secrets.insert("k".into(), any(json!({"value": "v", "fingerprint": "f", "setAt": 1, "packages": [], "signers": [], "hosts": []})));
    *s.deployments.operator_secrets_version = 14;
    *s.deployments.cluster_owner = Some(super::Deployer::Account("op".into()));
    *s.fleet.price_table = Some(any(
        json!({"version": 1, "fuelPerVcpuSecond": 2, "vcpuSecond": 3, "gibSecond": 4, "connectorGib": 5, "storageGibMonth": 6, "egressGib": 7}),
    ));
    s.fleet.quotas.max_apps_per_account = 21;
    *s.fleet.operator_key = Some(crate::proof::OperatorKey {
        key: "k".into(),
        cluster: "c".into(),
    });
}

/// The fleet, packages, apps, compute, approvals and deployments areas' fields are stored
/// under the names they had as `SystemState`'s own: one entry in each map, and each small
/// field set, are the same bytes as before the areas owned them, so a store or snapshot
/// written before reads back as it was. The digest was taken on the code before the move, then
/// once more for 1.0.0's hard cutover, whose app record leaves out a null `initArgs`.
#[test]
fn the_remaining_areas_rows_are_the_bytes_they_were_before_the_areas_owned_them() {
    let rows = added_rows(fill_remaining_areas);
    let mut digest = ring::digest::Context::new(&ring::digest::SHA256);
    for (k, v) in &rows {
        digest.update(&(k.len() as u64).to_le_bytes());
        digest.update(k);
        digest.update(&(v.len() as u64).to_le_bytes());
        digest.update(v);
    }
    assert_eq!(
        (rows.len(), hex::encode(digest.finish())),
        (
            56,
            "7dd8a3c79d09d561fbb8aa2be17aff1fbbc82644407b8835a667b1a218c20e6d".to_owned()
        )
    );
}

/// The same fields read back from the state's JSON as they were written: the areas'
/// structs are `#[serde(flatten)]`, which hands JSON's map keys to each field as strings, so
/// a map keyed by number (`Fleet::nodes`) reads only with its own key reader.
#[test]
fn the_remaining_areas_read_back_from_json() {
    let mut s = SystemState::default();
    fill_remaining_areas(&mut s);
    let before = serde_json::to_value(&s).unwrap();
    let restored: SystemState = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(&restored).unwrap(), before);
    assert_eq!(restored.fleet.nodes.len(), 1);
    assert_eq!(restored.fleet.node_epoch.get(&7), Some(&2));
}

/// The id a founding drew and when it was are rows of their own; a cluster never founded again
/// writes none, so its state reads and writes as one from before.
#[test]
fn what_a_founding_noted_reads_back() {
    round_trip(
        |s| *s.founding_id = Some("00ff".into()),
        |s| s.founding_id.clone(),
        &Some("00ff".to_owned()),
    );
    for backup_at in [Some(8000), None] {
        let again = super::FoundedAgain {
            at: 9000,
            backup_at,
        };
        round_trip(
            |s| *s.founded_again = Some(again),
            |s| *s.founded_again,
            &Some(again),
        );
    }
    let plain = serde_json::to_value(SystemState::default()).unwrap();
    assert!(plain.get("foundingId").is_none(), "{plain}");
    assert!(plain.get("foundedAgain").is_none(), "{plain}");
}

/// The differences of an app group are a row of its own, which reads back whole; a state without
/// one writes no row, so it reads and writes as one from before.
#[test]
fn a_difference_reads_back() {
    let digests = [(1, "aa".into()), (2, "bb".into())].into();
    let record = super::DifferenceRecord {
        app: "app".into(),
        open: vec![super::Sighting::of(9, 1, &digests).unwrap()],
        full: true,
        full_by: [(1, 5)].into(),
        from: Some(9),
        decided_at: Some(7),
        settled: [(
            4,
            serde_json::from_value(serde_json::json!({ "index": 3 })).unwrap(),
        )]
        .into(),
    };
    round_trip(
        |s| {
            let _new = s.apps.differences.insert(3, record.clone());
        },
        |s| s.apps.differences.get(&3).cloned(),
        &Some(record.clone()),
    );
    round_trip(
        |s| {
            let _new = s.apps.earlier_groups.insert("app".into(), [3, 5].into());
        },
        |s| s.apps.earlier_groups.get("app").cloned(),
        &Some([3, 5].into()),
    );
    let plain = serde_json::to_value(SystemState::default()).unwrap();
    assert!(plain.get("differences").is_none(), "{plain}");
    assert!(plain.get("earlierGroups").is_none(), "{plain}");
}

/// The rows of the families that ranges split are led by their owner's hash
/// ([`shard::owner_hash`]): an account's record and activity, the account index of its
/// passkeys, a session's revocation and the session index of its tokens, an organization's
/// record and its members' rows. So the rows of one range of a family are one contiguous
/// range of keys.
#[test]
fn the_families_rows_are_led_by_their_owners_hash() {
    let rows = added_rows(|s| {
        let _new = s.accounts.records.insert("alice".into(), account("alice"));
        let _new = s.accounts.credentials.insert("cred".into(), "alice".into());
        let _new = s
            .sessions
            .refresh
            .insert("h1".into(), session("alice", "s1"));
        s.sessions.revoke("s2", 7);
        let _prev = s
            .orgs
            .records
            .insert("acme".into(), org("acme", &["alice"]));
    });
    let keys: Vec<Vec<KeyPart>> = rows.iter().filter_map(|(k, _)| key::decode(k)).collect();
    let has = |parts: &[KeyPart]| keys.iter().any(|k| k.as_slice() == parts);
    let s = |v: &str| KeyPart::Str(v.into());
    let (alice, s1, s2, acme) = (
        rows::lead(shard::Family::Accounts, "alice"),
        rows::lead(shard::Family::Sessions, "s1"),
        rows::lead(shard::Family::Sessions, "s2"),
        rows::lead(shard::Family::Orgs, "acme"),
    );
    assert_eq!(
        alice,
        KeyPart::Int(i128::from(shard::owner_hash(
            shard::Family::Accounts,
            "alice"
        )))
    );
    assert!(has(&[s("accounts"), s("r"), alice.clone(), s("alice")]));
    let cred = rows::lead(shard::Family::Accounts, "cred");
    assert!(has(&[s("credentials"), s("r"), cred.clone(), s("cred")]));
    assert!(has(&[
        s("credentials"),
        s("i"),
        s("account"),
        alice.clone(),
        s("alice"),
        cred,
        s("cred")
    ]));
    let h1 = rows::lead(shard::Family::Sessions, "h1");
    assert!(has(&[
        s("refresh"),
        s("i"),
        s("session"),
        s1,
        s("s1"),
        h1.clone(),
        s("h1")
    ]));
    assert!(has(&[
        s("refresh"),
        s("i"),
        s("account"),
        alice,
        s("alice"),
        h1,
        s("h1")
    ]));
    assert!(has(&[s("revokedAt"), s("r"), s2, s("s2")]));
    assert!(has(&[s("orgs"), s("m"), acme.clone(), s("acme")]));
    let org_key = KeyPart::Bytes(key::encode(&[s("acme")]));
    assert!(has(&[
        s("orgMembers"),
        s("c"),
        acme,
        org_key,
        s("m"),
        s("alice")
    ]));
}

/// A find on an index led by its owners' hash with the owner alone would find nothing; in a
/// debug build it stops instead, so a caller that forgot the lead fails its tests.
#[test]
#[should_panic(expected = "led by its owner's hash")]
fn a_find_on_a_led_index_without_its_lead_stops() {
    let s = SystemState::default();
    let _ = s
        .accounts
        .credentials
        .find("account", &[KeyPart::Str("alice".into())], None, None);
}

/// Root keeps each organization's members that have no account ([`super::Orgs::waiting`])
/// exact as entries change its records: a member added without an account waits, one with an
/// account does not, the account's making ends the wait, a member who leaves waits no more,
/// and a deleted organization has no entry.
#[test]
fn root_knows_which_members_still_wait_for_an_account() {
    let (group, mut s) = attached();
    let _new = s.accounts.records.insert("alice".into(), account("alice"));
    let _prev = s
        .orgs
        .records
        .insert("acme".into(), org("acme", &["alice"]));
    commit(&group, &mut s);
    assert!(s.orgs.none_waiting("acme"), "alice has an account");

    let o = s.orgs.records.get_mut("acme").unwrap();
    let _prev = o.members.insert("bob".into(), OrgRole::Member);
    let _prev = o.members.insert("carol".into(), OrgRole::Member);
    commit(&group, &mut s);
    let waiting = |s: &SystemState| s.orgs.waiting.get("acme").cloned().unwrap_or_default();
    assert_eq!(waiting(&s), ["bob".to_owned(), "carol".to_owned()].into());
    assert_eq!(waiting(&reopened(&group)), waiting(&s), "stored");

    let _new = s.accounts.records.insert("bob".into(), account("bob"));
    s.orgs.account_made("bob");
    commit(&group, &mut s);
    assert_eq!(waiting(&s), ["carol".to_owned()].into());

    let _gone = s
        .orgs
        .records
        .get_mut("acme")
        .unwrap()
        .members
        .remove("carol");
    commit(&group, &mut s);
    assert!(s.orgs.none_waiting("acme"), "carol left");
    assert!(s.orgs.waiting.is_empty());

    let _prev = s
        .orgs
        .records
        .get_mut("acme")
        .unwrap()
        .members
        .insert("dave".into(), OrgRole::Member);
    commit(&group, &mut s);
    assert!(!s.orgs.none_waiting("acme"));
    let _gone = s.orgs.records.remove("acme");
    commit(&group, &mut s);
    assert!(s.orgs.waiting.is_empty(), "the organization went");
    assert!(reopened(&group).orgs.waiting.is_empty());
}

/// A tenant keeps no waiting set: its accounts are those it was handed, not root's.
#[test]
fn a_tenant_keeps_no_waiting_set() {
    let (group, mut s) = attached();
    s.own_org = Some("acme".into());
    let _prev = s.orgs.records.insert("acme".into(), org("acme", &["bob"]));
    commit(&group, &mut s);
    assert!(s.orgs.waiting.is_empty());
}

/// A read outside `apply` is served from the accounts table's cache once read
/// ([`rows::Collection::CACHED`]): the second read reads no row. A committed write drops the
/// cached record, and a write that has not committed is never cached.
#[test]
fn a_cached_record_is_dropped_by_a_committed_write() {
    let (group, mut s) = attached();
    let named = |name: &str| -> crate::types::Account {
        serde_json::from_value(serde_json::json!({
            "accountId": "alice", "name": name, "createdAt": 1, "passkeys": [],
        }))
        .unwrap()
    };
    let _new = s.accounts.records.insert("alice".into(), named("old"));
    commit(&group, &mut s);
    let store = s.store().unwrap().clone();
    assert_eq!(s.accounts.records.get("alice").unwrap().name, "old");
    let reads = store.reads();
    assert_eq!(s.accounts.records.get("alice").unwrap().name, "old");
    assert_eq!(store.reads(), reads, "served from the cache");
    assert_eq!(s.accounts.records.cached(), 1);

    let _new = s.accounts.records.insert("alice".into(), named("new"));
    assert_eq!(s.accounts.records.cached(), 0, "the write dropped it");
    let mut tx = group.tx();
    s.flush(&mut tx);
    // Written, not committed: read from the batch's rows, and not cached.
    assert_eq!(s.accounts.records.get("alice").unwrap().name, "new");
    assert_eq!(s.accounts.records.cached(), 0);
    tx.commit();
    s.committed();
    assert_eq!(s.accounts.records.get("alice").unwrap().name, "new");
    assert_eq!(s.accounts.records.cached(), 1);
}

/// A store opened again over rows that changed under it (a snapshot install) reads them, not
/// what the cache held before.
#[test]
fn a_snapshot_install_drops_the_cached_records() {
    let (group, mut s) = attached();
    let named = |name: &str| -> crate::types::Account {
        serde_json::from_value(serde_json::json!({
            "accountId": "alice", "name": name, "createdAt": 1, "passkeys": [],
        }))
        .unwrap()
    };
    let _new = s.accounts.records.insert("alice".into(), named("old"));
    commit(&group, &mut s);
    assert_eq!(s.accounts.records.get("alice").unwrap().name, "old");
    assert_eq!(s.accounts.records.cached(), 1);

    // The snapshot: another replica's rows, put under this one.
    let (other, mut theirs) = attached();
    let _new = theirs
        .accounts
        .records
        .insert("alice".into(), named("installed"));
    commit(&other, &mut theirs);
    let mut tx = group.tx();
    for (k, v) in theirs.to_rows().unwrap() {
        tx.put(k, v);
    }
    tx.commit();
    s.attach(Store::new(std::sync::Arc::new(group.clone())));
    assert_eq!(s.accounts.records.get("alice").unwrap().name, "installed");
}

/// A move that waits in its target reads back after a restart, from a snapshot and from JSON.
#[test]
fn a_move_that_waits_reads_back_as_it_was_written() {
    let (group, mut s) = attached();
    let waiting = serde_json::json!({
        "judged": {
            "app": {
                "appId": "app", "name": "a", "group": 3, "bundle": "b1", "owner": "alice",
                "org": "o1", "replicas": [1], "createdAt": 1
            },
            "reached": [["alice", "member"]], "ownerReached": true, "nonce": "n"
        },
        "actor": "alice", "to": "o1"
    });
    let _new =
        (s.apps.waiting_moves).insert("app".into(), serde_json::from_value(waiting).unwrap());
    let to = "o1".to_owned();
    let gone = MovedOut::By {
        to,
        nonce: "n".into(),
    };
    let _new = s.apps.moved_out.insert("app2".into(), gone);
    let _new = s.apps.moved_in.insert("app3".into(), "n".into());
    let notes = |s: &SystemState| {
        let apps = &s.apps;
        serde_json::json!([
            apps.waiting_moves["app"],
            apps.moved_out["app2"],
            apps.moved_in["app3"]
        ])
    };
    let written = notes(&s);
    commit(&group, &mut s);
    let rows = s.to_rows().unwrap();
    let copy = SystemState::from_rows(rows.iter().map(|(k, v)| (k.as_slice(), v.as_slice())));
    let read: SystemState = serde_json::from_value(serde_json::to_value(&s).unwrap()).unwrap();
    for s in [reopened(&group), copy.unwrap(), read] {
        assert_eq!(notes(&s), written);
    }
}

/// While an entry applies, a read reads the rows and leaves the cache as it was.
#[test]
fn apply_reads_the_rows_not_the_cache() {
    let (group, mut s) = attached();
    let _new = s.accounts.records.insert("alice".into(), account("alice"));
    commit(&group, &mut s);
    let store = s.store().unwrap().clone();
    store.applying(true);
    let reads = store.reads();
    let _ = s.accounts.records.get("alice");
    let _ = s.accounts.records.get("alice");
    assert!(store.reads() >= reads + 2, "each read reads the row");
    assert_eq!(s.accounts.records.cached(), 0);
    store.applying(false);
}

/// A key has no limit of its own in the node's store: an id as long as the largest entry is
/// absent, then written, indexed and read back as any other.
#[test]
fn an_id_of_any_length_reads_back_in_it_and_after() {
    let long = "\0".repeat(1 << 20);
    round_trip(
        |s| {
            assert!(!s.accounts.credentials.contains_key(&long));
            let _new = s.accounts.credentials.insert(long.clone(), "alice".into());
            let _new = s.accounts.records.insert(long.clone(), account("a"));
        },
        |s| {
            let of_alice = rows::owned(shard::Family::Accounts, "alice");
            let found = (s.accounts.credentials).find("account", &of_alice, None, None);
            (
                s.accounts.records.contains_key(&long),
                s.accounts.credentials.iter().any(|(id, _)| id == long),
                found.iter().any(|(id, _)| *id == long),
            )
        },
        &(true, true, true),
    );
}
