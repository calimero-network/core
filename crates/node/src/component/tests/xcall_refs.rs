//! The refs an xcall carries: what a send resolves and refuses, and the sources a record names
//! for the bytes it received from other apps.

use super::*;
use crate::component::blobs::{sources_overflow, BlobTable, FileSeal, MAX_REF_SOURCES};
use crate::component::xcall::{OutRef, XcallHead, XcallOut};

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
    let seal = table.records[&FileMark::fixture_id(n)].file.as_ref();
    seal.map(|s: &FileSeal| s.sources.clone()).unwrap()
}

fn names(apps: &[&str]) -> Vec<String> {
    apps.iter().map(|a| (*a).to_owned()).collect()
}

#[test]
fn received_bytes_name_every_app_they_came_from_and_an_own_mark_clears_the_names() {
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
    assert_eq!(sources(&table, 1), Vec::<String>::new(), "made here too");
    let (uploader, named) = from("c");
    table.add_received(&mut tx, &mark(1), 3, uploader, &named);
    assert_eq!(sources(&table, 1), Vec::<String>::new(), "still its own");

    table.add_uploaded(&mut tx, &mark(2), 1, Some("account:x".into()));
    let (uploader, named) = from("a");
    table.add_received(&mut tx, &mark(2), 2, uploader, &named);
    assert_eq!(sources(&table, 2), Vec::<String>::new(), "uploaded first");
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
        head.send(&mut tx, tables, &sends(&refs), true, 5, &mut table);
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
    head.send(&mut tx, tables, &sends(&[fid(1)]), true, 5, &mut table);
    assert_eq!((head.next, head.dead_next), (0, 1));
}

#[test]
fn a_send_carries_the_sources_the_record_names_of_each_ref() {
    let rig = Rig::new();
    let state = rig.engine.group_state(5);
    let mut tx = StateTx::new(&state);
    let mut table = BlobTable::default();
    table.add_file(&mut tx, &mark(1), 1, &[]);
    table.add_received(&mut tx, &mark(2), 1, "app:a".into(), &names(&["a"]));
    let tables = &rig.machine.state.component.tables;
    let mut head = XcallHead::default();
    head.send(
        &mut tx,
        tables,
        &sends(&[fid(1), fid(2)]),
        true,
        5,
        &mut table,
    );
    let out = tables.outbox().get(&0).unwrap();
    let refs: Vec<(&str, &[String])> = (out.refs.iter())
        .map(|r: &OutRef| (r.mark.id.as_str(), r.sources.as_slice()))
        .collect();
    let (one, two) = (fid(1), fid(2));
    assert_eq!(
        refs,
        [(one.as_str(), &[][..]), (two.as_str(), &names(&["a"])[..])]
    );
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
        head.send(&mut tx, tables, &sends(&[fid(1)]), true, 5, &mut table);
        assert_eq!((head.next, head.dead_next), (0, 1), "log {log} held {held}");
    }
}
