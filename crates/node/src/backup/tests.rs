use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_log::state_copy::COPY_FORMAT;

use super::checked::{Directory, Seen, SETTLED};
use super::found::newest;
use super::manifest::MANIFEST_LABEL;
use super::segments::{holds_no_backup, prune_segments, MAX_SEGMENT_FILE_BYTES, UNLISTED, WAITING};
use super::uploads::Uploads;
use super::*;
use crate::log_safe::tests::logged;

pub(crate) fn hash_of(segment: &str) -> SegmentHash {
    SegmentHash(tag(&[0; 32], segment))
}

/// For a search that every backup counts in.
const ANY: fn(u64, &str) -> bool = |_, _| true;

/// The logs of a cluster never founded again name this id: another would lose them.
#[test]
fn the_first_foundings_id_is_made_from_the_cluster_key() {
    assert_eq!(first_founding(&[7; 32]), "aaec6e7c4048158df57a87398f9692b6");
}

#[test]
fn a_backup_moves_after_its_manifest() {
    let [from, to] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let name = "1.3.a.snap";
    for path in [from.path().join(name), manifest_path(from.path(), name)] {
        std::fs::write(path, b"x").unwrap();
    }
    std::fs::create_dir(manifest_path(to.path(), name)).unwrap();
    let _e = move_backup(from.path(), to.path(), name).unwrap_err();
    assert!(!to.path().join(name).exists());
}

#[test]
fn a_backup_that_does_not_move_whole_leaves_no_manifest() {
    let [from, to] = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let name = "1.3.a.snap";
    for path in [from.path().join(name), manifest_path(from.path(), name)] {
        std::fs::write(path, b"x").unwrap();
    }
    let blocks = to.path().join(name);
    std::fs::create_dir(&blocks).unwrap();
    let _e = move_backup(from.path(), to.path(), name).unwrap_err();
    assert!(!manifest_path(to.path(), name).exists());
}

#[test]
fn the_app_mac_key_is_fixed_and_differs_per_app_and_cluster() {
    let key = app_mac_key(&[9; 32], "app-a");
    assert_eq!(
        hex::encode(key),
        "f13458f8e3984d911a3fca52501c1e83c7fa9c3d36568ed2394de6ef83b579d3"
    );
    assert_ne!(key, app_mac_key(&[9; 32], "app-b"));
    assert_ne!(key, app_mac_key(&[8; 32], "app-a"));
}

fn manifest(app: &str, name: &str) -> Manifest {
    let stem = name.trim_end_matches(".snap");
    let parts: Vec<&str> = stem.splitn(3, '.').collect();
    Manifest {
        format: FORMAT,
        merod: "1.0.0".into(),
        release: "1.0.0".into(),
        app: app.into(),
        group: parts[1].parse().unwrap(),
        index: parts[0].parse().unwrap(),
        snapshot_id: parts[2].into(),
        sha256: String::new(),
        written_at: 0,
        node: 1,
    }
}

/// The rows of a snapshot of group 3: one plain row.
fn plain_rows() -> Vec<(Vec<u8>, Vec<u8>)> {
    vec![(b"h".to_vec(), b"head".to_vec())]
}

/// A backup directory holding `app`'s snapshot `name` of `rows`, written as `write` writes it.
fn backed_up_rows(
    key: &[u8; 32],
    app: &str,
    name: &str,
    rows: &[(Vec<u8>, Vec<u8>)],
) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let snap = dir.path().join("source.snap");
    let m = manifest(app, name);
    calimero_log::write_snapshot_file(key, m.group, &m.snapshot_id, &snap, rows).unwrap();
    assert!(write(dir.path(), key, &snap, &m).unwrap());
    assert!(!write(dir.path(), key, &snap, &m).unwrap());
    dir
}

#[test]
fn only_a_damaged_backup_is_written_again_and_from_a_snapshot_that_opens() {
    let key = [7; 32];
    let name = file_name(9, 3, "9-9-9");
    let dir = backed_up(&key, SYSTEM, &name);
    let (snap, m) = (dir.path().join("source.snap"), manifest(SYSTEM, &name));
    let copy = dir.path().join(SYSTEM).join(&name);
    let good = std::fs::read(&snap).unwrap();
    let mut damaged = good.clone();
    *damaged.last_mut().unwrap() ^= 1;

    std::fs::write(&copy, &damaged).unwrap();
    std::fs::write(&snap, &damaged).unwrap();
    assert!(write(dir.path(), &key, &snap, &m).is_err());
    assert_eq!(std::fs::read(&copy).unwrap(), damaged);
    std::fs::write(&snap, &good).unwrap();
    assert!(write(dir.path(), &key, &snap, &m).unwrap());
    assert_eq!(std::fs::read(&copy).unwrap(), good);

    // One of a later format is not damaged, though this release does not open it.
    let mut later = m.clone();
    later.format = calimero_log::state_copy::COPY_FORMAT + 1;
    let sealed = seal_manifest(&key, &name, &later).unwrap();
    let beside = manifest_path(&dir.path().join(SYSTEM), &name);
    std::fs::write(&beside, &sealed).unwrap();
    std::fs::write(&copy, "of a later release").unwrap();
    assert!(!write(dir.path(), &key, &snap, &m).unwrap());
    assert_eq!(std::fs::read(&copy).unwrap(), b"of a later release");
    assert_eq!(std::fs::read(&beside).unwrap(), sealed);
}

fn backed_up(key: &[u8; 32], app: &str, name: &str) -> tempfile::TempDir {
    backed_up_rows(key, app, name, &plain_rows())
}

/// The name an app's backup of the snapshot `name` is stored under.
fn stored_name(app: &str, name: &str) -> String {
    let m = manifest(app, name);
    file_name(m.index, m.group, &stored_id(app, &m.snapshot_id))
}

#[test]
fn a_backup_is_found_with_its_manifest_and_only_under_its_own_name() {
    let key = [7; 32];
    let name = stored_name("app", &file_name(42, 3, "42-1-abc"));
    let dir = backed_up(&key, "app", &file_name(42, 3, "42-1-abc"));
    let found = find_newest(dir.path(), &key, "app", ANY).unwrap();
    assert_eq!((found.index, found.group), (42, 3));
    assert_eq!(found.snapshot_id, "42-1-abc-k");
    assert_eq!(found.format(), FORMAT);
    assert_eq!(find(dir.path(), &key, "app", &name).unwrap().name, name);

    // Another cluster's key opens no manifest.
    let e = find_newest(dir.path(), &[8; 32], "app", ANY).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    // Moved under another app, it is refused.
    std::fs::rename(dir.path().join("app"), dir.path().join("other")).unwrap();
    let e = find_newest(dir.path(), &key, "other", ANY).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    std::fs::rename(dir.path().join("other"), dir.path().join("app")).unwrap();
    // Another file under its name is refused.
    std::fs::write(dir.path().join("app").join(&name), b"swapped").unwrap();
    let e = find_newest(dir.path(), &key, "app", ANY).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    // Names are file names only.
    for bad_name in ["../app/x.snap", "x", ".hidden.snap"] {
        let e = find(dir.path(), &key, "app", bad_name).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{bad_name}: {e}");
    }
    let e = find(dir.path(), &key, "app", "00000000000000000001.3.x.snap").unwrap_err();
    assert_eq!(e.code(), "BACKUP_NOT_FOUND", "{e}");
}

#[test]
fn a_backup_that_cannot_be_looked_for_is_not_missing() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("a"), b"no directory").unwrap();
    let look = |app| find_unread(dir.path(), &[1; 32], app, "00000000000000000003.7.3-1.snap");
    assert!(matches!(look("a"), Err(BackupError::Bad(_))));
    assert!(matches!(look("b"), Err(BackupError::NotFound(_))));
}

#[test]
fn a_backup_stopped_at_its_manifest_is_not_there_yet() {
    let key = [7; 32];
    let live = file_name(42, 3, "42-1-abc");
    let name = stored_name("app", &live);
    let dir = tempfile::tempdir().unwrap();
    let snap = dir.path().join("source.snap");
    let m = manifest("app", &live);
    calimero_log::write_snapshot_file(&key, m.group, &m.snapshot_id, &snap, &plain_rows()).unwrap();
    let at = dir.path().join("app");
    // The manifest cannot be written: the pass stops where a crash would.
    let blocked = manifest_path(&at, &name);
    std::fs::create_dir_all(&blocked).unwrap();
    let _stopped = write(dir.path(), &key, &snap, &m).unwrap_err();
    let _stopped = write_rows(dir.path(), &key, &plain_rows(), &m).unwrap_err();
    let left = names(&at).unwrap();
    assert_eq!(
        left,
        [format!("{name}{MANIFEST_SUFFIX}")],
        "it leaves nothing"
    );

    std::fs::remove_dir(&blocked).unwrap();
    assert!(write(dir.path(), &key, &snap, &m).unwrap());
    let _found = find_newest(dir.path(), &key, "app", ANY).unwrap();
}

