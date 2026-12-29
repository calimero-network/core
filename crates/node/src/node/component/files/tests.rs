use super::*;
use crate::component::jobs::job_file_id;
use crate::component::{CallBody, FileMark};
use crate::node::CallRequest;
use crate::types::Caller;

#[test]
fn an_uploader_a_peer_names_is_an_account_id_not_free_text() {
    assert!(valid_uploader(
        "vFtvwMfpnAQxoUWzlvp86ysNqE_C8XEG5MjtwRs1oNM"
    ));
    for bad in ["", "a b", "caf\u{e9}", &"a".repeat(MAX_UPLOADER_BYTES + 1)] {
        assert!(!valid_uploader(bad), "{bad:?}");
    }
    assert!(valid_uploader(&"a".repeat(MAX_UPLOADER_BYTES)));
}

#[tokio::test]
async fn a_member_that_does_not_answer_by_the_deadline_is_refused() {
    let members = vec![
        (1, "a".to_owned()),
        (2, "b".to_owned()),
        (3, "c".to_owned()),
    ];
    let deadline = tokio::time::Instant::now() + Duration::from_millis(200);
    let allowed = allowed_by(members, deadline, |addr| async move {
        if addr == "b" {
            std::future::pending::<()>().await;
        }
        addr != "c"
    })
    .await;
    assert_eq!(allowed.keys().copied().collect::<Vec<_>>(), vec![1]);
    assert!(tokio::time::Instant::now() < deadline + Duration::from_millis(500));
}

fn addr(id: NodeId) -> Option<String> {
    (id != 9).then(|| format!("http://node{id}/"))
}

fn targets(me: NodeId, voter_sets: &[&[NodeId]], learners: &[NodeId]) -> Targets {
    let sets = voter_sets.iter().map(|s| s.iter().copied().collect());
    Targets::of(me, sets.collect(), learners, addr)
}

fn majority(t: &Targets, taken: &[NodeId]) -> bool {
    t.is_majority(&taken.iter().copied().collect())
}

#[test]
fn a_majority_is_counted_over_the_voters_and_not_the_nodes_the_directory_lists() {
    // One voter (this node) and two learners: this node alone is the majority.
    let t = targets(1, &[&[1]], &[2, 3]);
    assert_eq!(t.nodes.len(), 2);
    assert!(majority(&t, &[]));
    // Three voters: this node and one more, and a learner is none of them.
    let t = targets(1, &[&[1, 2, 3]], &[4]);
    assert!(!majority(&t, &[]) && !majority(&t, &[4]));
    assert!(majority(&t, &[2]));
}

#[test]
fn a_voter_with_no_address_still_counts_in_the_denominator() {
    let t = targets(1, &[&[1, 2, 9]], &[]);
    assert_eq!(t.nodes, vec![(2, "http://node2/".to_owned())]);
    assert!(majority(&t, &[2]));
    let t = targets(1, &[&[1, 7, 8, 9]], &[]);
    assert!(!majority(&t, &[7]), "2 of 4 is not a majority");
    assert!(majority(&t, &[7, 8]));
}

#[test]
fn this_node_counts_only_if_it_is_a_voter() {
    let t = targets(4, &[&[1, 2, 3]], &[4]);
    assert!(!majority(&t, &[1]));
    assert!(majority(&t, &[1, 2]));
}

#[test]
fn during_a_voter_change_a_majority_of_the_old_and_of_the_new_voters_is_needed() {
    let t = targets(1, &[&[1, 2, 3], &[4, 5, 6]], &[]);
    assert!(!majority(&t, &[2, 3, 4]), "4 of 6, but 1 of the new 3");
    assert!(!majority(&t, &[4, 5, 6]), "4 of 6, but 1 of the old 3");
    assert!(majority(&t, &[2, 4, 5]));
}

#[test]
fn two_runs_over_the_budget_do_not_both_hold_their_bytes() {
    let node = Arc::new(Semaphore::new(100));
    let (a, b) = (
        PendingBytes::new(node.clone()),
        PendingBytes::new(node.clone()),
    );
    assert!(a.reserve(60));
    assert!(!b.reserve(60), "a second run took what was not left");
    assert_eq!(node.available_permits(), 40, "a refused run took some");
    // A failed or finished run returns what it held, and the other may then take it.
    drop(a);
    assert_eq!(node.available_permits(), 100);
    assert!(b.reserve(60) && b.reserve(40));
    assert!(!b.reserve(1));
    drop(b);
    assert_eq!(node.available_permits(), 100);
}

