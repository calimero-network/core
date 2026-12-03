//! Live views: the read set a view records of what it read.

use calimero_app_host::{
    stored_key, HostCore, InvocationKind, Status, SystemRead, Usage, GENERATION, MAX_SYSTEM_READS,
};

use crate::common::{base, core_for, inv};

/// A recorded view's read set holds the keys it got and the part of each range it scanned:
/// a write past where a cursor stopped does not touch it.
#[test]
fn a_view_records_what_it_read() {
    let state = base(&[(b"a", b"1"), (b"b", b"2"), (b"c", b"3"), (b"x", b"9")]);
    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    assert_eq!(host.storage_get(b"x"), Ok(Some(b"9".to_vec())));
    let cursor = host.range_open(b"a", b"d", false).unwrap();
    assert_eq!(host.range_next(cursor, 2).unwrap().len(), 2);
    host.range_close(cursor);
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    let set = out.read_set.unwrap();
    assert!(set.unbounded().is_none());
    let touched = |k: &[u8]| set.touches_key(&stored_key(GENERATION, k));
    assert!(touched(b"x"));
    assert!(touched(b"a"));
    assert!(touched(b"b"));
    assert!(touched(b"ab"));
    assert!(!touched(b"c"));
    assert!(!touched(b"y"));

    // Without `with_read_set` nothing is recorded.
    let host = core_for(&state, &inv(InvocationKind::View));
    let _ = host.storage_get(b"x");
    let out = host.finish(Status::Ok, Vec::new(), Usage::default());
    assert!(out.read_set.is_none());
}

/// A view's read set names each system fact it read (and only those), the clock, blobs and
/// the caller apart: state reads alone name none of them.
#[test]
fn a_view_records_which_system_facts_it_read() {
    let state = base(&[(b"a", b"1")]);
    let finish = |host: HostCore| {
        host.finish(Status::Ok, Vec::new(), Usage::default())
            .read_set
            .unwrap()
    };
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.storage_get(b"a");
    let set = finish(host);
    assert!(!set.reads_system());
    assert!(!set.reads_clock() && !set.reads_blobs() && !set.reads_caller());

    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.org();
    let _ = host.org_role("ada");
    let _ = host.in_team("bob", "t");
    let _ = host.orgs_of("cy");
    let set = finish(host);
    let reads: Vec<_> = set.system_reads().unwrap().iter().cloned().collect();
    assert_eq!(
        reads,
        vec![
            SystemRead::App,
            SystemRead::Role("ada".into()),
            SystemRead::OrgsOf("cy".into()),
            SystemRead::Team {
                account: "bob".into(),
                team: "t".into()
            },
        ]
    );
    assert!(!set.reads_caller());

    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.grant_scope();
    let _ = host.wall_ms();
    let set = finish(host);
    assert!(set.reads_caller() && set.reads_clock());
    assert_eq!(
        set.system_reads()
            .unwrap()
            .iter()
            .cloned()
            .collect::<Vec<_>>(),
        vec![SystemRead::Grant("ada".into())]
    );

    // A sealed file's metadata and uploader are the app's blobs, as `blobs_info` is.
    for read in [
        (|h: &HostCore| drop(h.files_info("f"))) as fn(&HostCore),
        |h: &HostCore| drop(h.files_uploader("f")),
    ] {
        let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
        read(&host);
        assert!(finish(host).reads_blobs());
    }

    // Past the cap the set reads "anything in the system", not a cut-down list.
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    for i in 0..=MAX_SYSTEM_READS {
        let _ = host.org_role(&i.to_string());
    }
    let set = finish(host);
    assert!(set.reads_system());
    assert!(set.system_reads().is_none());
}

/// The log index a view reads at moves with every entry the app applies, as its clock does:
/// a view that read it is re-run on every entry, never left answering an old index.
#[test]
fn a_view_that_reads_the_applied_index_follows_every_entry() {
    let state = base(&[(b"a", b"1")]);
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let _ = host.applied_index();
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.reads_clock());
}

/// A cursor read to its end covers its whole range, even when the view never closed it.
#[test]
fn an_exhausted_cursor_covers_its_range() {
    let state = base(&[(b"a", b"1")]);
    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"a", b"d", false).unwrap();
    assert_eq!(host.range_next(cursor, 10).unwrap().len(), 1);
    assert!(host.range_next(cursor, 10).unwrap().is_empty());
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.touches_key(&stored_key(GENERATION, b"c")));
    assert!(!set.touches_key(&stored_key(GENERATION, b"d")));
}

/// A reverse cursor closed early covers from the last key it returned to its end; an
/// empty range read to its end covers the whole range, so the first key written into it
/// touches the view; a range's end is never in it.
#[test]
fn reverse_and_empty_scans_cover_what_the_view_saw() {
    let state = base(&[(b"a", b"1"), (b"b", b"2"), (b"c", b"3")]);
    let touched =
        |set: &calimero_app_host::ReadSet, k: &[u8]| set.touches_key(&stored_key(GENERATION, k));

    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"a", b"d", true).unwrap();
    let batch = host.range_next(cursor, 2).unwrap();
    assert_eq!(batch[1].0, b"b".to_vec());
    host.range_close(cursor);
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(touched(&set, b"b") && touched(&set, b"bz") && touched(&set, b"cz"));
    assert!(!touched(&set, b"a") && !touched(&set, b"az") && !touched(&set, b"d"));

    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"m", b"p", false).unwrap();
    assert!(host.range_next(cursor, 10).unwrap().is_empty());
    host.range_close(cursor);
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(touched(&set, b"m") && touched(&set, b"o"));
    assert!(!touched(&set, b"l") && !touched(&set, b"p"));

    // A cursor opened and dropped without a batch read nothing.
    let mut host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    let cursor = host.range_open(b"a", b"d", false).unwrap();
    assert!(host.range_next(cursor, 0).unwrap().is_empty());
    host.range_close(cursor);
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.ranges().is_empty());
}

/// Past a cap mid-run the set gives up for good: later reads do not make it bounded again,
/// and reading another app's view gives up too.
#[test]
fn a_read_set_that_gives_up_stays_unbounded() {
    let state = base(&[(b"a", b"1")]);
    let host = core_for(&state, &inv(InvocationKind::View)).with_read_set();
    for i in 0..=calimero_app_host::MAX_READ_SET_KEYS as u32 {
        let _ = host.storage_get(&i.to_be_bytes());
    }
    let _ = host.storage_get(b"a");
    let set = host
        .finish(Status::Ok, Vec::new(), Usage::default())
        .read_set
        .unwrap();
    assert!(set.unbounded().is_some());
    assert!(set.keys().is_empty());
}