#[test]
fn a_backup_of_a_later_format_is_not_written_again() {
    let key = [7; 32];
    let live = file_name(42, 3, "42-1-abc");
    let name = stored_name("app", &live);
    let dir = backed_up(&key, "app", &live);
    let at = dir.path().join("app");
    let mut later = read_manifest(&at, &key, "app", &name).unwrap().unwrap();
    later.format = FORMAT + 1;
    let sealed = seal_manifest(&key, &name, &later).unwrap();
    std::fs::write(manifest_path(&at, &name), &sealed).unwrap();
    let snap = dir.path().join("source.snap");
    assert!(!write(dir.path(), &key, &snap, &manifest("app", &live)).unwrap());
    assert_eq!(std::fs::read(manifest_path(&at, &name)).unwrap(), sealed);
}

#[test]
fn a_system_backup_is_copied_as_it_is() {
    let key = [7; 32];
    let name = file_name(4, 1, "4-1-abc");
    let dir = tempfile::tempdir().unwrap();
    let snap = dir.path().join("source.snap");
    std::fs::write(&snap, b"frames").unwrap();
    assert!(write(dir.path(), &key, &snap, &manifest(SYSTEM, &name)).unwrap());
    let found = find_newest(dir.path(), &key, SYSTEM, ANY).unwrap();
    assert_eq!(found.snapshot_id, "4-1-abc");
    assert_eq!(std::fs::read(&found.path).unwrap(), b"frames");
}

#[test]
fn a_backup_without_a_manifest_is_format_0_and_taken_only_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("app");
    std::fs::create_dir_all(&at).unwrap();
    let name = file_name(5, 2, "5-1-abc");
    std::fs::write(at.join(&name), b"frames").unwrap();
    let found = find(dir.path(), &[7; 32], "app", &name).unwrap();
    assert_eq!(found.format(), 0);
    assert!(found.manifest.is_none());
    found.check_release("0.0.1").unwrap();
    let e = find_newest(dir.path(), &[7; 32], "app", ANY).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    assert!(e.to_string().contains(&name), "{e}");

    // The frames are sealed for the snapshot id, which says the index the name must give.
    let renamed = file_name(50, 2, "5-1-abc");
    std::fs::rename(at.join(&name), at.join(&renamed)).unwrap();
    let e = find(dir.path(), &[7; 32], "app", &renamed).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
}

/// Add to `dir` a backup of `app` at `index` of `group`, written at `written_at`; its name.
fn add_backup(dir: &Path, app: &str, index: u64, group: u64, written_at: u64) -> String {
    let source = tempfile::tempdir().unwrap();
    let snap = source.path().join("source.snap");
    let id = format!("{index}-1-{written_at}");
    let m = Manifest {
        written_at,
        ..manifest(app, &file_name(index, group, &id))
    };
    calimero_log::write_snapshot_file(&[7; 32], group, &id, &snap, &plain_rows()).unwrap();
    assert!(write(dir, &[7; 32], &snap, &m).unwrap());
    file_name(index, group, &stored_id(app, &id))
}

#[test]
fn a_refused_restore_is_offered_the_next_backup_not_marked_then_the_last_before_it() {
    let dir = tempfile::tempdir().unwrap();
    let key = [7; 32];
    let add = |at: u64, group| add_backup(dir.path(), "app", at, group, at * 10);
    let names: Vec<String> = (1..=6).map(|at| add(at, 3)).collect();
    let _other_group = add(7, 4);
    let waiting = Waiting {
        segments: [(hash_of("late"), (30, 30))].into(),
        lost: [(40, 50)].into(),
    };
    note_waiting(dir.path(), &key, "app", &waiting).unwrap();
    assert_eq!(waiting_of(dir.path(), &key, "app").unwrap(), Some(waiting));
    let refused = find(dir.path(), &key, "app", &names[3]).unwrap();
    let offered = instead_of(dir.path(), &key, "app", &refused);
    let whole = [5, 1, 0, 4, 2].map(|n| names[n].clone());
    assert_eq!(offered, whole);
    let mut built = refused.clone();
    built.name = file_name(4, 3, "4-1-built");
    let beside = [5, 1, 0, 4, 3, 2].map(|n| names[n].clone());
    assert_eq!(instead_of(dir.path(), &key, "app", &built), beside);

    // The last one is of a later release, and is named, not passed over.
    let unread = || unread_after(dir.path(), &key, "app", &refused);
    assert_eq!(unread(), Vec::<String>::new());
    let at = dir.path().join("app");
    let mut later = read_manifest(&at, &key, "app", &names[5]).unwrap().unwrap();
    later.format = FORMAT + 1;
    let sealed = seal_manifest(&key, &names[5], &later).unwrap();
    std::fs::write(manifest_path(&at, &names[5]), sealed).unwrap();
    assert_eq!(instead_of(dir.path(), &key, "app", &refused), whole[1..]);
    assert_eq!(unread(), names[5..]);
    note_waiting(dir.path(), &key, "app", &Waiting::default()).unwrap();
    assert!(all_waiting(dir.path(), &key).unwrap().0.is_empty());
}

#[test]
fn the_newest_backup_is_taken_only_where_index_and_time_agree() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path().join("app");
    let newest = |group: Option<u64>| {
        let of = |g, _: &str| group.is_none_or(|only| only == g);
        find_newest(dir.path(), &[7; 32], "app", of)
    };
    assert_eq!(newest(None).unwrap_err().code(), "BACKUP_NOT_FOUND");
    let _first = add_backup(dir.path(), "app", 10, 3, 100);
    let second = add_backup(dir.path(), "app", 20, 3, 200);
    std::fs::write(at.join("zz.snap"), b"no backup").unwrap();
    std::fs::write(at.join("99.3.99-1-a.snap"), b"no backup").unwrap();
    assert_eq!(newest(None).unwrap().name, second);

    // Written later at a lower index: by a node that was behind, or since a founding.
    let behind = add_backup(dir.path(), "app", 15, 3, 300);
    let e = newest(None).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    for part in [&second, &behind, "index 20", "index 15", "200", "300"] {
        assert!(e.to_string().contains(part), "{part}: {e}");
    }
    assert_eq!(
        find(dir.path(), &[7; 32], "app", &second).unwrap().index,
        20,
        "named, it is taken"
    );
    // Another group's do not count when the group is known.
    let other = add_backup(dir.path(), "app", 2, 4, 400);
    assert_eq!(newest(Some(4)).unwrap().name, other);
    assert_eq!(newest(None).unwrap_err().code(), "BAD_BACKUP");

    std::fs::remove_file(at.join(&second)).unwrap();
    std::fs::remove_file(manifest_path(&at, &second)).unwrap();
    assert_eq!(newest(Some(3)).unwrap().name, behind);

    // One without a manifest stops it only where it could be the newest.
    std::fs::write(at.join(file_name(12, 3, "12-1-a")), b"x").unwrap();
    assert_eq!(newest(Some(3)).unwrap().name, behind);
    let last = file_name(16, 3, "16-1-a");
    std::fs::write(at.join(&last), b"x").unwrap();
    let e = newest(Some(3)).unwrap_err();
    assert!(e.to_string().contains(&last), "{e}");
}

#[test]
fn a_kept_segment_opens_only_as_that_segment_and_its_name_is_not_its_hash() {
    let dir = tempfile::tempdir().unwrap();
    let key = file_key(&[7; 32], "app");
    let bytes = b"the bytes of a file".to_vec();
    let hash = hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes));
    keep_segment(dir.path(), "app", &key, &hash, &bytes, None).unwrap();
    let name = segment_name(&key, &hash);
    let kept = kept_segments(dir.path(), "app").unwrap();
    assert_eq!(kept, [name.clone()].into());
    assert_ne!(name, hash);
    assert_ne!(name, segment_name(&file_key(&[7; 32], "other"), &hash));
    // Known answer: every node of every release must find it under this name.
    assert_eq!(
        segment_name(&[7; 32], "00ff"),
        "bc8db88357d634277ba61a3d0a949c421f251563137a1f2cb4dfb23a626bdd6b"
    );

    let at = dir.path().join("app");
    assert_eq!(kept_segment(&at, &key, &hash).unwrap(), bytes);
    let file = at.join(SEGMENTS).join(&name);
    let mut sealed = std::fs::read(&file).unwrap();
    assert!(!sealed.windows(5).any(|w| w == b"bytes"), "sealed on disk");
    keep_segment(dir.path(), "app", &key, &hash, &bytes, None).unwrap();
    assert_eq!(
        std::fs::read(&file).unwrap(),
        sealed,
        "the same on every node"
    );
    sealed[3] ^= 1;
    std::fs::write(&file, &sealed).unwrap();
    assert_eq!(kept_segment(&at, &key, &hash), None, "altered");
    assert_eq!(kept_segment(&at, &key, "00ff"), None, "not there");
}

