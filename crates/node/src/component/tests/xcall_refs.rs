//! The refs an xcall carries: what a send resolves and refuses, and the sources a record names
//! for the bytes it received from other apps.

use super::*;
use crate::component::blobs::{
    files_overflow, sources_overflow, taint_of, BlobRecord, BlobTable, FileSeal, BLOB_IDLE_MS,
    MAX_REF_SOURCES,
};
use crate::component::jobs::job_file_id;
use crate::component::xcall::{
    delivery_refs, XcallHead, XcallOut, TOO_MANY_ORIGINS, UNRESOLVED_REF,
};

fn sends(refs: &[String]) -> Vec<XcallOut> {
    vec![XcallOut {
        refs: refs.to_vec(),
        app: "b".into(),
        method: "m".into(),
        args: Value::Null,
        on_behalf_of: None,
        budget: None,
    }]
}

fn sources(table: &BlobTable, n: u8) -> Vec<String> {
    let seal: &FileSeal = &table.records[&FileMark::fixture_id(n)].file;
    seal.sources.clone()
}

fn names(apps: &[&str]) -> Vec<String> {
    apps.iter().map(|a| (*a).to_owned()).collect()
}

#[test]
fn received_bytes_name_every_app_they_came_from_and_only_a_client_s_bytes_clear_the_names() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let from = |app: &str| (format!("app:{app}"), names(&[app]));
    for app in ["b", "a", "b"] {
        let (uploader, named) = from(app);
        table.add_received(&mut tx, &mark(1), 1, uploader, &named);
    }
    assert_eq!(sources(&table, 1), names(&["a", "b"]));

    table.add_file(&mut tx, &mark(1), 2, &[]);
    table.add_output(&mut tx, &mark(1), 3, &[]);
    assert_eq!(sources(&table, 1), names(&["a", "b"]), "made here: kept");
    table.add_output(&mut tx, &mark(1), 4, &names(&["c", "a"]));
    assert_eq!(sources(&table, 1), names(&["a", "b", "c"]), "a run's");
    table.add_uploaded(&mut tx, &mark(1), 5, Some("account:x".into()));
    assert_eq!(sources(&table, 1), Vec::<String>::new(), "a client's");
    let (uploader, named) = from("c");
    table.add_received(&mut tx, &mark(1), 6, uploader, &named);
    assert_eq!(sources(&table, 1), Vec::<String>::new(), "still its own");
    table.add_output(&mut tx, &mark(1), 7, &names(&["d"]));
    assert_eq!(sources(&table, 1), Vec::<String>::new(), "its own too");

    table.add_uploaded(&mut tx, &mark(2), 1, Some("account:x".into()));
    let (uploader, named) = from("a");
    table.add_received(&mut tx, &mark(2), 2, uploader, &named);
    assert_eq!(sources(&table, 2), Vec::<String>::new(), "uploaded first");
}

#[test]
fn a_new_file_a_run_makes_takes_the_origins_of_what_it_read_sorted_once() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    table.add_output(&mut tx, &mark(1), 1, &names(&["b", "a", "b"]));
    table.add_file(&mut tx, &mark(2), 1, &names(&["c"]));
    table.add_log(&mut tx, &mark(3), 1, &names(&["a"]));
    table.add_output(&mut tx, &mark(4), 1, &[]);
    assert_eq!(sources(&table, 1), names(&["a", "b"]));
    assert_eq!(sources(&table, 2), names(&["c"]));
    assert_eq!(sources(&table, 3), names(&["a"]));
    assert!(sources(&table, 4).is_empty());
}

fn input(n: u8) -> crate::component::RunInputRef {
    crate::component::RunInputRef {
        id: fid(n),
        size: 5,
        sha256: String::new(),
    }
}