#[test]
fn a_reservation_past_u32_is_refused() {
    let b = PendingBytes::new(Arc::new(Semaphore::new(1)));
    assert!(!b.reserve(usize::MAX));
}

#[tokio::test]
async fn blocking_is_refused_on_a_current_thread_runtime() {
    let runtime = Handle::current();
    assert_eq!(block_on(&runtime, async { 1 }), None);
}

#[tokio::test(flavor = "multi_thread")]
async fn blocking_runs_the_future_on_a_blocking_thread_of_a_multi_thread_runtime() {
    let runtime = Handle::current();
    let done = tokio::task::spawn_blocking(move || block_on(&runtime, async { 1 }))
        .await
        .unwrap();
    assert_eq!(done, Some(1));
}

/// A file as its segments, and the mark that describes it.
fn sealed(plain: &[u8]) -> (Vec<Vec<u8>>, FileMark) {
    let mut writer = SegmentWriter::new();
    let mut segments: Vec<Vec<u8>> = writer
        .write(plain)
        .unwrap()
        .into_iter()
        .map(|s| s.bytes)
        .collect();
    let done = writer.finish().unwrap();
    segments.push(done.last.bytes);
    let mark = FileMark {
        content_type: None,
        id: hex::encode(done.id),
        size: done.size,
        sha256: calimero_log::Bytes(done.sha256.to_vec()),
        segments: done.segments.iter().map(hex::encode).collect(),
    };
    (segments, mark)
}

fn read_all(segments: Vec<Vec<u8>>, mark: &FileMark) -> Result<Vec<u8>, ReadError> {
    let permit = || Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let seal = FileSeal {
        content_type: None,
        sha256: mark.sha256.clone(),
        segments: mark.segments.clone(),
        output: false,
        log: false,
        held: false,
        final_refs: 0,
        uploader: None,
        sources: Vec::new(),
    };
    let held: HashMap<String, Vec<u8>> = mark.segments.iter().cloned().zip(segments).collect();
    let mut reader = SealedReader::new(
        Box::new(move |hash| held.get(hash).cloned()),
        mark.size,
        &seal,
        (permit(), permit()),
    );
    let mut out = Vec::new();
    loop {
        let chunk = reader.read(100_000)?;
        if chunk.is_empty() {
            return Ok(out);
        }
        out.extend(chunk);
    }
}

#[test]
fn a_reader_returns_the_file_and_traps_on_any_alteration() {
    let plain: Vec<u8> = (0..SEGMENT_BYTES + 100).map(|i| (i % 251) as u8).collect();
    let (segments, mark) = sealed(&plain);
    assert_eq!(segments.len(), 2);
    assert_eq!(read_all(segments.clone(), &mark).unwrap(), plain);

    let mut altered = segments.clone();
    altered[1][5] ^= 1;
    assert_eq!(read_all(altered, &mark), Err(ReadError::Corrupt));

    // A segment nobody can give is unavailable, not corrupt.
    assert_eq!(
        read_all(segments[..1].to_vec(), &mark),
        Err(ReadError::Unavailable)
    );
    // A list that ends early: every segment checks out, the stream ends too early.
    let short = FileMark {
        segments: mark.segments[..1].to_vec(),
        ..mark.clone()
    };
    assert_eq!(read_all(segments.clone(), &short), Err(ReadError::Corrupt));

    let wrong_hash = FileMark {
        sha256: calimero_log::Bytes(vec![0; 32]),
        ..mark.clone()
    };
    assert_eq!(read_all(segments, &wrong_hash), Err(ReadError::Corrupt));
}