#[test]
fn the_largest_segment_fits_its_limit() {
    let bytes = vec![0; crate::files::SEGMENT_BYTES];
    let sealed = crate::node::recovery_disk::seal_segment(&[7; 32], "00ff", &bytes).unwrap();
    assert_eq!(sealed.len() as u64, MAX_SEGMENT_FILE_BYTES);
}

#[test]
fn a_segment_goes_once_no_kept_backup_may_list_it() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    for name in ["kept", "dropped"] {
        std::fs::write(at.join(name), b"x").unwrap();
    }
    let left = || {
        let mut left = names(at).unwrap();
        left.retain(|n| !n.starts_with('.'));
        left.sort();
        left
    };
    let is_listed = |name: &str| name == "kept";
    // The backup written at 200 is the first without it; the one at 100 lists it.
    prune_segments(at, is_listed, Some((100, 200)), None).unwrap();
    assert_eq!(left(), ["dropped", "kept"]);
    // Later passes still count from the first backup without it.
    prune_segments(at, is_listed, Some((200, 300)), None).unwrap();
    assert_eq!(left(), ["dropped", "kept"]);
    // One backup does not say when it was written: nothing goes.
    prune_segments(at, is_listed, None, None).unwrap();
    assert_eq!(left(), ["dropped", "kept"]);
    prune_segments(at, is_listed, Some((201, 400)), None).unwrap();
    assert_eq!(left(), ["kept"]);

    // Listed again meanwhile, it counts from anew.
    std::fs::write(at.join("back"), b"x").unwrap();
    prune_segments(at, is_listed, Some((500, 500)), None).unwrap();
    let both = |name: &str| ["kept", "back"].contains(&name);
    prune_segments(at, both, Some((500, 600)), None).unwrap();
    prune_segments(at, is_listed, Some((600, 700)), None).unwrap();
    assert_eq!(left(), ["back", "kept"]);
}

#[test]
fn with_an_uploader_a_segment_no_backup_lists_goes_only_once_it_is_uploaded() {
    let dir = tempfile::tempdir().unwrap();
    let at = dir.path();
    std::fs::write(at.join("dropped"), b"x").unwrap();
    std::fs::write(at.join("kept"), b"x").unwrap();
    let listed = |name: &str| name == "kept";
    let left = |written, uploads| {
        prune_segments(at, listed, Some(written), Some(&Uploads::of(uploads))).unwrap();
        let mut left = names(at).unwrap();
        left.retain(|n| !n.starts_with('.'));
        left.len()
    };
    let all = Ok(u64::MAX);
    assert_eq!(left((100, 200), all), 2, "a kept backup may list it");
    assert_eq!(left((201, 400), Err("tooOld")), 2);
    assert_eq!(left((201, 400), Ok(1)), 2);
    assert_eq!(
        left((201, 400), all),
        1,
        "noted since the first backup without it"
    );
    assert!(at.join("kept").exists());
}

#[test]
fn with_an_uploader_an_app_without_a_backup_keeps_its_segments_until_all_are_uploaded() {
    let dir = tempfile::tempdir().unwrap();
    for c in ["a", "b"] {
        keep_segment(dir.path(), "app", &[1; 32], &c.repeat(64), b"x", None).unwrap();
    }
    let drop =
        |parts| drop_orphans(dir.path(), "app", Duration::ZERO, Some(&Uploads::of(parts))).unwrap();
    let later = dir.path().join("app").join(SEGMENTS);
    let later = later.join(segment_name(&[1; 32], &"b".repeat(64)));
    let hour = SystemTime::now() + Duration::from_secs(3600);
    let file = std::fs::File::options().write(true).open(later).unwrap();
    file.set_modified(hour).unwrap();
    let after = |secs| Ok(crate::types::now_secs() + secs);
    assert!(!drop(Err("tooOld")));
    assert!(!drop(after(1800)), "one is not uploaded");
    assert_eq!(kept_segments(dir.path(), "app").unwrap().len(), 2);
    assert!(drop(after(7200)));
}

#[test]
fn segments_go_with_the_last_backup_of_an_app_once_nothing_changes_there() {
    let dir = tempfile::tempdir().unwrap();
    let name = add_backup(dir.path(), "app", 1, 3, 10);
    keep_segment(dir.path(), "app", &[1; 32], &"a".repeat(64), b"x", None).unwrap();
    let drop_after = |age| drop_orphans(dir.path(), "app", Duration::from_secs(age), None).unwrap();
    assert!(!drop_after(0), "a backup is beside them");
    let at = dir.path().join("app");
    std::fs::remove_file(manifest_path(&at, &name)).unwrap();
    assert!(!drop_after(0), "a backup without its manifest");
    std::fs::remove_file(at.join(&name)).unwrap();
    assert!(!drop_after(60), "one was there a moment ago");
    assert!(drop_after(0));
    assert!(!at.join(SEGMENTS).exists());
    assert!(!drop_after(0), "nothing is left to do");
}

#[cfg(unix)]
#[test]
fn a_note_that_does_not_read_is_told_and_lost_and_found_is_no_app() {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, key) = (tempfile::tempdir().unwrap(), [7; 32]);
    let waiting = Waiting {
        lost: [(1, 1)].into(),
        ..Waiting::default()
    };
    note_waiting(dir.path(), &key, "app", &waiting).unwrap();
    std::fs::create_dir_all(dir.path().join("unread").join(SEGMENTS).join(WAITING)).unwrap();
    let found = dir.path().join("lost+found");
    std::fs::create_dir(&found).unwrap();
    let mode = |m| std::fs::set_permissions(&found, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o000); // proves nothing as root, who reads it all the same
    let read = all_waiting(dir.path(), &key);
    mode(0o700);
    let (all, unread) = read.unwrap();
    assert_eq!(all, [("app".to_owned(), waiting)].into());
    assert_eq!(unread, ["unread".to_owned()].into());
    let e = waiting_of(dir.path(), &key, "unread").unwrap_err();
    assert!(e.to_string().contains("unread/segments/.waiting"), "{e}");
}

/// An operator puts the backups a cluster is founded again from into such a folder.
#[test]
fn a_hidden_folder_of_a_backup_directory_is_no_app() {
    let dir = tempfile::tempdir().unwrap();
    for name in ["app", ".restore"] {
        std::fs::create_dir(dir.path().join(name)).unwrap();
    }
    assert_eq!(app_names(dir.path()).unwrap(), ["app"]);
}

#[test]
fn what_waited_before_a_note_read_is_added_to_it() {
    let waits = |first: u64, last: u64, lost: u64| Waiting {
        segments: [
            (hash_of("both"), (first, last)),
            (hash_of(&first.to_string()), (first, last)),
        ]
        .into(),
        lost: [(lost, lost)].into(),
    };
    let mut noted = waits(10, 20, 1);
    noted.add(waits(15, 30, 2));
    let spans = [("both", (10, 30)), ("10", (10, 20)), ("15", (15, 30))];
    assert_eq!(noted.segments, spans.map(|(h, s)| (hash_of(h), s)).into());
    assert_eq!(noted.lost, [(1, 1), (2, 2)].into());
}

#[test]
fn a_directory_that_does_not_list_whole_is_not_one_without_backups() {
    let error = || std::io::Error::from(std::io::ErrorKind::Interrupted);
    assert!(whole([Ok(SEGMENTS.into()), Err(error())]).is_err());
    assert!(holds_no_backup(Err(error())).is_err());
    assert!(holds_no_backup(whole([Ok(SEGMENTS.into()), Ok(UNLISTED.into())])).unwrap());
    assert!(!holds_no_backup(whole([Ok("1.3.a.snap".into())])).unwrap());
}

#[cfg(unix)]
#[test]
fn segments_beside_a_backup_stay_while_the_directory_does_not_list() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let _name = add_backup(dir.path(), "app", 1, 3, 10);
    keep_segment(dir.path(), "app", &[1; 32], &"a".repeat(64), b"x", None).unwrap();
    let at = dir.path().join("app");
    let mode = |m| std::fs::set_permissions(&at, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o300);
    let _dropped = drop_orphans(dir.path(), "app", Duration::ZERO, None);
    mode(0o700);
    assert_eq!(kept_segments(dir.path(), "app").unwrap().len(), 1);
}