#[test]
fn a_run_inherits_the_origins_of_every_file_it_read_and_never_more_than_a_file_may_name() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    table.add_received(&mut tx, &mark(1), 1, "app:a".into(), &names(&["a", "b"]));
    table.add_received(&mut tx, &mark(2), 1, "app:c".into(), &names(&["b", "c"]));
    table.add_file(&mut tx, &mark(3), 1, &[]);
    fn read(table: &BlobTable, ins: &[u8], outs: &[FileMark]) -> Option<Vec<String>> {
        let inputs: Vec<_> = ins.iter().map(|n| input(*n)).collect();
        taint_of(&table.records, &inputs, outs)
    }
    assert_eq!(read(&table, &[1, 2, 3], &[]), Some(names(&["a", "b", "c"])));
    assert_eq!(read(&table, &[3], &[]), Some(Vec::new()), "own files only");
    assert_eq!(read(&table, &[], &[]), Some(Vec::new()));
    assert_eq!(read(&table, &[1, 9], &[]), None, "a file the app lost");

    let many: Vec<String> = (0..MAX_REF_SOURCES).map(|n| format!("app{n:03}")).collect();
    table.add_received(&mut tx, &mark(4), 1, "app:a".into(), &many);
    assert_eq!(read(&table, &[4], &[]), Some(many), "exactly the most");
    assert_eq!(read(&table, &[1, 4], &[]), None, "over the most");
    let over = read(&table, &[1], &[mark(4)]);
    assert_eq!(over, None, "an output's record would pass it");
    assert_eq!(read(&table, &[1], &[mark(5)]), Some(names(&["a", "b"])));
}

fn scan(table: &BlobTable, uploader: &str) -> usize {
    (table.records.values())
        .filter(|r| r.refs == 0 && r.file.uploader.as_deref() == Some(uploader))
        .count()
}

#[test]
fn the_unreferenced_refs_each_sender_left_are_counted_as_they_are_added_referenced_and_collected() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let counts = |t: &BlobTable| {
        let each = ["app:a", "app:b", "app:c"].map(|u| (t.unreferenced_from(u), scan(t, u)));
        assert!(
            each.iter().all(|(held, scanned)| held == scanned),
            "{each:?}"
        );
        each.map(|(held, _)| held)
    };
    assert_eq!(counts(&table), [0, 0, 0]);
    for (n, by) in [(1, "a"), (2, "a"), (3, "b")] {
        table.add_received(&mut tx, &mark(n), 1, format!("app:{by}"), &names(&[by]));
    }
    assert_eq!(
        counts(&table),
        [2, 1, 0],
        "one sender's refs are not another's"
    );
    table.add_received(&mut tx, &mark(1), 2, "app:b".into(), &names(&["b"]));
    assert_eq!(
        counts(&table),
        [2, 1, 0],
        "a file held already keeps its sender"
    );

    let deltas = |n: u8, d: i64| BTreeMap::from([(FileMark::fixture_id(n), d)]);
    table.count(&mut tx, &deltas(1, 1), 3);
    assert_eq!(counts(&table), [1, 1, 0], "referenced");
    table.count(&mut tx, &deltas(1, -1), 4);
    assert_eq!(counts(&table), [2, 1, 0], "unreferenced again");
    table.add_received(&mut tx, &mark(6), 4, "app:c".into(), &names(&["c"]));
    assert_eq!(counts(&table), [2, 1, 1]);

    let _gone = table.expire(&mut tx, 1 + BLOB_IDLE_MS);
    assert_eq!(counts(&table), [1, 0, 1], "the idle ones were collected");
    table.forget(&mut tx, &FileMark::fixture_id(1));
    table.forget(&mut tx, &FileMark::fixture_id(6));
    assert_eq!(counts(&table), [0, 0, 0], "forgotten");

    table.add_received(&mut tx, &mark(7), 5, "app:b".into(), &names(&["b"]));
    tx.commit().unwrap();
    let mut other = BlobTable::default();
    other.load(&state).unwrap();
    assert_eq!(counts(&other), [0, 1, 0], "rebuilt from the rows");
}

