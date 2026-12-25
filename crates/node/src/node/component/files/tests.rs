use super::*;
use crate::component::jobs::job_file_id;
use crate::component::{CallBody, FileMark};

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

#[test]
fn a_majority_is_counted_over_the_voters_and_not_the_nodes_the_directory_lists() {
    // One voter (this node) and two learners: this node alone is the majority.
    let t = Targets::of(1, &[1], &[2, 3], addr);
    assert!(t.voters.is_empty() && t.learners.len() == 2);
    assert!(t.is_majority(0));
    // Three voters: this node and one more.
    let t = Targets::of(1, &[1, 2, 3], &[], addr);
    assert!(!t.is_majority(0));
    assert!(t.is_majority(1));
}

#[test]
fn a_voter_with_no_address_still_counts_in_the_denominator() {
    let t = Targets::of(1, &[1, 2, 9], &[], addr);
    assert_eq!(t.voters, vec!["http://node2/".to_owned()]);
    assert!(t.is_majority(1));
    let t = Targets::of(1, &[1, 8, 9, 7], &[], addr);
    assert!(!t.is_majority(1), "2 of 4 is not a majority");
    assert!(t.is_majority(2));
}

#[test]
fn this_node_counts_only_if_it_is_a_voter() {
    let t = Targets::of(4, &[1, 2, 3], &[4], addr);
    assert!(!t.self_voter);
    assert!(!t.is_majority(1));
    assert!(t.is_majority(2));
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