#[test]
fn a_segment_stays_for_a_backup_written_before_the_clock_went_back() {
    let dir = tempfile::tempdir().unwrap();
    let key = file_key(&[7; 32], "app");
    keep_segment(dir.path(), "app", &key, &"a".repeat(64), b"x", None).unwrap();
    let _lists_it = add_backup(dir.path(), "app", 50, 3, 1000);
    let first = add_backup(dir.path(), "app", 1, 4, 450);
    let pass = |index| {
        let covered = Covered {
            app: true,
            subject: "app".to_owned(),
            group: 4,
            index: Some(index),
            fault: None,
        };
        let mut checked = check_newest(dir.path(), &[7; 32], &covered, None);
        assert!(checked.found.good);
        checked.may_prune = true;
        checked
            .prune_segments(dir.path(), "app", &key, None)
            .unwrap();
    };
    pass(1);
    let _later = add_backup(dir.path(), "app", 2, 4, 460);
    for file in [
        dir.path().join("app").join(&first),
        manifest_path(&dir.path().join("app"), &first),
    ] {
        std::fs::remove_file(file).unwrap();
    }
    pass(2);
    let kept = kept_segments(dir.path(), "app").unwrap();
    assert!(kept.contains(&segment_name(&key, &"a".repeat(64))));
}

/// The state may have dropped them long before the oldest copy, by a clock that was wrong.
#[test]
fn the_segments_of_the_copy_the_pieces_go_on_from_stay() {
    let dir = tempfile::tempdir().unwrap();
    let key = file_key(&[7; 32], "app");
    let (listed, other) = (hash_of("listed"), hash_of("other"));
    for hash in [listed, other] {
        keep_segment(dir.path(), "app", &key, &hash.to_string(), b"x", None).unwrap();
    }
    let pass = |now, kept| {
        let found = GroupBackup {
            written_at: Some(now),
            ..GroupBackup::default()
        };
        let mut group = CheckedGroup::of_pieces(3, found, [].into(), kept, now, None);
        group.may_prune = true;
        group.prune_segments(dir.path(), "app", &key, None).unwrap();
        let names = kept_segments(dir.path(), "app").unwrap();
        names.into_iter().filter(|n| !n.starts_with('.')).collect()
    };
    let names = |of: &[SegmentHash]| -> BTreeSet<String> {
        of.iter()
            .map(|h| segment_name(&key, &h.to_string()))
            .collect()
    };
    // While no clean-up said what the copies list, any may be of one.
    for now in [100, 200] {
        let left: BTreeSet<String> = pass(now, None);
        assert_eq!(left, names(&[listed, other]));
    }
    let kept = SegmentsKept {
        oldest: 300,
        segments: [listed].into(),
    };
    assert_eq!(pass(300, Some(kept)), names(&[listed]));
}

/// What an earlier note says of a segment is in question until a clean-up looked at it.
#[test]
fn what_the_newest_lists_counts_as_noted_only_after_a_clean_up() {
    let dir = tempfile::tempdir().unwrap();
    let key = file_key(&[7; 32], "app");
    keep_segment(dir.path(), "app", &key, &"a".repeat(64), b"x", None).unwrap();
    let _name = add_backup(dir.path(), "app", 1, 3, 10);
    let covered = Covered {
        app: true,
        subject: "app".to_owned(),
        group: 3,
        index: Some(1),
        fault: None,
    };
    let mut checked = check_newest(dir.path(), &[7; 32], &covered, None);
    let prunes = |checked: &mut CheckedGroup, may| {
        checked.may_prune = may;
        let _pruned = checked.prune_segments(dir.path(), "app", &key, None);
        (
            checked.segments().is_some(),
            checked.segments_noted().is_some(),
        )
    };
    assert_eq!(prunes(&mut checked, false), (true, false));
    assert_eq!(prunes(&mut checked, true), (true, true));
    let last = checked.clone();
    let _later = add_backup(dir.path(), "app", 2, 3, 20);
    let covered = Covered {
        index: Some(2),
        ..covered
    };
    let mut again = check_newest(dir.path(), &[7; 32], &covered, Some(&last));
    assert_eq!(prunes(&mut again, false), (true, false));
}

#[test]
fn a_backup_that_opened_is_not_read_again_where_its_segments_do_not_list() {
    let (dir, key) = (tempfile::tempdir().unwrap(), file_key(&[7; 32], "app"));
    let _name = add_backup(dir.path(), "app", 1, 4, 450);
    std::fs::write(dir.path().join("app").join(SEGMENTS), b"no directory").unwrap();
    let covered = Covered {
        app: true,
        subject: "app".to_owned(),
        group: 4,
        index: Some(1),
        fault: None,
    };
    let mut first = check_newest(dir.path(), &[7; 32], &covered, None);
    // As a pass finds a directory that did not change lately.
    let now = SystemTime::now() + SETTLED * 2;
    first.listed = Directory::settled(&dir.path().join("app"), now).map(|d| (d, Instant::now()));
    assert!(first.stands(4, first.listed.as_ref()));
    first.may_prune = true;
    assert!(first.prune_segments(dir.path(), "app", &key, None).is_err());
    let next = check_newest(dir.path(), &[7; 32], &covered, Some(&first));
    assert!(next.relisted, "the clean-up is tried again");
    let read = |c: &CheckedGroup| Arc::clone(c.segments().unwrap().0);
    assert!(Arc::ptr_eq(&read(&first), &read(&next)));
}

#[test]
fn a_backup_after_the_last_check_is_told_from_the_ones_before() {
    let dir = tempfile::tempdir().unwrap();
    let last = CheckedGroup {
        group: 3,
        found: GroupBackup {
            index: Some(5),
            ..GroupBackup::default()
        },
        ..CheckedGroup::default()
    };
    let followed = |group| CheckedGroup::is_followed(Some(&last), dir.path(), "app", group);
    assert!(!followed(3), "no directory");
    let _known = add_backup(dir.path(), "app", 5, 3, 10);
    assert!(!followed(3) && !followed(4));
    let _new = add_backup(dir.path(), "app", 6, 3, 20);
    assert!(followed(3) && !followed(4));
    let _moved = add_backup(dir.path(), "app", 1, 4, 30);
    assert!(followed(4), "another group's index says nothing");
}

#[test]
fn a_backup_is_marked_also_where_the_clock_went_back() {
    let waits = Waiting {
        lost: [(20, 10)].into(),
        ..Waiting::default()
    };
    assert_eq!(
        [9, 10, 20, 21].map(|at| waits.marks(at)),
        [false, true, true, false]
    );
}

#[test]
fn the_oldest_and_the_latest_backup_count_every_group_of_the_app() {
    let dir = tempfile::tempdir().unwrap();
    let _old = add_backup(dir.path(), "app", 50, 2, 100);
    let _new = add_backup(dir.path(), "app", 9, 3, 500);
    let written = || {
        newest(
            dir.path(),
            &[7; 32],
            "app",
            |g, _| g == 3,
            &Seen::new(),
            true,
        )
        .1
    };
    assert_eq!(written(), Some((100, 500)));
    // The state of a full copy may list files too.
    let of = pack::History {
        app: "app".into(),
        group: 3,
        founding: "f0".into(),
    };
    let last = calimero_log::testing::entry(1, 700, None).log_id;
    let copied = copy::write_one(dir.path(), &[7; 32], of, last, (b"k", b"v"));
    assert_eq!(written(), None);
    for file in [
        manifest_path(&dir.path().join("app"), &copied),
        dir.path().join("app").join(&copied),
    ] {
        std::fs::remove_file(file).unwrap();
    }
    assert_eq!(written(), Some((100, 500)));
    std::fs::write(dir.path().join("app").join(file_name(1, 2, "1-1-a")), b"x").unwrap();
    assert_eq!(written(), None);
}

#[test]
fn between_groups_the_one_whose_newest_backup_was_written_last_is_taken() {
    let dir = tempfile::tempdir().unwrap();
    let newest = |counts: fn(u64, &str) -> bool| {
        find_newest(dir.path(), &[7; 32], "app", counts).map(|f| f.name)
    };
    let _lower = add_backup(dir.path(), "app", 80, 3, 100);
    let of_3 = add_backup(dir.path(), "app", 90, 3, 200);
    let _before = add_backup(dir.path(), "app", 4, 5, 150);
    assert_eq!(newest(ANY).unwrap(), of_3);
    let _tie = add_backup(dir.path(), "app", 1, 2, 200);
    assert_eq!(newest(ANY).unwrap(), of_3, "the higher group");
    let of_5 = add_backup(dir.path(), "app", 5, 5, 201);
    assert_eq!(newest(ANY).unwrap(), of_5, "whatever its index");
    assert_eq!(newest(|g, _| g != 5).unwrap(), of_3);

    // Files 4 and 5 are good, but not the newest: none of an earlier group's stands in either.
    let bare = file_name(6, 5, "6-1-a");
    std::fs::write(dir.path().join("app").join(&bare), b"x").unwrap();
    let e = newest(ANY).unwrap_err();
    assert_eq!(e.code(), "BAD_BACKUP", "{e}");
    assert!(e.to_string().contains(&bare), "{e}");
}