/// A `NodeFiles` over one sealed file that is a run output with the given hold state.
fn files_with(held: bool, final_refs: u32) -> (NodeFiles, String) {
    let (_segments, mark) = sealed(b"plain");
    let (id, mut record) = BlobRecord::sealed(&mark, 0).unwrap();
    let seal = &mut record.file;
    (seal.output, seal.held, seal.final_refs) = (true, held, final_refs);
    let files = NodeFiles {
        node: Weak::new(),
        runtime: None,
        app_id: "app".to_owned(),
        blobs: Arc::new(std::collections::BTreeMap::from([(id, record)])),
        node_open: Arc::new(Semaphore::new(1)),
        run_open: Arc::new(Semaphore::new(1)),
        pending: Arc::new(PendingBytes::new(Arc::new(Semaphore::new(1)))),
        made: Arc::default(),
        waits: false,
        body: None,
        received: Vec::new(),
        bytes_readable: Some(false),
        opened: Arc::default(),
        joined: Default::default(),
    };
    (files, mark.id)
}

#[test]
fn a_join_without_parts_is_refused() {
    let (files, _id) = files_with(false, 0);
    let refused = files.join(&[]);
    assert!(matches!(refused, Err(FileError::Failed(m)) if m == calimero_app_host::JOIN_NO_PARTS));
}

#[test]
fn a_part_goes_into_one_join_of_a_call() {
    let (files, id) = files_with(false, 0);
    let _first = files.join(std::slice::from_ref(&id));
    let again = files.join(std::slice::from_ref(&id));
    assert!(matches!(again, Err(FileError::Failed(m)) if m == NO_SUCH_FILE));
}

#[test]
fn app_code_opens_no_job_file_even_by_its_exact_key() {
    let (_segments, mark) = sealed(b"plain");
    let key = parse_hex32(&job_file_id("j1", &mark.id)).unwrap();
    let (_, mut record) = BlobRecord::sealed(&mark, 0).unwrap();
    (record.file.held, record.file.final_refs) = (true, 0);
    let (mut files, _) = files_with(false, 0);
    files.blobs = Arc::new(std::collections::BTreeMap::from([(key, record)]));
    assert!(files.info(&hex::encode(key)).is_none());
    assert!(files.open(&hex::encode(key)).is_err());
}

#[test]
fn a_run_names_each_file_it_opens_once_and_opens_no_more_than_the_cap() {
    let (files, _) = files_with(false, 0);
    let id = |n: usize| hex::encode(calimero_identity::sha256(n.to_string().as_bytes()));
    for n in 0..MAX_OPENED_FILES {
        files.note_open(&id(n), 7).unwrap();
        files.note_open(&id(n), 7).unwrap();
    }
    assert_eq!(files.opened().len(), MAX_OPENED_FILES);
    let past = files.note_open(&id(MAX_OPENED_FILES), 7);
    assert!(matches!(past, Err(FileError::Failed(m)) if m == TOO_MANY_OPENED));
    files.note_open(&id(0), 7).unwrap();
    assert_eq!(files.opened()[0], (id(0), 7));
}

/// What a call's record keeps of its opened files stays the size of their origins, not of
/// their number.
#[test]
fn a_run_that_opens_many_files_keeps_their_origin_apps_once() {
    let (mut files, _) = files_with(false, 0);
    let mut records = std::collections::BTreeMap::new();
    for n in 0..u8::MAX {
        let (id, mut record) = BlobRecord::sealed(&FileMark::fixture(n, 10), 0).unwrap();
        record.file.sources = vec!["app-a".to_owned(), "app-b".to_owned()];
        files.note_open(&hex::encode(id), 10).unwrap();
        let _prev = records.insert(id, record);
    }
    files.blobs = Arc::new(records);
    assert_eq!(files.opened().len(), usize::from(u8::MAX));
    let from = files.opened_from();
    assert_eq!(from, ["app-a", "app-b"]);
    assert!(serde_json::to_vec(&from).unwrap().len() < 64);
}

#[test]
fn the_body_is_answered_from_its_mark_before_the_app_holds_it() {
    let (files, _) = files_with(false, 0);
    assert_eq!(files.body(), None);
    let mark = FileMark::fixture(9, 10);
    let id = mark.id.clone();
    let carried = files.with_body(Some(CallBody {
        mark,
        uploader: "account:x".to_owned(),
        visitor: None,
        sources: Vec::new(),
        known: false,
    }));
    assert_eq!(carried.body(), Some(id.clone()));
    assert_eq!(carried.info(&id).map(|i| i.size), Some(10));
}

