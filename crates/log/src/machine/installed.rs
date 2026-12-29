//! What a replica says of the snapshot its state came from.

use openraft::impls::leader_id_adv::LeaderId as CommittedLeaderId;

use super::*;

struct Rows;

impl Machine for Rows {
    fn apply(&mut self, index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
        state.put(command.to_vec(), index.to_be_bytes().to_vec());
        Vec::new()
    }

    fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
        Ok(())
    }
}

const GROUP: GroupId = 1;

fn open(dir: &std::path::Path) -> StateMachine<Rows> {
    let db = Db::open(dir, &[3; 32]).unwrap();
    StateMachine::open(GROUP, db, Rows, Arc::new(watch::channel(0).0)).unwrap()
}

fn installed(sm: &StateMachine<Rows>) -> Option<u64> {
    Some(sm.shared.read().unwrap().installed?.index)
}

async fn apply(sm: &mut StateMachine<Rows>, index: u64) {
    let leader = CommittedLeaderId {
        term: 1,
        node_id: 1,
    };
    let entry = Entry {
        log_id: LogId::new(leader, index),
        payload: EntryPayload::Normal(Bytes(b"k".to_vec())),
    };
    sm.apply_entries(vec![entry]).await.unwrap();
}

/// `from`'s state installed on `to`, as a leader's snapshot is.
fn install(from: &mut StateMachine<Rows>, to: &mut StateMachine<Rows>) {
    let sent = from.build().unwrap();
    let file = sent.snapshot.file();
    to.install(&sent.meta, file).unwrap();
}

#[tokio::test]
async fn a_state_names_the_snapshot_it_came_from_across_restarts() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut from = open(here.path());
    assert_eq!(installed(&from), Some(0), "nothing applied yet");
    apply(&mut from, 1).await;
    apply(&mut from, 2).await;
    drop(from);
    let mut from = open(here.path());
    assert_eq!(installed(&from), Some(0), "every entry applied here");

    let mut to = open(there.path());
    install(&mut from, &mut to);
    assert_eq!(installed(&to), Some(2));
    apply(&mut to, 3).await;
    drop(to);
    let to = open(there.path());
    assert_eq!(
        installed(&to),
        Some(2),
        "entries applied since change nothing"
    );
}

#[tokio::test]
async fn the_time_of_the_last_entry_is_known_only_where_and_while_it_was_applied() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let applied_at = |sm: &StateMachine<Rows>| sm.shared.read().unwrap().applied_at;
    let mut from = open(here.path());
    assert_eq!(applied_at(&from), None);
    let before = Instant::now();
    apply(&mut from, 1).await;
    let first = applied_at(&from).unwrap();
    assert!(before <= first && first <= Instant::now());
    apply(&mut from, 2).await;
    assert!(applied_at(&from).unwrap() > first);

    let mut to = open(there.path());
    apply(&mut to, 1).await;
    install(&mut from, &mut to);
    assert_eq!(applied_at(&to), None, "applied elsewhere, at another time");
    let shared = from.shared();
    from.read_back(&mut shared.write().unwrap());
    assert_eq!(applied_at(&from), None, "read again from the disk");
    drop(shared);
    drop(from);
    assert_eq!(applied_at(&open(here.path())), None, "before this start");
}

#[tokio::test]
async fn a_state_put_in_place_came_from_no_entry_up_to_where_it_was_put() {
    let dir = tempfile::tempdir().unwrap();
    let mut sm = open(dir.path());
    apply(&mut sm, 1).await;
    let (record, file, _) = sm.write_snapshot().unwrap();
    let (state, shared) = (sm.state(), sm.shared());
    let _rows = replace_state(&state, &shared, GROUP, &record.id, &file, |_, v| {
        Ok(Some(v))
    })
    .unwrap();
    assert_eq!(installed(&sm), Some(2));
    let kept = sm.db.get_meta::<Installed>(GROUP, INSTALLED_META).unwrap();
    assert_eq!(kept.map(|k| (k.index, k.generation)), Some((2, 1)));
    let row = PortableRow::Plain {
        key: b"k".to_vec(),
        value: b"v".to_vec(),
    };
    apply(&mut sm, 2).await;
    let _rows = replace_state_rows(&state, &shared, |put| put(row)).unwrap();
    assert_eq!(installed(&sm), Some(3));
    drop((sm, state, shared, file));
    assert_eq!(installed(&open(dir.path())), Some(3));
}

#[tokio::test]
async fn a_state_an_earlier_release_left_came_from_where_it_was_found() {
    let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let mut from = open(here.path());
    apply(&mut from, 1).await;
    // That release applies entries and installs snapshots without the row.
    from.db.drop_meta(GROUP, INSTALLED_META).unwrap();
    drop(from);
    let mut from = open(here.path());
    assert_eq!(installed(&from), Some(1), "no row");
    apply(&mut from, 2).await;
    drop(from);
    let mut from = open(here.path());
    assert_eq!(installed(&from), Some(1), "found once");

    let mut to = open(there.path());
    let was: Installed = to.db.get_meta(GROUP, INSTALLED_META).unwrap().unwrap();
    install(&mut from, &mut to);
    to.db.put_meta(GROUP, INSTALLED_META, &was).unwrap();
    drop(to);
    let found = installed(&open(there.path()));
    assert_eq!(
        found,
        Some(3),
        "another state may be in place of what 2 gave"
    );
}

#[tokio::test]
async fn a_state_an_earlier_release_put_in_place_before_any_entry_is_no_state_built_here() {
    let dir = tempfile::tempdir().unwrap();
    let sm = open(dir.path());
    let row = PortableRow::Plain {
        key: b"k".to_vec(),
        value: b"v".to_vec(),
    };
    let _rows = replace_state_rows(&sm.state(), &sm.shared(), |put| put(row)).unwrap();
    sm.db.drop_meta(GROUP, INSTALLED_META).unwrap();
    drop(sm);
    assert_eq!(installed(&open(dir.path())), Some(1));
}

#[tokio::test]
async fn a_snapshot_of_the_first_entry_is_no_state_built_here() {
    for index in [0, 1] {
        let (here, there) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let (mut from, mut to) = (open(here.path()), open(there.path()));
        apply(&mut from, index).await;
        install(&mut from, &mut to);
        assert_eq!(installed(&to), Some(1), "{index}");
        // One an earlier release installed.
        to.db.drop_meta(GROUP, INSTALLED_META).unwrap();
        drop(to);
        assert_eq!(installed(&open(there.path())), Some(1), "{index}");
    }
}