#[test]
fn a_file_over_its_limit_is_not_read_whole() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f");
    std::fs::write(&path, b"1234").unwrap();
    assert_eq!(read_at_most(&path, 4).unwrap().unwrap(), b"1234");
    assert_eq!(read_at_most(&path, 3).unwrap(), None);
}

#[test]
fn only_a_plain_file_is_read() {
    let dir = tempfile::tempdir().unwrap();
    let pipe = dir.path().join(KEYS).join("1.0.0");
    std::fs::create_dir(dir.path().join(KEYS)).unwrap();
    let made = std::process::Command::new("mkfifo").arg(&pipe).status();
    assert!(made.unwrap().success());
    let link = dir.path().join("link");
    std::fs::write(dir.path().join("f"), b"1234").unwrap();
    std::os::unix::fs::symlink("f", &link).unwrap();
    assert_eq!(read_at_most(&link, 4).unwrap().unwrap(), b"1234");

    let refused = "it is not a plain file";
    let named = format!("{}: {refused}", pipe.display());
    type Reads = fn(&Path) -> Option<String>;
    let reads: [(&str, Reads, &str); 7] = [
        (
            "a small file",
            |at| read_at_most(at, 4).err().map(|e| e.to_string()),
            refused,
        ),
        (
            "a file's hash",
            |at| file_sha256(at).err().map(|e| e.to_string()),
            refused,
        ),
        (
            "a backup",
            |at| {
                let read = listed_segments(&[7; 32], 1, "1-1-a", at, true);
                read.err().map(|e| e.to_string())
            },
            refused,
        ),
        (
            "the kept key",
            |at| {
                let dir = at.parent().unwrap().parent().unwrap();
                let read = check_ours(dir, "1.0.0", &[1; 32], &[7; 32]);
                read.err().map(|e| e.to_string())
            },
            &named,
        ),
        (
            "the key to keep",
            |at| {
                let dir = at.parent().unwrap().parent().unwrap();
                let kept = keep_cluster_key(dir, "1.0.0", &[1; 32], &[7; 32]);
                kept.err().map(|e| e.to_string())
            },
            &named,
        ),
        (
            "any kept key",
            |at| {
                let dir = at.parent().unwrap().parent().unwrap();
                let key = cluster_key_from(dir, &[1; 32]);
                key.err().map(|e| e.to_string())
            },
            &named,
        ),
        (
            "a note",
            |at| {
                let name = at.file_name().unwrap().to_str().unwrap();
                let note = read_note(at.parent().unwrap(), name);
                note.err().map(|e| e.to_string())
            },
            &named,
        ),
    ];
    for (what, read, refused) in reads {
        let (tell, told) = std::sync::mpsc::channel();
        let at = pipe.clone();
        let _reader = std::thread::spawn(move || tell.send(read(&at)));
        let e = told.recv_timeout(Duration::from_secs(5));
        let e = e.unwrap_or_else(|_| panic!("{what}: still waits for the pipe"));
        assert_eq!(e.as_deref(), Some(refused), "{what}");
    }
    std::os::unix::fs::symlink(KEYS, dir.path().join(CODE)).unwrap();
    let e = code(dir.path(), &[7; 32]).unwrap_err().to_string();
    let kept = dir.path().join(CODE).join("1.0.0");
    assert_eq!(e, format!("{}: {refused}", kept.display()));
}

/// Two backups of each subject, and a check of them made once their directories were settled.
fn settled_checks(subjects: &[&str], dir: &Path) -> Vec<(Covered, CheckedGroup)> {
    for s in subjects {
        let _older = add_backup(dir, s, 4, 3, 4);
        let _newest = add_backup(dir, s, 9, 3, 5);
    }
    std::thread::sleep(SETTLED + Duration::from_millis(1100));
    let check = |s: &&str| {
        let covered = Covered {
            app: true,
            subject: (*s).to_owned(),
            group: 3,
            index: Some(9),
            fault: None,
        };
        let mut good = check_newest(dir, &[7; 32], &covered, None);
        assert!(good.found.good && good.listed.is_some(), "{s}");
        // Of no file: gone once the directory is listed again.
        let _none = good.seen.insert(0, 0);
        (covered, good)
    };
    subjects.iter().map(check).collect()
}

#[test]
fn a_backup_is_good_again_only_once_its_segments_are_known_not_to_wait() {
    let mut group = CheckedGroup {
        found: GroupBackup {
            written_at: Some(5),
            good: true,
            ..GroupBackup::default()
        },
        opened: Some(Opened {
            files: [None, None],
            segments: [hash_of("listed")].into(),
        }),
        ..CheckedGroup::default()
    };
    let waiting = Waiting {
        segments: [(hash_of("listed"), (5, 5))].into(),
        ..Waiting::default()
    };
    group.lacks_files(Some(&waiting));
    assert_eq!(group.found.reason.as_deref(), Some(reason::FILES));
    group.lacks_files(None);
    assert!(group.found.good && group.found.reason.is_none());

    group.lacks_files(Some(&waiting));
    group.read_again();
    group.lacks_files(Some(&waiting));
    assert_eq!(group.found.reason.as_deref(), Some(reason::FILES));
}

#[test]
fn a_backup_directory_is_listed_again_once_it_changed_and_after_a_while() {
    let dir = tempfile::tempdir().unwrap();
    let subjects = ["same", "came", "went", "replaced", "damaged", "swapped"];
    let checks = settled_checks(&subjects, dir.path());
    let of = |s: &str| checks.iter().find(|(c, _)| c.subject == s).unwrap();
    let check = |c: &Covered, last: &CheckedGroup| {
        let now = check_newest(dir.path(), &[7; 32], c, Some(last));
        (!now.seen.contains_key(&0), now)
    };

    let (covered, good) = of("same");
    let (listed, again) = check(covered, good);
    assert!(!listed && again.found == good.found);
    assert!(!check(covered, &again).0, "nor the time after");
    let mut long_ago = again;
    long_ago.listed.as_mut().unwrap().1 -= RELIST_AFTER;
    assert!(check(covered, &long_ago).0, "after a while");
    let mut elsewhere = good.clone();
    elsewhere.listed.as_mut().unwrap().0.inode = of("came").1.listed.as_ref().unwrap().0.inode;
    assert!(check(covered, &elsewhere).0, "another directory, as old");
    let moved = Covered {
        group: 4,
        index: None,
        ..covered.clone()
    };
    assert!(!check(&moved, good).1.found.good, "another group's");
    let earlier = Covered {
        index: Some(8),
        ..covered.clone()
    };
    let (listed, unclear) = check(&earlier, good);
    assert!(!listed);
    assert_eq!(unclear.found.reason.as_deref(), Some(reason::UNCLEAR));

    // Each directory's own times are put back, as a copy that keeps them does.
    let at = |s: &str| dir.path().join(s);
    let older = |s: &str| {
        let names = backup_names(&at(s)).unwrap();
        at(s).join(names.first().unwrap())
    };
    let newest = |s: &str| {
        let names = backup_names(&at(s)).unwrap();
        at(s).join(names.last().unwrap())
    };
    let then: Vec<_> = subjects
        .iter()
        .map(|s| std::fs::metadata(at(s)).unwrap().modified().unwrap())
        .collect();
    let _came = add_backup(dir.path(), "came", 20, 3, 6);
    std::fs::remove_file(older("went")).unwrap();
    let other = at("replaced").join("other");
    std::fs::write(&other, b"x").unwrap();
    std::fs::rename(other, older("replaced")).unwrap();
    std::fs::write(newest("damaged"), b"x").unwrap();
    std::fs::rename(at("swapped"), at("before")).unwrap();
    let _status = std::process::Command::new("cp")
        .arg("-Rp")
        .args([at("before"), at("swapped")])
        .status()
        .unwrap();
    for (s, then) in subjects.iter().zip(then) {
        if *s == "damaged" {
            continue; // its directory did not change
        }
        let d = std::fs::File::open(at(s)).unwrap();
        d.set_modified(then).unwrap();
    }
    let changed = || {
        for s in ["came", "went", "replaced", "swapped"] {
            let (covered, good) = of(s);
            assert!(check(covered, good).0, "{s}");
        }
        assert_eq!(check(&of("came").0, &of("came").1).1.found.index, Some(20));
        let (_, damaged) = check(&of("damaged").0, &of("damaged").1);
        assert_eq!(damaged.found.reason.as_deref(), Some(reason::UNREADABLE));
    };
    changed();
    let settled = |now| Directory::settled(&at("came"), now).is_some();
    assert!(!settled(SystemTime::now()), "too recent");
    std::thread::sleep(SETTLED + Duration::from_millis(1100));
    assert!(settled(SystemTime::now()));
    let set_back = SystemTime::now() - Duration::from_secs(3600);
    assert!(!settled(set_back), "the clock was set back");
    changed();
}