#[test]
fn a_send_naming_a_ref_it_cannot_resolve_is_dead_lettered_whole_and_takes_no_number() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    table.add_file(&mut tx, &mark(1), 1, &[]);
    let tables = &rig.machine.state.component.tables;
    let mut head = XcallHead::default();
    for unresolved in [fid(9), "not hex".to_owned()] {
        let refs = [fid(1), unresolved];
        head.send(&mut tx, tables, &sends(&refs), true, (5, "s"), &mut table);
    }
    assert_eq!((head.first, head.next, head.dead_next), (0, 0, 2));
    let letter = tables.dead_letters().get(&0).unwrap();
    assert_eq!((letter.app.as_str(), letter.seq), ("b", 0));
    assert!(letter.reason.contains("ref"), "{}", letter.reason);
    assert!(tables.outbox().get(&0).is_none());
}

#[test]
fn a_send_of_a_run_scoped_file_is_dead_lettered() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let scoped = FileMark {
        scope: Some("run-1".into()),
        ..mark(1)
    };
    table.add_output(&mut tx, &scoped, 1, &[]);
    assert!(table.is_scoped(&FileMark::fixture_id(1)));
    let tables = &rig.machine.state.component.tables;
    let mut head = XcallHead::default();
    head.send(
        &mut tx,
        tables,
        &sends(&[fid(1)]),
        true,
        (5, "s"),
        &mut table,
    );
    assert_eq!((head.next, head.dead_next), (0, 1));
}

#[test]
fn a_send_that_would_name_too_many_origins_is_dead_lettered_whole_and_takes_no_number() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let many: Vec<String> = (0..MAX_REF_SOURCES).map(|n| format!("app{n:03}")).collect();
    table.add_received(&mut tx, &mark(1), 1, "app:a".into(), &many);
    let tables = &rig.machine.state.component.tables;
    let mut head = XcallHead::default();
    head.send(
        &mut tx,
        tables,
        &sends(&[fid(1)]),
        true,
        (5, "zzz"),
        &mut table,
    );
    assert_eq!((head.first, head.next, head.dead_next), (0, 0, 1));
    assert_eq!(
        tables.dead_letters().get(&0).unwrap().reason,
        TOO_MANY_ORIGINS
    );
    head.send(
        &mut tx,
        tables,
        &sends(&[fid(1)]),
        true,
        (5, "app000"),
        &mut table,
    );
    assert_eq!((head.first, head.next), (0, 1), "an origin already named");
}

#[test]
fn a_send_queues_only_the_ids_of_its_refs() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    table.add_file(&mut tx, &mark(1), 1, &[]);
    table.add_received(&mut tx, &mark(2), 1, "app:a".into(), &names(&["a"]));
    let tables = &rig.machine.state.component.tables;
    let mut head = XcallHead::default();
    let ids = [fid(1), fid(2)];
    head.send(&mut tx, tables, &sends(&ids), true, (5, "s"), &mut table);
    assert_eq!(tables.outbox().get(&0).unwrap().refs, ids);
}

#[test]
fn a_delivery_names_the_origins_the_record_holds_by_then() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    table.add_received(&mut tx, &mark(1), 1, "app:a".into(), &names(&["a"]));
    let ids = [fid(1)];
    let via = |table: &BlobTable| {
        let refs = delivery_refs(&ids, table, "s").unwrap();
        (refs[0].mark.id.clone(), refs[0].via("s"))
    };
    assert_eq!(via(&table), (fid(1), names(&["a", "s"])));
    table.add_received(&mut tx, &mark(1), 2, "app:b".into(), &names(&["b"]));
    assert_eq!(via(&table).1, names(&["a", "b", "s"]));
}