#[test]
fn the_apps_code_sees_a_held_file_as_missing_whatever_it_asks() {
    let (files, id) = files_with(true, 0);
    assert!(files.info(&id).is_none());
    let no_file = || FileError::Failed(NO_SUCH_FILE.to_owned());
    assert_eq!(files.open(&id).err(), Some(no_file()));
}

#[test]
fn a_held_file_some_run_hands_out_is_seen_and_a_plain_one_too() {
    for (held, refs) in [(true, 1), (false, 0)] {
        let (files, id) = files_with(held, refs);
        assert!(files.info(&id).is_some(), "held {held}, final in {refs}");
    }
}

#[test]
fn a_log_file_is_no_file_of_the_apps_and_neither_is_a_held_one() {
    let (mut files, id) = files_with(false, 0);
    let raw = parse_blob_id(&id).unwrap();
    let records = Arc::make_mut(&mut files.blobs);
    records.get_mut(&raw).unwrap().file.log = true;
    assert!(files.info(&id).is_none(), "a log is no file of the app's");
    let (held, id) = files_with(true, 0);
    assert!(held.info(&id).is_none(), "a held file is not either");
}

/// What a replica does with the next segment.
#[derive(Clone, Copy)]
enum Replica {
    Takes(Duration),
    Refuses,
    Silent,
}

/// Sends one segment to nodes 2 and 3, which do `then`, `left` before the deadline.
async fn send(t: &Targets, left: Duration, then: [Replica; 2]) -> bool {
    let deadline = Instant::now() + left;
    let sent = t.send(deadline, |a| async move {
        match then[if Some(a) == addr(2) { 0 } else { 1 }] {
            Replica::Takes(after) => {
                tokio::time::sleep(after).await;
                true
            }
            Replica::Refuses => false,
            Replica::Silent => std::future::pending().await,
        }
    });
    tokio::time::timeout_at(deadline, sent)
        .await
        .unwrap_or(false)
}

const AT_ONCE: Replica = Replica::Takes(Duration::ZERO);

#[tokio::test]
async fn a_replica_late_once_is_asked_again_when_the_majority_needs_it() {
    for other in [Replica::Refuses, Replica::Silent] {
        let t = targets(1, &[&[1, 2, 3]], &[]);
        assert!(send(&t, PUSH_WAIT, [AT_ONCE, Replica::Silent]).await);
        assert_eq!(*t.late(), BTreeSet::from([3]));
        assert!(send(&t, PUSH_WAIT, [other, AT_ONCE]).await);
        assert!(!t.late().contains(&3), "it took one in time");
    }
}

#[tokio::test]
async fn replicas_each_late_with_another_segment_still_take_the_next() {
    let t = targets(1, &[&[1, 2, 3]], &[]);
    let (a, b) = tokio::join!(
        send(&t, PUSH_WAIT, [AT_ONCE, Replica::Silent]),
        send(&t, PUSH_WAIT, [Replica::Silent, AT_ONCE]),
    );
    assert!(a && b);
    assert_eq!(*t.late(), BTreeSet::from([2, 3]));
    assert!(send(&t, PUSH_WAIT, [AT_ONCE, AT_ONCE]).await);
}

#[tokio::test]
async fn a_push_with_its_majority_does_not_wait_past_its_deadline_for_the_rest() {
    let t = targets(1, &[&[1, 2, 3]], &[]);
    let slow = Replica::Takes(Duration::from_millis(500));
    assert!(send(&t, Duration::from_millis(1_000), [slow, Replica::Silent]).await);
    assert_eq!(
        *t.answers(),
        [(2, answers(1, 0, 0)), (3, answers(0, 0, 1))].into()
    );
}

/// A replica that takes every segment, only later than the majority, costs a push of many no more
/// than one late replica does.
#[tokio::test]
async fn a_slow_replica_costs_a_push_of_many_segments_one_wait() {
    let t = targets(1, &[&[1, 2, 3]], &[]);
    let slow = || Replica::Takes(Duration::from_millis(90));
    let started = Instant::now();
    for _ in 0..50 {
        let (a, b) = tokio::join!(
            send(&t, PUSH_WAIT, [AT_ONCE, slow()]),
            send(&t, PUSH_WAIT, [AT_ONCE, slow()]),
        );
        assert!(a && b);
    }
    assert!(started.elapsed() < LATE_WAIT * 2, "{:?}", started.elapsed());
    assert!(t.answers()[&3].taken > 0, "{:?}", t.answers());
}