#[test]
fn the_newest_backup_of_a_group_is_good_only_while_it_opens() {
    let key = [7; 32];
    let dir = tempfile::tempdir().unwrap();
    // Of the group the app was in before a restore, at a later index.
    let _old = add_backup(dir.path(), "app", 50, 2, 1);
    let name = add_backup(dir.path(), "app", 9, 3, 5);
    let at = dir.path().join("app");
    let covered = Covered {
        subject: "app".into(),
        group: 3,
        app: true,
        index: Some(9),
        fault: None,
    };
    let check = |last: Option<&CheckedGroup>| check_newest(dir.path(), &key, &covered, last);
    let expect = |index: Option<u64>, reason: Option<&str>| GroupBackup {
        index,
        written_at: index.map(|_| 5),
        good: reason.is_none(),
        reason: reason.map(str::to_owned),
        pieces: None,
    };
    let good = check(None);
    assert_eq!(good.found, expect(Some(9), None));
    assert_eq!(check(Some(&good)).found, good.found);

    // Whatever the files say, what went wrong in the pass stands.
    let failed = Covered {
        index: None,
        fault: Some(reason::FAILED),
        ..covered.clone()
    };
    assert_eq!(
        check_newest(dir.path(), &key, &failed, Some(&good)).found,
        expect(Some(9), Some("failed"))
    );
    // A later index than the pass backed up: a restore would not take this pass's.
    let earlier = Covered {
        index: Some(8),
        ..covered.clone()
    };
    assert_eq!(
        check_newest(dir.path(), &key, &earlier, None).found,
        expect(Some(9), Some("unclear"))
    );

    // Damaged since: the last pass's answer does not stand.
    let file = at.join(&name);
    let bytes = std::fs::read(&file).unwrap();
    let written = std::fs::metadata(&file).unwrap().modified().unwrap();
    let put = |bytes: &[u8], modified| {
        std::fs::write(&file, bytes).unwrap();
        let f = std::fs::File::options().write(true).open(&file).unwrap();
        f.set_modified(modified).unwrap();
    };
    let mut damaged = bytes.clone();
    *damaged.last_mut().unwrap() ^= 1;
    let later = written + std::time::Duration::from_secs(9);
    put(&damaged, later);
    let unreadable = check(Some(&good));
    assert_eq!(unreadable.found, expect(Some(9), Some("unreadable")));
    // One that opened is not read again while it looks the same; one that did not is, since
    // what kept it from being read may have passed.
    put(&damaged, written);
    assert_eq!(check(Some(&good)).found, good.found);
    put(&bytes, later);
    assert_eq!(check(Some(&unreadable)).found, good.found);
    put(&bytes, written);

    // A manifest that names the file as it is does not make frames that do not open good.
    put(&damaged, later);
    let manifest_file = manifest_path(&at, &name);
    let sealed = std::fs::read(&manifest_file).unwrap();
    let mut m = open_manifest(&key, "app", &name, &sealed).unwrap();
    m.sha256 = file_sha256(&file).unwrap();
    std::fs::write(&manifest_file, seal_manifest(&key, &name, &m).unwrap()).unwrap();
    assert_eq!(check(None).found, expect(Some(9), Some("unreadable")));
    // Nor do frames that open make good a file that is not the one it names.
    put(&bytes, later);
    assert_eq!(check(None).found, expect(Some(9), Some("unreadable")));

    // Whole again, but with no manifest.
    put(&bytes, written);
    std::fs::remove_file(&manifest_file).unwrap();
    assert_eq!(check(None).found, expect(None, Some("unreadable")));
    std::fs::write(&manifest_file, &sealed).unwrap();

    // A manifest that did not open is read again, though it looks the same.
    let stamped = std::fs::metadata(&manifest_file)
        .unwrap()
        .modified()
        .unwrap();
    let put_manifest = |bytes: &[u8]| {
        std::fs::write(&manifest_file, bytes).unwrap();
        let f = std::fs::File::options()
            .write(true)
            .open(&manifest_file)
            .unwrap();
        f.set_modified(stamped).unwrap();
    };
    let mut torn = sealed.clone();
    *torn.last_mut().unwrap() ^= 1;
    put_manifest(&torn);
    let unread = check(None);
    assert_eq!(unread.found, expect(None, Some("unreadable")));
    put_manifest(&sealed);
    assert_eq!(check(Some(&unread)).found, good.found);

    // Written later than this pass's, at a lower index.
    let _behind = add_backup(dir.path(), "app", 7, 3, 6);
    assert_eq!(
        check(Some(&good)).found,
        expect(None, Some("unclear")),
        "a restore would not know which to take"
    );
}

#[test]
fn a_newer_release_or_format_is_refused_clearly() {
    let key = [7; 32];
    let name = file_name(1, 2, "1-1-abc");
    let dir = backed_up(&key, "app", &name);
    let found = find_newest(dir.path(), &key, "app", ANY).unwrap();
    found.check_release("1.0.0").unwrap();
    found.check_release("1.2.0").unwrap();
    let of = |merod: &str| Found {
        manifest: Some(Manifest {
            merod: merod.into(),
            ..found.manifest.clone().unwrap()
        }),
        ..found.clone()
    };
    of("1.0.0+rc.48").check_release("1.0.0").unwrap();
    of("0.0.0").check_release("1.0.0-rc.15").unwrap();
    let e = found.check_release("1.0.0-rc.15").unwrap_err();
    assert_eq!(e.code(), "BACKUP_FROM_NEWER_RELEASE", "{e}");
    assert!(e.to_string().contains("1.0.0"), "{e}");

    let mut future = manifest("app", &name);
    future.format = COPY_FORMAT + 1;
    future.merod = "9.0.0".into();
    let sealed = seal_manifest(&key, &name, &future).unwrap();
    let e = open_manifest(&key, "app", &name, &sealed).unwrap_err();
    assert_eq!(e.code(), "UNKNOWN_BACKUP_FORMAT", "{e}");
    assert!(e.to_string().contains("9.0.0"), "{e}");
    assert!(e.to_string().contains(&format!("app/{name}")), "{e}");
}

/// Refused as it is: a kept key that is another cluster's or does not open, and, whichever
/// release's keys are there, a newest system backup another key sealed.
#[test]
fn a_directory_of_another_cluster_is_refused_as_it_is() {
    let refused = |dir: &Path, says: &str| {
        let kept = |file: &str| std::fs::read(dir.join(KEYS).join(file)).ok();
        let before = (kept("1.0.0"), kept("1.1.0"));
        let e = check_ours(dir, "1.0.0", &[1; 32], &[7; 32]).unwrap_err();
        assert!(e.to_string().contains(says), "{e}");
        assert_eq!((kept("1.0.0"), kept("1.1.0")), before);
    };
    let dir = tempfile::tempdir().unwrap();
    assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &[8; 32]).unwrap());
    refused(dir.path(), "another cluster's backups");
    std::fs::write(dir.path().join(KEYS).join("1.0.0"), b"half").unwrap();
    refused(dir.path(), "does not open with this node's storage key");

    let name = file_name(9, 1, "1-1-abc");
    let dir = backed_up(&[8; 32], SYSTEM, &name);
    assert!(keep_cluster_key(dir.path(), "1.1.0", &[2; 32], &[8; 32]).unwrap());
    refused(dir.path(), "no system backup");
    // A newer snapshot whose manifest is not there yet says nothing.
    let newer = dir.path().join(SYSTEM).join(file_name(10, 1, "1-2-abc"));
    std::fs::write(newer, b"cut").unwrap();
    refused(dir.path(), "no system backup");
    assert!(check_ours(dir.path(), "1.0.0", &[1; 32], &[8; 32])
        .unwrap()
        .is_empty());

    // Damaged, but beside a backup this cluster's key opens: its own directory.
    std::fs::write(dir.path().join(KEYS).join("1.0.0"), b"half").unwrap();
    let newest = manifest_path(&dir.path().join(SYSTEM), &file_name(10, 1, "1-2-abc"));
    std::fs::write(newest, b"half").unwrap();
    assert!(check_ours(dir.path(), "1.0.0", &[1; 32], &[8; 32])
        .unwrap()
        .is_empty());
    refused(dir.path(), "no system backup");
}