#[test]
fn a_delivery_of_a_ref_the_sender_no_longer_holds_is_refused() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    table.add_file(&mut tx, &mark(1), 1, &[]);
    let ids = [fid(1), fid(2)];
    let e = delivery_refs(&ids, &table, "s").unwrap_err();
    assert_eq!(e, UNRESOLVED_REF);
    table.add_log(&mut tx, &mark(2), 1, &[]);
    let e = delivery_refs(&ids, &table, "s").unwrap_err();
    assert_eq!(e, UNRESOLVED_REF, "a log is not sendable");
}

#[test]
fn a_delivery_that_would_name_too_many_origins_is_refused_with_its_own_reason() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let many: Vec<String> = (0..MAX_REF_SOURCES).map(|n| format!("app{n:03}")).collect();
    table.add_received(&mut tx, &mark(1), 1, "app:a".into(), &many);
    let ids = [fid(1)];
    let e = delivery_refs(&ids, &table, "zzz").unwrap_err();
    assert_eq!(e, TOO_MANY_ORIGINS);
    assert!(
        delivery_refs(&ids, &table, "app000").is_ok(),
        "already named"
    );
}

#[test]
fn files_a_result_method_makes_may_not_pass_the_origin_cap() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let many: Vec<String> = (0..MAX_REF_SOURCES).map(|n| format!("app{n:03}")).collect();
    table.add_received(&mut tx, &mark(1), 1, "app:a".into(), &many);
    let files = [mark(2), mark(1)];
    assert!(!files_overflow(&table.records, &files, &many[..3]));
    assert!(files_overflow(&table.records, &files, &names(&["new"])));
    assert!(!files_overflow(
        &table.records,
        &files[..1],
        &names(&["new"])
    ));
}

#[test]
fn a_file_may_name_only_so_many_origins() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let many: Vec<String> = (0..MAX_REF_SOURCES).map(|n| format!("app{n:03}")).collect();
    table.add_received(&mut tx, &mark(1), 1, "app:a".into(), &many);
    let id = FileMark::fixture_id(1);
    assert!(
        !sources_overflow(&table.records, &id, &many[..3]),
        "already named"
    );
    assert!(sources_overflow(&table.records, &id, &names(&["new"])));
    assert!(!sources_overflow(
        &table.records,
        &FileMark::fixture_id(2),
        &names(&["new"])
    ));
}

#[test]
fn an_xcall_naming_a_job_file_is_dead_lettered_even_by_its_exact_key() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    let key = crate::component::parse_hex32(&job_file_id("j0-1-0", &mark(1).id)).unwrap();
    let (_, record) = BlobRecord::sealed(&mark(1), 1).unwrap();
    assert!(table.add_job_file(&mut tx, key, record, 1));
    let mut head = XcallHead::default();
    let tables = &rig.machine.state.component.tables;
    head.send(
        &mut tx,
        tables,
        &sends(&[hex::encode(key)]),
        true,
        (5, "s"),
        &mut table,
    );
    assert_eq!((head.next, head.dead_next), (0, 1));
    assert_eq!(
        tables.dead_letters().get(&0).unwrap().reason,
        UNRESOLVED_REF
    );
}

#[test]
fn a_log_or_held_file_is_dead_lettered_not_queued() {
    for (log, held) in [(true, false), (false, true)] {
        let rig = Rig::new();
        let state = rig.engine.group_state(5);
        let mut tx = StateTx::new(&state);
        let mut table = BlobTable::default();
        if log {
            table.add_log(&mut tx, &mark(1), 1, &[]);
        } else {
            table.add_file(&mut tx, &mark(1), 1, &[]);
            table.hold(&mut tx, &FileMark::fixture_id(1));
        }
        let mut head = XcallHead::default();
        let tables = &rig.machine.state.component.tables;
        head.send(
            &mut tx,
            tables,
            &sends(&[fid(1)]),
            true,
            (5, "s"),
            &mut table,
        );
        assert_eq!((head.next, head.dead_next), (0, 1), "log {log} held {held}");
    }
}
