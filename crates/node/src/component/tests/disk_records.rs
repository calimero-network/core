//! A machine whose records are on disk (`crate::component::records`) against one that holds them in memory.

use super::*;

/// The same entries leave the same answers, digests, reads and figures, wherever the records are.
#[test]
fn records_on_disk_read_as_those_in_memory() {
    let mut rigs = [Rig::keeping(&[]), Rig::keeping(records::ON_DISK)];
    for r in &mut rigs {
        let _i = r.apply(1, &init(0));
        let _a = r.apply(
            2,
            &call(1, None, vec![w("a", "1"), w("b", "22"), w("c", "3")]),
        );
        let held = r.machine.view();
        let gone = Write {
            value: None,
            ..w("c", "")
        };
        let _a = r.apply(3, &call(2, None, vec![w("a", "111"), gone]));
        assert_eq!(held.get(b"a", false), Ok(Some(b"1".to_vec())));
        assert_eq!(held.range(b"", b"", false, false).count(), 3);
    }
    let [memory, disk] = &rigs;
    assert_eq!(memory.machine.state.component.kv.len(), 2);
    assert!(disk.machine.state.component.kv.is_empty());
    for reverse in [false, true] {
        let rows = |r: &Rig| -> Vec<_> {
            let view = r.machine.view();
            let rows = view.range(b"", b"", reverse, false).collect();
            rows
        };
        assert_eq!(rows(memory), rows(disk));
    }
    let stats = |r: &Rig| json!(r.machine.storage_stats());
    assert_eq!(stats(memory)["bytes"], json!(7));
    assert_eq!(stats(memory), stats(disk));
    let blobs = |r: &Rig| r.machine.state.component.blobs.records.clone();
    assert_eq!(blobs(memory), blobs(disk));
}

/// A view that cannot read its rows says so: it is never an app without records.
#[test]
fn a_view_that_cannot_read_the_disk_fails() {
    let mut r = Rig::keeping(records::ON_DISK);
    let _i = r.apply(1, &init(0));
    let _a = r.apply(2, &call(1, None, vec![w("a", "1")]));
    let view = r.machine.view();
    calimero_log::testing::fail_state_reads(r._dir.path(), 5);
    let (got, scanned) = (
        view.get(b"a", false),
        view.range(b"", b"", false, false).next(),
    );
    calimero_log::testing::heal_state_reads(r._dir.path(), 5);
    assert_eq!(got, Err(host::ReadFault::Failed));
    assert_eq!(scanned, Some(Err(host::ReadFault::Failed)));
}