/// A group is backed up only at or past the index of its newest backup there.
#[test]
fn a_group_is_backed_up_at_or_past_its_newest_backup() {
    let dir = tempfile::tempdir().unwrap();
    check_none_newer(dir.path(), "app", 3, 0).unwrap();
    std::fs::create_dir(dir.path().join("app")).unwrap();
    for (index, group) in [(8, 3), (9, 3), (20, 4)] {
        let name = file_name(index, group, "1-1-abc");
        let at = dir.path().join("app");
        std::fs::write(manifest_path(&at, &name), b"sealed").unwrap();
        std::fs::write(at.join(name), b"frames").unwrap();
    }
    let at = dir.path().join("app");
    std::fs::write(at.join(file_name(30, 3, "1-1-abc")), b"frames").unwrap();
    // One being written has its manifest first, and one that lost its file was there.
    std::fs::remove_file(at.join(file_name(9, 3, "1-1-abc"))).unwrap();
    let e = check_none_newer(dir.path(), "app", 3, 8).unwrap_err();
    assert!(e.to_string().contains("app backup at index 9"), "{e}");
    check_none_newer(dir.path(), "app", 3, 9).unwrap();
    check_none_newer(dir.path(), "app", 5, 1).unwrap();
}

/// A backup of session group `k` in `dir`, at `index`: its file.
fn session_backup(dir: &Path, k: u32, index: u64) -> PathBuf {
    let subject = session_subject(k);
    let name = add_backup(dir, &subject, index, session_group(k), index);
    dir.join(subject).join(name)
}

/// An old backup of a session group goes, also one a kill left without its file or with that not
/// yet under its name. What is another group's, another cluster's or no backup stays.
#[test]
fn old_session_backups_go_and_nothing_else() {
    let dir = tempfile::tempdir().unwrap();
    let whole = session_backup(dir.path(), 0, 1);
    let cut = session_backup(dir.path(), 0, 2);
    std::fs::remove_file(&cut).unwrap();
    let unnamed = session_backup(dir.path(), 0, 3);
    let waits = aside(
        unnamed.parent().unwrap(),
        unnamed.file_name().unwrap().to_str().unwrap(),
    );
    std::fs::rename(&unnamed, waits).unwrap();
    let mine = session_backup(dir.path(), 1, 1);
    let at = mine.parent().unwrap().to_owned();
    let other_group = add_backup(dir.path(), "session-1", 3, 3, 3);
    let foreign = backed_up(
        &[9; 32],
        "session-1",
        &file_name(9, session_group(1), "1-1-abc"),
    );
    for name in names(&foreign.path().join("session-1")).unwrap() {
        let _bytes = std::fs::copy(foreign.path().join("session-1").join(&name), at.join(name));
    }
    for name in ["notes", "zz.snap", "zz.snap.manifest"] {
        std::fs::write(at.join(name), b"x").unwrap();
    }
    let mut kept: BTreeSet<String> = names(&at).unwrap().into_iter().collect();
    for name in names(&at).unwrap() {
        if name.starts_with(mine.file_name().unwrap().to_str().unwrap()) {
            let _mine = kept.remove(&name);
        }
    }
    assert_eq!(kept.len(), 7, "{kept:?}");
    std::fs::create_dir(dir.path().join("session-2")).unwrap();
    let past = add_backup(dir.path(), "session-4", 1, session_group(0), 1);
    let app = add_backup(dir.path(), "app", 1, session_group(0), 1);

    let (_done, log) = logged(|| drop_session_backups(dir.path(), &[7; 32]));
    assert!(log.contains("backups=4"), "{log}");
    assert!(!whole.parent().unwrap().exists() && !dir.path().join("session-2").exists());
    assert_eq!(
        names(&at).unwrap().into_iter().collect::<BTreeSet<_>>(),
        kept
    );
    assert!(at.join(other_group).exists());
    assert!(dir.path().join("session-4").join(past).exists());
    assert!(dir.path().join("app").join(app).exists());
    let (_done, log) = logged(|| drop_session_backups(dir.path(), &[7; 32]));
    assert!(log.is_empty(), "{log}");
}

/// Stopped after any one of its deletions, the clean-up leaves what the next one finishes.
#[test]
fn a_clean_up_of_session_backups_cut_short_is_finished_by_the_next() {
    let dir = tempfile::tempdir().unwrap();
    let file = session_backup(dir.path(), 0, 1);
    // A directory in the file's place stops it at its first deletion.
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let (_done, log) = logged(|| drop_session_backups(dir.path(), &[7; 32]));
    assert!(log.contains("does not go"), "{log}");
    let sealed = manifest_path(
        &dir.path().join("session-0"),
        file.file_name().unwrap().to_str().unwrap(),
    );
    assert!(sealed.exists(), "it still says whose the file is");
    std::fs::remove_dir(&file).unwrap();
    drop_session_backups(dir.path(), &[7; 32]);
    assert!(!dir.path().join("session-0").exists());
}

/// Nothing goes from a directory that does not list whole, from behind a link, or from what is no
/// directory.
#[test]
fn old_session_backups_stay_where_the_directory_is_not_read_for_certain() {
    use std::os::unix::fs::{symlink, PermissionsExt as _};
    let (dir, elsewhere) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let hidden = session_backup(dir.path(), 0, 1);
    let linked = session_backup(elsewhere.path(), 1, 1);
    symlink(linked.parent().unwrap(), dir.path().join("session-1")).unwrap();
    std::fs::write(dir.path().join("session-2"), b"no directory").unwrap();
    let next = session_backup(dir.path(), 3, 1);
    // Files in it open, but it does not list.
    let at = hidden.parent().unwrap();
    let mode = |m| std::fs::set_permissions(at, std::fs::Permissions::from_mode(m)).unwrap();
    mode(0o300);
    let (_done, log) = logged(|| drop_session_backups(dir.path(), &[7; 32]));
    mode(0o700);
    assert!(
        log.contains("session-0") && log.contains("does not go"),
        "{log}"
    );
    assert!(hidden.exists() && linked.exists());
    assert!(dir.path().join("session-2").is_file());
    assert!(!next.exists(), "the next group's go");
}

/// The newest backup of every subject is the cluster's, and a directory that does not read is
/// not taken for an empty one.
#[test]
fn a_directory_is_ours_only_with_every_subject_in_it() {
    let ours = [8; 32];
    for subject in ["0a1b2c", "tenant-org"] {
        let dir = backed_up(&[9; 32], subject, &file_name(9, 7, "1-1-abc"));
        let e = check_ours(dir.path(), "1.0.0", &[1; 32], &ours).unwrap_err();
        assert!(e.to_string().contains(subject), "{e}");
    }
    // Damaged, in a directory whose kept key is this cluster's.
    let dir = backed_up(&[9; 32], "app", &file_name(9, 7, "1-1-abc"));
    assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &ours).unwrap());
    let unopened = check_ours(dir.path(), "1.0.0", &[1; 32], &ours).unwrap();
    assert_eq!(unopened, ["app"]);

    let dir = backed_up(&ours, "0a1b2c", &file_name(9, 7, "1-1-abc"));
    // The root of a disk has a directory of its own, and an operator may keep notes there.
    std::fs::create_dir(dir.path().join("lost+found")).unwrap();
    std::fs::write(dir.path().join("notes"), b"x").unwrap();
    assert!(check_ours(dir.path(), "1.0.0", &[1; 32], &ours)
        .unwrap()
        .is_empty());

    // Not a directory: it does not list, as one the node may not read.
    std::fs::write(dir.path().join(SYSTEM), b"x").unwrap();
    assert!(check_none_newer(dir.path(), SYSTEM, 1, 0).is_err());
    check_none_newer(dir.path(), "none", 1, 0).unwrap();
}

/// A new founding makes a new key: it is refused in the directory of the one before, on any
/// release, also beside copies of that one's key for several releases.
#[test]
fn a_new_founding_is_refused_in_the_directory_of_the_one_before() {
    let (before, now) = ([8; 32], [7; 32]);
    let dir = backed_up(&before, SYSTEM, &file_name(9, 1, "1-1-abc"));
    let refused = |release: &str, storage_key: [u8; 32]| {
        check_ours(dir.path(), release, &storage_key, &now)
            .unwrap_err()
            .to_string()
    };
    assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &before).unwrap());
    assert!(refused("1.0.0", [1; 32]).contains("another cluster's backups"));
    assert!(refused("1.1.0", [2; 32]).contains("no system backup"));
    assert!(keep_cluster_key(dir.path(), "1.1.0", &[2; 32], &before).unwrap());
    for (release, storage_key) in [("1.0.0", [1; 32]), ("1.1.0", [2; 32])] {
        assert!(refused(release, storage_key).contains("another cluster's backups"));
    }
    assert!(refused("1.2.0", [3; 32]).contains("no system backup"));
}