#[test]
fn a_voter_a_push_cannot_reach_is_named() {
    let t = Targets::of(1, vec![[1, 2, 3].into()], &[4], |id| {
        (id == 2).then(String::new)
    });
    assert_eq!(t.left_out(), [3].into());
}

const fn answers(taken: usize, refused: usize, unanswered: usize) -> Answers {
    Answers {
        taken,
        refused,
        unanswered,
    }
}

#[tokio::test]
async fn no_majority_is_refused_though_a_late_replica_was_asked_again() {
    let t = targets(1, &[&[1, 2, 3]], &[]);
    t.late().extend([2, 3]);
    assert!(!send(&t, PUSH_WAIT, [Replica::Refuses, Replica::Refuses]).await);
    let refused = answers(0, 1, 0);
    assert_eq!(*t.answers(), [(2, refused), (3, refused)].into());
}

#[test]
fn no_voters_are_no_majority() {
    assert!(!majority(&targets(1, &[], &[]), &[2]));
}

#[test]
fn voters_a_delivery_names_unreadably_are_none() {
    let call = CallRequest::new("a".into(), "m".into(), json!({}), Caller::System);
    let mut sent = json!(call);
    let named = |sent: &Value| {
        let read: CallRequest = serde_json::from_value(sent.clone()).unwrap();
        read.refs_on
    };
    assert_eq!(named(&sent), None);
    sent["refsOn"] = json!([[1, 2, 3]]);
    assert_eq!(named(&sent), Some(vec![[1, 2, 3].into()]));
    sent["refsOn"] = json!({ "voters": "all" });
    assert_eq!(named(&sent), None);
}

/// A replica late with an earlier push is sent the segment and counts, but is not waited for.
#[tokio::test]
async fn a_replica_known_as_late_is_waited_for_only_when_it_is_needed() {
    let t = Targets {
        known_late: [3].into(),
        ..targets(1, &[&[1, 2, 3]], &[])
    };
    let slow = || Replica::Takes(Duration::from_millis(100));
    let started = Instant::now();
    assert!(send(&t, PUSH_WAIT, [AT_ONCE, Replica::Silent]).await);
    assert!(started.elapsed() < LATE_WAIT / 2, "{:?}", started.elapsed());
    assert_eq!(t.answers()[&3], answers(0, 0, 1), "it was sent the segment");
    assert!(send(&t, PUSH_WAIT, [Replica::Refuses, slow()]).await);
}

/// A push of term 4 that found `late` late and that `took` took.
fn seen(late: &[NodeId], took: &[NodeId]) -> Targets {
    let t = Targets {
        term: 4,
        ..Targets::default()
    };
    t.late().extend(late);
    t.answers()
        .extend(took.iter().map(|id| (*id, answers(1, 0, 0))));
    t
}

#[test]
fn a_late_replica_is_known_until_it_answers_or_the_term_ends() {
    let known = LateReplicas::default();
    known.note("app", &seen(&[2, 3], &[]));
    assert_eq!(known.known("app", 4), [2, 3].into());
    assert!(known.known("other", 4).is_empty());
    assert!(known.known("app", 5).is_empty(), "a new term");
    known.note("app", &seen(&[], &[3]));
    assert_eq!(known.known("app", 4), [2].into());
}

/// It is waited for again `LATE_FOR` after it was late last, not after it was late first.
#[tokio::test(start_paused = true)]
async fn a_late_replica_is_forgotten_after_a_while() {
    let known = LateReplicas::default();
    let almost = LATE_FOR - Duration::from_millis(1);
    known.note("app", &seen(&[2, 3], &[]));
    tokio::time::advance(almost).await;
    known.note("app", &seen(&[2], &[]));
    assert_eq!(known.known("app", 4), [2, 3].into());
    tokio::time::advance(almost).await;
    assert_eq!(known.known("app", 4), [2].into());
    tokio::time::advance(Duration::from_millis(1)).await;
    assert!(known.known("app", 4).is_empty());
}