/// Another cluster's backups in this cluster's directory: no restore takes one, none passes
/// for the newest, and a pass leaves them and the bytes of files beside them as they are.
#[test]
fn a_foreign_backup_is_never_taken_changed_or_deleted() {
    let (ours, theirs) = ([7; 32], [9; 32]);
    let dir = tempfile::tempdir().unwrap();
    assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &ours).unwrap());
    let own = add_backup(dir.path(), "app", 5, 3, 100);
    let bring = |subject: &str, index: u64| {
        let name = file_name(index, 3, "1-1-abc");
        let from = backed_up(&theirs, subject, &name);
        let to = dir.path().join(subject);
        std::fs::create_dir_all(&to).unwrap();
        let name = stored_name(subject, &name);
        move_backup(&from.path().join(subject), &to, &name).unwrap();
        name
    };
    let foreign = bring("elsewhere", 9);
    let lower = bring("app", 2);
    for subject in ["app", "elsewhere"] {
        let key = file_key(&theirs, subject);
        keep_segment(dir.path(), subject, &key, &"a".repeat(64), b"x", None).unwrap();
    }
    // Noted long ago: it goes as soon as it is known that no backup lists it.
    let noted = [(segment_name(&file_key(&theirs, "app"), &"a".repeat(64)), 1)];
    let noted = serde_json::to_vec(&BTreeMap::from(noted)).unwrap();
    put_file(&dir.path().join("app").join(SEGMENTS), UNLISTED, &noted).unwrap();
    let files = || {
        let mut all = BTreeMap::new();
        for at in ["app", "elsewhere"].map(|s| dir.path().join(s)) {
            for at in [at.clone(), at.join(SEGMENTS)] {
                for name in names(&at).unwrap() {
                    if let Ok(bytes) = std::fs::read(at.join(&name)) {
                        let _none = all.insert(at.join(name), bytes);
                    }
                }
            }
        }
        all
    };
    let before = files();
    assert_eq!(before.len(), 9);

    let unopened = check_ours(dir.path(), "1.0.0", &[1; 32], &ours).unwrap();
    assert_eq!(unopened, ["elsewhere"]);
    for (subject, name) in [("elsewhere", &foreign), ("app", &lower)] {
        let e = find(dir.path(), &ours, subject, name).unwrap_err();
        assert_eq!(e.code(), "BAD_BACKUP", "{e}");
        assert!(!drop_orphans(dir.path(), subject, Duration::ZERO, None).unwrap());
    }
    let newest = |subject: &str| find_newest(dir.path(), &ours, subject, |_, _| true);
    assert!(newest("elsewhere")
        .unwrap_err()
        .to_string()
        .contains(&foreign));
    assert_eq!(newest("app").unwrap().name, own);
    let covered = Covered {
        app: true,
        subject: "app".to_owned(),
        group: 3,
        index: Some(5),
        fault: None,
    };
    let mut checked = check_newest(dir.path(), &ours, &covered, None);
    assert!(checked.found.good);
    let key = file_key(&ours, "app");
    checked.may_prune = true;
    checked
        .prune_segments(dir.path(), "app", &key, None)
        .unwrap();
    assert_eq!(files(), before);

    let higher = bring("app", 8);
    assert!(newest("app").unwrap_err().to_string().contains(&higher));
}

#[test]
fn the_cluster_key_is_kept_per_release_and_opens_only_there() {
    let dir = tempfile::tempdir().unwrap();
    let k_c = [3; 32];
    assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &k_c).unwrap());
    assert!(!keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &k_c).unwrap());
    assert!(keep_cluster_key(dir.path(), "1.1.0", &[2; 32], &k_c).unwrap());
    assert!(keep_cluster_key(dir.path(), "../x", &[2; 32], &k_c).is_err());
    // A kept copy that opens to nothing, or to another key, is refused and left in place.
    assert!(keep_cluster_key(dir.path(), "1.0.0", &[9; 32], &k_c).is_err());
    assert!(keep_cluster_key(dir.path(), "1.0.0", &[1; 32], &[4; 32]).is_err());
    assert_eq!(cluster_key_from(dir.path(), &[1; 32]).unwrap(), k_c);
    assert_eq!(cluster_key_from(dir.path(), &[2; 32]).unwrap(), k_c);
    let e = cluster_key_from(dir.path(), &[9; 32]).unwrap_err();
    assert!(e.to_string().contains("\"1.0.0\", \"1.1.0\""), "{e}");
}

#[test]
fn code_is_kept_sealed_and_read_back_only_when_it_matches_its_hash() {
    let dir = tempfile::tempdir().unwrap();
    let bytes = b"\0asm component".to_vec();
    let hash = hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes));
    assert!(keep_code(dir.path(), &[7; 32], &hash, &bytes).unwrap());
    assert!(!keep_code(dir.path(), &[7; 32], &hash, &bytes).unwrap());
    let raw = std::fs::read(dir.path().join(CODE).join(&hash)).unwrap();
    assert!(!raw.windows(9).any(|w| w == b"component"), "sealed on disk");
    assert_eq!(
        code(dir.path(), &[7; 32]).unwrap(),
        vec![(hash.clone(), bytes)]
    );
    assert!(
        code(dir.path(), &[8; 32]).unwrap().is_empty(),
        "another cluster's"
    );
    // Bytes kept under another hash are not taken.
    assert!(keep_code(dir.path(), &[7; 32], "00ff", b"other").unwrap());
    let (kept, log) = logged(|| code(dir.path(), &[7; 32]).unwrap());
    assert_eq!(kept.len(), 1);
    assert!(
        log.contains("do not open") && log.contains("files=1"),
        "{log}"
    );

    std::fs::remove_dir_all(dir.path().join(CODE)).unwrap();
    std::fs::write(dir.path().join(CODE), b"no directory").unwrap();
    let (kept, log) = logged(|| code(dir.path(), &[7; 32]).unwrap());
    assert!(kept.is_empty() && log.contains("does not list"), "{log}");
}

#[test]
fn a_renamed_backup_and_an_unknown_organization_s_are_told() {
    let dir = tempfile::tempdir().unwrap();
    let kept = add_backup(dir.path(), "tenant-acme", 1, 3, 1);
    let newest = add_backup(dir.path(), "tenant-acme", 2, 3, 2);
    let find = || find_newest(dir.path(), &[7; 32], "tenant-acme", ANY).unwrap();
    let (found, log) = logged(find);
    assert!(found.name == newest && log.is_empty(), "{log}");

    let at = dir.path().join("tenant-acme");
    for name in [newest.clone(), format!("{newest}{MANIFEST_SUFFIX}")] {
        std::fs::rename(at.join(&name), at.join(format!("old-{name}"))).unwrap();
    }
    let (found, log) = logged(find);
    assert_eq!(found.name, kept);
    assert!(log.contains("passed over"), "{log}");

    assert_eq!(tenants_beside(dir.path(), |org| org == "acme"), 0);
    assert_eq!(tenants_beside(dir.path(), |_| false), 1);
}

#[test]
fn the_manifest_key_matches_its_known_answer() {
    // HMAC-SHA256([7; 32], "calimero.backup.manifest.v1"), as every node of
    // every release derives it.
    assert_eq!(
        hex::encode(tag(&[7; 32], MANIFEST_LABEL)),
        "1be60017d3afba7725d99b941761ca8a2797c39a33b0edb3c2ed51613d53570d"
    );
    let m = manifest("app", &file_name(1, 2, "1-1-abc"));
    let mut keys: Vec<String> = serde_json::to_value(&m)
        .unwrap()
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    keys.sort();
    assert_eq!(
        keys,
        [
            "app",
            "format",
            "group",
            "index",
            "merod",
            "node",
            "release",
            "sha256",
            "snapshotId",
            "writtenAt"
        ]
    );
}

#[test]
fn the_file_key_matches_its_known_answer() {
    assert_eq!(
        hex::encode(file_key(&[7; 32], "app")),
        "fd6f5681b66993559e8d5027662473049b1a25fe667a1383454003d7db41fdf6"
    );
}

#[test]
fn the_cluster_identity_matches_its_known_answer() {
    // HMAC-SHA256([1; 32], "calimero.cluster-identity.v1") as the Ed25519 seed.
    let key = cluster_identity_key(&[1; 32]);
    assert_eq!(
        hex::encode(key.to_bytes()),
        "e0dbdecf4f52790ed642083a9a60385823234a1334b17efb432568cab988a4db"
    );
    assert_eq!(
        hex::encode(key.verifying_key().to_bytes()),
        "c0bfb91fd240b8b36345da220f2a4040028c563d3499d01af91919e90fe1990a"
    );
    assert_ne!(
        key.verifying_key(),
        cluster_identity_key(&[2; 32]).verifying_key()
    );
}
