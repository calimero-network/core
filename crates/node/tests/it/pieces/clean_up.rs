//! What a node deletes of its packs and full copies once a program has them elsewhere.

use std::os::unix::fs::MetadataExt as _;
use std::path::Path;

use calimero_node::types::{now_secs, AppRecord};

use super::*;
use crate::backup_files::delete_file;
use crate::harness::{self, poll::eventually};

mod elsewhere;

/// The program that copies the node's backup directory has every file in it as it is now, and each
/// segment written before `kept_before`.
fn uploaded(node: &Node, kept_before: u64) {
    let dir = node.config.backup_dir.as_ref().unwrap();
    let mut done = serde_json::Map::new();
    for of in std::fs::read_dir(dir).unwrap().map(Result::unwrap) {
        for file in std::fs::read_dir(of.path()).unwrap().map(Result::unwrap) {
            let m = file.metadata().unwrap();
            let name = [of.file_name(), file.file_name()].map(|n| n.into_string().unwrap());
            let mtime_ns = m.mtime() * 1_000_000_000 + m.mtime_nsec();
            let _none = done.insert(name.join("/"), json!([m.len(), mtime_ns, now_secs()]));
        }
    }
    let said = json!({
        "format": 1,
        "url": node.config.backup_upload_url,
        "answeredAt": now_secs(),
        "done": done,
        "parts": { "keptBefore": kept_before, "at": now_secs() },
    });
    let state = node.config.backup_upload_state.as_ref().unwrap();
    std::fs::write(state, said.to_string()).unwrap();
}

/// Changes what that program says.
fn says(node: &Node, change: impl FnOnce(&mut serde_json::Value)) {
    let state = node.config.backup_upload_state.as_ref().unwrap();
    let said = std::fs::read(state).unwrap();
    let mut said: serde_json::Value = serde_json::from_slice(&said).unwrap();
    change(&mut said);
    std::fs::write(state, said.to_string()).unwrap();
}

/// The program does not have the file `path` after all.
fn not_uploaded(node: &Node, path: &str) {
    says(node, |said| {
        let was = said["done"].as_object_mut().unwrap().remove(path);
        assert!(was.is_some(), "{path}");
    });
}

/// A pass of `minute`, while the uploader works.
async fn uploading_pass(node: &Node, minute: u64) {
    answered(node, minute * 60);
    pass(node, minute).await.unwrap();
}

/// The operator sets one quota, and `node` knows it.
pub(super) async fn set_quota(w: &World, node: &Arc<Node>, name: &str, value: u64) {
    let change = typed(json!({ name: value }));
    let ops = ops_of(w, node).await;
    let set = (ops.ops()).quotas_set(change, Some(&harness::operator_sign));
    drop(set.await.unwrap());
    until(EVENTUALLY, "the node knows it", || {
        node.sys(|s| s.fleet.quotas.to_api_json()[name] == json!(value))
    })
    .await;
}

/// How many files the node's clean-up deletes, after it compared the states of the apps it leads.
async fn cleaned(node: &Node) -> usize {
    let _compared = node.compare_digests().await;
    node.clean_up_backups().await.unwrap()
}

/// As [`cleaned`], with `between` done once the node found something to delete, before it looks at that
/// again (`step` 0) or after (1).
async fn cleaned_around(node: &Arc<Node>, step: usize, between: impl AsyncFnOnce()) -> usize {
    let dir = &node.config.data_dir;
    testing::hold_clean_ups(dir, step, true);
    let cleaning = Arc::clone(node);
    let cleaning = tokio::spawn(async move { cleaned(&cleaning).await });
    until(EVENTUALLY, "it found something to delete", || {
        testing::parked_clean_ups(dir, step) == 1
    })
    .await;
    between().await;
    testing::hold_clean_ups(dir, step, false);
    cleaning.await.unwrap()
}

/// `value` is written, and backed up in `minute` with a full copy if one is due.
async fn write_in(w: &World, node: &Node, value: u64, minute: u64) {
    w.write(value).await;
    applied_everywhere(w).await;
    uploading_pass(node, minute).await;
    let failed = node.write_due_copies().await;
    assert!(failed.is_empty(), "{failed:?}");
}

/// From minute `first` on the app has a full copy, packs after it, another copy nine days later, and
/// a pack after that, all by `node`. Answers the rows it had in each of these minutes.
async fn with_two_copies(w: &World, node: &Node, first: u64) -> Vec<(u64, Rows)> {
    let had = two_copies(w, node, first).await;
    days_go_by(node).await;
    had
}

/// [`with_two_copies`], all of which came just now.
async fn two_copies(w: &World, node: &Node, first: u64) -> Vec<(u64, Rows)> {
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    let (mut had, before) = (Vec::new(), copies(node, &w.app).len());
    let minutes = [first, first + 10, first + 9 * DAY, first + 9 * DAY + 2];
    for (value, minute) in (1..).zip(minutes) {
        write_in(w, node, value, minute).await;
        had.push((minute, live_rows(node, &w.app)));
    }
    assert_eq!(copies(node, &w.app).len(), before + 2);
    had
}

/// Nine days for the node's clean-up: more than it keeps all of. The files so far came long after their
/// minutes, as if they had been brought back, and are old enough from here on.
async fn days_go_by(node: &Node) {
    // The times of files count in seconds.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    testing::clean_up_ahead(&node.config.data_dir, Duration::from_secs(9 * 86_400));
}

/// [`with_two_copies`], the last pack two minutes ago. Answers its minute.
async fn with_older_files(w: &World, node: &Node) -> u64 {
    let had = with_two_copies(w, node, now_secs() / 60 - 9 * DAY - 4).await;
    had.last().unwrap().0
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_a_full_copy_replaces_goes_once_all_is_uploaded() {
    let w = World::new().await;
    let node = w.leader().await;
    let last = with_older_files(&w, &node).await;
    testing::orphaned_after(&node.config.data_dir, Duration::from_secs(3600));
    assert_eq!(cleaned(&node).await, 0, "not uploaded");
    uploaded(&node, now_secs());
    let newest = copies(&node, &w.app).pop().unwrap();
    // The first copy, and each pack but the last.
    let packs = files(&node).len();
    assert_eq!(cleaned(&node).await, packs);
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    assert_eq!(copies(&node, &w.app), [newest]);
    let app_dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    let left = std::fs::read_dir(app_dir).unwrap();
    let names = left.map(|f| f.unwrap().file_name().into_string().unwrap());
    let names: Vec<String> = names.filter(|n| n.contains(".snap")).collect();
    assert_eq!(names.len(), 3, "it, its manifest and its proof: {names:?}");
    assert_eq!(read(&node)[0].minute, last);
    assert_eq!(files(&node).len(), 1);
    assert_eq!(cleaned(&node).await, 0);

    // A start after it finds an app without a gap, and what is left builds its state.
    node.forget_pieces();
    w.write(5).await;
    applied_everywhere(&w).await;
    uploading_pass(&node, last + 1).await;
    assert_eq!(status(&w, &node).await.reason, None);
    let (_, rows) = build_as(&node, &w.app, last + 1, true).unwrap();
    assert_eq!(rows, live_rows(&node, &w.app));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_changes_how_long_a_running_node_keeps_uploaded_files() {
    let w = World::new().await;
    let node = w.leader().await;
    // Nine days ago, as `days_go_by` has it.
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    set_quota(&w, &node, "backupKeptDays", 10).await;
    only_what_the_first_copy_holds_goes(&w, &node).await;
    set_quota(&w, &node, "backupKeptDays", 8).await;
    let first = files(&node).pop_first().unwrap();
    not_uploaded(&node, &format!("pieces/{first}"));
    assert!(cleaned(&node).await > 0, "kept for 8 days");
    let left = files(&node);
    assert!(left.len() == 2 && left.contains(&first), "{left:?}");
    assert_eq!(copies(&node, &w.app).len(), 1);
}

/// It catches up while it looks, after the operator set a longer time than it knows.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_that_is_behind_deletes_nothing_by_the_time_it_knew() {
    let w = World::new().await;
    let running = || w.c.nodes.iter().flatten().map(|r| &r.node);
    let leads = |n: &&Arc<Node>| n.system.status().is_leader;
    let root = Arc::clone(running().find(leads).unwrap());
    let node = Arc::clone(running().find(|n| !leads(n)).unwrap());
    hand_lead_among(&w, &node).await;
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    let _compared = node.compare_digests().await;

    let (dir, system) = (
        node.config.data_dir.clone(),
        calimero_node::node::SYSTEM_GROUP,
    );
    calimero_log::testing::hold_apply(&dir, system);
    set_quota(&w, &root, "backupKeptDays", 10).await;
    let cleaning = Arc::clone(&node);
    let cleaning = tokio::spawn(async move { cleaning.clean_up_backups().await.unwrap() });
    tokio::time::sleep(Duration::from_millis(500)).await;
    let known = node.sys(|s| s.fleet.quotas.to_api_json()["backupKeptDays"].clone());
    assert_eq!(known, json!(7), "it is behind");
    calimero_log::testing::release_apply(&dir, system);
    let _gone = cleaning.await.unwrap();
    assert_eq!(copies(&node, &w.app).len(), 2, "kept for 10 days");

    set_quota(&w, &node, "backupKeptDays", 8).await;
    assert!(cleaned(&node).await > 0);
    assert_eq!(copies(&node, &w.app).len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_changes_how_long_a_running_node_keeps_files_brought_back() {
    let w = World::new().await;
    let node = w.leader().await;
    let _had = two_copies(&w, &node, now_secs() / 60 - 9 * DAY - 4).await;
    // The times of files count in seconds.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    testing::clean_up_ahead(&node.config.data_dir, Duration::from_secs(30 * 3_600));
    uploaded(&node, now_secs());
    set_quota(&w, &node, "restoreFilesKeptHours", 31).await;
    assert_eq!(cleaned(&node).await, 0, "here for 30 hours of 31");
    set_quota(&w, &node, "restoreFilesKeptHours", 29).await;
    assert!(cleaned(&node).await > 0, "of 29");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn followers_keep_no_more_of_the_log_once_uploaded_packs_are_deleted() {
    let w = World::new().await;
    let node = w.leader().await;
    let follower = followers(&w, &node).remove(0);
    let last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    assert!(cleaned(&node).await > 0);
    let kept = async || {
        let _compared = node.compare_digests().await;
        let packed = pieces(&node, &w.app).last().unwrap().2;
        (keeps_after(&w, &follower), Some(packed))
    };
    // The uploader forgets what is gone from the directory.
    uploaded(&node, now_secs());
    let (keeps, packed) = kept().await;
    assert_eq!(keeps, packed);

    w.write(5).await;
    applied_everywhere(&w).await;
    uploading_pass(&node, last + 1).await;
    uploaded(&node, now_secs());
    says(&node, |said| said["answeredAt"] = json!(now_secs() - 7_200));
    node.forget_pieces();
    pass(&node, last + 2).await.unwrap();
    let (keeps, packed) = kept().await;
    assert_eq!(keeps, packed, "after a start while the bucket is silent");
}

/// Backups that were brought back are none of the node's own: they change nothing of what it says of
/// its backups and deletes of them, and give back a minute that it deleted.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_was_brought_back_stays_and_gives_a_deleted_minute_back() {
    use crate::builds::{build as ask, given_back, BROUGHT_BACK};

    let w = World::new().await;
    let node = w.leader().await;
    let had = with_two_copies(&w, &node, now_secs() / 60 - 9 * DAY - 4).await;
    let (minute, rows) = &had[1];
    let dir = node.config.backup_dir.as_ref().unwrap();
    let said = json!(status(&w, &node).await);
    let brought = dir.with_file_name("brought");
    copy_missing(dir, &brought.join("r-1/1"));
    std::fs::rename(brought.join("r-1/1/pieces"), brought.join("r-1/pieces")).unwrap();
    let ready = json!({ "id": "r-1", "app": w.app, "minute": minute, "what": "state" });
    std::fs::write(brought.join("r-1/state.json"), ready.to_string()).unwrap();
    std::fs::rename(&brought, dir.join(BROUGHT_BACK)).unwrap();
    let brought = all_files(&dir.join(BROUGHT_BACK));
    assert_eq!(json!(status(&w, &node).await), said);

    uploaded(&node, now_secs());
    // The first copy, and each pack but the last.
    let packs = files(&node).len();
    assert_eq!(cleaned(&node).await, packs);
    assert_eq!(cleaned(&node).await, 0);
    assert!(all_files(&dir.join(BROUGHT_BACK)) == brought);

    let ops = ops_of(&w, &node).await;
    let mut asked = json!({ "minute": minute });
    let e = ask(&ops, &w.app, asked.clone()).await.unwrap_err();
    assert_eq!(e.code(), Some("MINUTE_NOT_BACKED_UP"), "{e}");
    asked["broughtBack"] = json!("r-1");
    let built = ask(&ops, &w.app, asked).await.unwrap();
    assert_eq!(built["proven"], true, "{built}");
    let path = format!("ops/apps/{}/restore", w.app);
    let body = json!({ "built": built["name"] });
    let _restored = ops_signed(&ops, &path, body).await.unwrap();
    let now = w.leader().await;
    assert!(given_back(&live_rows(&now, &w.app)) == given_back(rows));
    assert!(all_files(&dir.join(BROUGHT_BACK)) == brought);
}

/// Its word counts while its server answered it within the hour, by a clock that was not set.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nothing_goes_while_the_uploader_is_silent_or_after_the_clock_was_set() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    says(&node, |said| said["answeredAt"] = json!(now_secs() - 3_601));
    assert_eq!(cleaned(&node).await, 0, "silent for over an hour");
    uploaded(&node, now_secs());
    says(&node, |said| said["url"] = json!("https://other.test"));
    assert_eq!(cleaned(&node).await, 0, "it sends the files elsewhere");

    uploaded(&node, now_secs());
    let building = node.hold_build(&w.app);
    assert_eq!(cleaned(&node).await, 0, "a look, to compare the clock with");
    drop(building);
    for by in [400, 0] {
        testing::set_clean_up_clock(&node.config.data_dir, by);
        assert_eq!(cleaned(&node).await, 0, "set to {by}");
    }
    let pass = |hours: u64| {
        let more = Duration::from_secs(hours * 3_600);
        testing::clean_up_ahead(&node.config.data_dir, more);
    };
    pass(23);
    assert_eq!(cleaned(&node).await, 0, "for a day no file is old");
    pass(1);
    let set = async || testing::set_clean_up_clock(&node.config.data_dir, 400);
    assert_eq!(cleaned_around(&node, 1, set).await, 0, "set meanwhile");
    pass(24);
    assert!(cleaned(&node).await > 0, "time passed");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_pack_that_only_proves_an_earlier_minute_stays_and_that_minute_is_still_built() {
    let w = World::new().await;
    let node = w.leader().await;
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    let first = now_secs() / 60 - 10;
    write_in(&w, &node, 1, first).await;
    let hide = |on| {
        for url in others(&w, &node) {
            testing::hide_digests(&url, on);
        }
    };
    hide(true);
    write_in(&w, &node, 2, first + 1).await;
    let rows = live_rows(&node, &w.app);
    let entry = node.hosted(&w.app).unwrap().applied();
    hide(false);
    uploading_pass(&node, first + 2).await;
    write_in(&w, &node, 3, first + 3).await;
    let proof = (first + 2, Some(entry));
    assert!(proofs(&node, &w.app).contains(&proof));
    assert!(pieces(&node, &w.app).iter().all(|p| p.0 != first + 2));

    days_go_by(&node).await;
    uploaded(&node, now_secs());
    assert!(cleaned(&node).await > 0, "the pack the copy covers");
    assert!(proofs(&node, &w.app).contains(&proof));
    let (built, got) = build(&node, &w.app, first + 1).unwrap();
    assert!(built.plan.proven && got == rows);
}

/// The clean-up keeps both copies and every entry after the first.
async fn only_what_the_first_copy_holds_goes(w: &World, node: &Node) {
    let had = copies(node, &w.app);
    assert_eq!(had.len(), 2);
    let after = |p: &(u64, u64, u64)| p.1 > had[0].last.index;
    let needed: Vec<_> = pieces(node, &w.app).into_iter().filter(after).collect();
    assert!(cleaned(node).await > 0);
    assert_eq!(copies(node, &w.app), had);
    assert_eq!(pieces(node, &w.app), needed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_full_copy_that_does_not_read_back_replaces_nothing() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    let newest = copies_of(&node, &w.app).pop().unwrap();
    let path = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    let mut bytes = std::fs::read(path.join(&newest)).unwrap();
    let middle = bytes.len() / 2;
    bytes[middle] ^= 1;
    std::fs::write(path.join(&newest), bytes).unwrap();
    uploaded(&node, now_secs());
    only_what_the_first_copy_holds_goes(&w, &node).await;
}

/// As after a crash in the middle of a deletion: its manifest goes last.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_full_copy_that_is_gone_but_for_its_manifest_replaces_nothing() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    let newest = copies_of(&node, &w.app).pop().unwrap();
    let path = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    std::fs::remove_file(path.join(&newest)).unwrap();
    uploaded(&node, now_secs());
    let only_first = only_what_the_first_copy_holds_goes(&w, &node);
    let ended = tokio::time::timeout(EVENTUALLY, only_first).await;
    assert!(ended.is_ok(), "the clean-up does not end");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_full_copy_without_its_proof_replaces_nothing() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    let newest = copies_of(&node, &w.app).pop().unwrap();
    let path = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    std::fs::remove_file(path.join(newest + copy::PROOF_SUFFIX)).unwrap();
    uploaded(&node, now_secs());
    only_what_the_first_copy_holds_goes(&w, &node).await;
}

/// While one is open nothing of the app goes, and after the decision only by a copy proven since.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn after_a_difference_older_files_wait_for_the_decision_and_a_new_proof() {
    let w = World::new().await;
    let node = w.leader().await;
    let last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    differ(&w, &node, 1, 0).await;
    assert_eq!(cleaned(&node).await, 0, "it is open");
    decide(&w, &node).await;
    assert_eq!(cleaned(&node).await, 0, "each copy was proven before that");

    write_in(&w, &node, 5, last + 8 * DAY).await;
    let all = copies(&node, &w.app);
    assert_eq!(all.len(), 3);
    days_go_by(&node).await;
    uploaded(&node, now_secs());
    assert!(cleaned(&node).await > 0);
    assert_eq!(copies(&node, &w.app), all[2..]);
}

/// The copy of an app that wrote nothing since is proven again.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_quiet_apps_copy_replaces_older_files_once_proven_since_the_decision() {
    let w = World::new().await;
    let node = w.leader().await;
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    let now = now_secs() / 60;
    for (value, minute) in [(1, now - 9 * DAY), (2, now - 9 * DAY + 10), (3, now - 3)] {
        write_in(&w, &node, value, minute).await;
    }
    assert_eq!(copies(&node, &w.app).len(), 2);
    differ(&w, &node, 1, 0).await;
    decide(&w, &node).await;
    days_go_by(&node).await;
    uploaded(&node, now_secs());
    assert_eq!(cleaned(&node).await, 0, "nobody proved it since");
    uploading_pass(&node, now - 2).await;
    uploaded(&node, now_secs());
    let gone = cleaned_around(&node, 0, async || {
        differ(&w, &node, 2, 1).await;
        decide(&w, &node).await;
    })
    .await;
    assert_eq!(gone, 0, "it was proven before the second decision");
    uploading_pass(&node, now - 1).await;
    days_go_by(&node).await;
    uploaded(&node, now_secs());
    assert!(cleaned(&node).await > 0);
    assert_eq!(copies(&node, &w.app).len(), 1);
}

/// The replicas agreed at the first comparison of the term. That says nothing of now.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_voter_is_compared_again_just_before_a_deletion() {
    let w = World::on_nodes(4).await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    let voters = node.sys(|s| s.apps.records[&w.app].replicas.clone());
    let nodes = || w.c.nodes.iter().flatten().map(|r| &r.node);
    let is_voter = |n: &&Arc<Node>| voters.contains(&n.config.node_id);
    let silent = nodes().find(|n| is_voter(n) && !Arc::ptr_eq(n, &node));
    let silent = Arc::clone(silent.unwrap());
    let (id, url) = (silent.config.node_id, &silent.config.public_url);

    let gone = cleaned_around(&node, 0, async || testing::hide_digests(url, true)).await;
    assert_eq!(gone, 0, "one voter tells nothing");
    let ops = ops_of(&w, &node).await;
    let shown = wire(ops.ops().differences().await.unwrap());
    let waits = &shown["notCompared"][0];
    let lacks = json!([{ "node": id, "why": "noDigests" }]);
    assert_eq!((&waits["app"], &waits["missing"]), (&json!(w.app), &lacks));

    let gone = cleaned_around(&node, 0, async || {
        testing::hide_digests(url, false);
        testing::tell_digests_of_another_kind(url, true);
    })
    .await;
    assert_eq!(gone, 0, "one tells digests of another kind");
    testing::tell_digests_of_another_kind(url, false);

    let spare = nodes().find(|n| !is_voter(n)).unwrap();
    let spare = spare.config.node_id;
    let to: Vec<u64> = (voters.iter().copied().filter(|v| *v != id))
        .chain([spare])
        .collect();
    let path = format!("ops/apps/{}/replicas", w.app);
    let to_spare = async || ops_signed(&ops, &path, json!({ "replicas": to })).await;
    node.stop_move_at(Some("joining"), true);
    let _cut = to_spare().await.unwrap_err();
    node.stop_move_at(None, false);
    assert!(node.begin_move(&w.app).is_some(), "no request holds it");
    assert_eq!(cleaned(&node).await, 0, "a move of it was cut short");
    let _moved = to_spare().await.unwrap();

    // Once a node is no voter it holds nothing up.
    testing::hide_digests(url, true);
    until(EVENTUALLY, "the move ended", || {
        let moved = |r: &AppRecord| !r.replicas.contains(&id) && r.moving.is_none();
        node.sys(|s| moved(&s.apps.records[&w.app])) && !silent.holds_app_group(group(&w, &node))
    })
    .await;
    hand_lead_among(&w, &node).await;
    applied_everywhere(&w).await;

    let other = nodes().find(|n| n.config.node_id == spare).unwrap();
    let differs = async || testing::tell_other_digests(&other.config.public_url, true);
    assert_eq!(
        cleaned_around(&node, 0, differs).await,
        0,
        "one has another state"
    );
    testing::tell_other_digests(&other.config.public_url, false);
    testing::hide_digests(url, false);
}

fn group(w: &World, node: &Node) -> u64 {
    node.sys(|s| s.apps.records[&w.app].group)
}

/// `to` takes the app's lead from whichever replica has it.
async fn hand_lead_among(w: &World, to: &Node) {
    hand_lead_of(w, &w.app, to).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn nothing_of_an_app_goes_while_it_is_moved_restored_or_built() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    let moving = node.begin_move(&w.app).unwrap();
    assert_eq!(cleaned(&node).await, 0);
    drop(moving);
    let building = node.hold_build(&w.app);
    assert_eq!(cleaned(&node).await, 0);
    drop(building);
    let every = |age| testing::orphaned_after(&node.config.data_dir, age);
    every(Duration::from_secs(3_600));
    assert_eq!(cleaned(&node).await, 0, "not before ten minutes");
    every(Duration::ZERO);

    let first = format!("pieces/{}", files(&node).first().unwrap());
    let base = format!("{}/{}", w.app, copies_of(&node, &w.app)[1]);
    says(&node, |said| {
        let done = said["done"].as_object_mut().unwrap();
        done.retain(|path, _| *path == first || path.starts_with(&base));
    });
    let gone = cleaned_around(&node, 0, async || uploaded(&node, now_secs())).await;
    assert_eq!(gone, 1, "both looks let go of the first pack alone");
    assert!(cleaned(&node).await > 0);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn what_changes_between_the_two_looks_of_a_clean_up_keeps_an_apps_files() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    let (had, packs) = (copies(&node, &w.app), pieces(&node, &w.app));

    let gone = cleaned_around(&node, 0, async || {
        says(&node, |said| said["answeredAt"] = json!(now_secs() - 3_601));
    })
    .await;
    assert_eq!(gone, 0, "the uploader is silent");
    uploaded(&node, now_secs());

    let mut nodes = w.c.nodes.iter().flatten();
    let other = nodes.find(|r| !Arc::ptr_eq(&r.node, &node)).unwrap();
    for step in [0, 1] {
        let leads = async || hand_lead_among(&w, &other.node).await;
        let gone = cleaned_around(&node, step, leads).await;
        assert_eq!(gone, 0, "another node leads");
        let dir = &node.config.data_dir;
        testing::hold_clean_ups(dir, 0, true);
        let gone = tokio::time::timeout(EVENTUALLY, cleaned(&node)).await;
        assert_eq!(gone.ok(), Some(0), "it still does, so nothing is looked at");
        testing::hold_clean_ups(dir, 0, false);
        hand_lead_among(&w, &node).await;
    }

    let gone = cleaned_around(&node, 1, async || differ(&w, &node, 1, 0).await).await;
    assert_eq!(gone, 0, "the replicas differ");
    assert_eq!(copies(&node, &w.app), had);
    assert_eq!(pieces(&node, &w.app), packs);
}

/// Restores the app on every node to the whole state `node` has of it.
async fn restored(w: &World, node: &Arc<Node>, state: &str) {
    let before = group(w, node);
    let mut nodes = w.c.nodes.iter().flatten();
    let at = nodes.position(|r| Arc::ptr_eq(&r.node, node)).unwrap();
    let body = json!({ "backup": state });
    let _done = (crate::restore::restore(&w.c, at, &w.app, body).await).unwrap();
    until(EVENTUALLY, "the restore ended", || {
        let ended = |r: &AppRecord| r.group != before && r.restore.is_none();
        node.sys(|s| ended(&s.apps.records[&w.app]))
    })
    .await;
}

/// The node still holds the group the app ran on, so nothing else speaks against its copies.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_restore_that_ends_between_the_two_looks_of_a_clean_up_keeps_an_apps_files() {
    let w = World::new().await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    let _states = node.backup_everything().await.unwrap();
    let state = snapshot(&node, &w.app);
    uploaded(&node, now_secs());
    let (had, packs) = (copies(&node, &w.app), files(&node));
    let before = group(&w, &node);
    testing::keep_app_groups(&node.config.data_dir, true);
    let gone = cleaned_around(&node, 0, async || restored(&w, &node, &state).await).await;
    assert!(node.holds_app_group(before));
    assert_eq!(gone, 0);
    let left = copies(&node, &w.app);
    assert!(had.iter().all(|copy| left.contains(copy)));
    assert!(packs.is_subset(&files(&node)));
    testing::keep_app_groups(&node.config.data_dir, false);
}

/// A restore gave the app a new group before the operator decided on a difference in the old one.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn files_of_a_group_the_app_left_stay_while_its_difference_is_open() {
    let w = World::new().await;
    let node = w.leader().await;
    let last = with_older_files(&w, &node).await;
    let _states = node.backup_everything().await.unwrap();
    let state = snapshot(&node, &w.app);
    differ(&w, &node, 1, 0).await;
    restored(&w, &node, &state).await;
    hand_lead_among(&w, &node).await;
    applied_everywhere(&w).await;
    let _copies = with_two_copies(&w, &node, last + 10).await;
    uploaded(&node, now_secs());
    assert_eq!(cleaned(&node).await, 0, "the old group's is open");
    decide(&w, &node).await;
    let all = copies(&node, &w.app).len();
    write_in(&w, &node, 5, last + 17 * DAY).await;
    assert_eq!(copies(&node, &w.app).len(), all + 1);
    // One of the others was just proven again.
    days_go_by(&node).await;
    uploaded(&node, now_secs());
    assert!(cleaned(&node).await > 0);
    assert_eq!(copies(&node, &w.app).len(), 1);
}

/// The bytes of a deleted file stay for as long as a full copy lists them.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_files_bytes_go_once_no_full_copy_left_lists_them() {
    let (w, node) = with_a_file().await;
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    let segments = || {
        let dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
        let all = std::fs::read_dir(dir.join("segments")).unwrap();
        let names = all.map(|f| f.unwrap().file_name().into_string().unwrap());
        names.filter(|n| !n.starts_with('.')).count()
    };
    let now = now_secs() / 60;
    let first = now - 9 * DAY - 3;
    answered(&node, first * 60);
    pass_and_copies(&node, first).await;
    assert_eq!((copies(&node, &w.app).len(), segments()), (1, 1));
    delete_file(&w).await;
    uploading_pass(&node, first + 10).await;
    answered(&node, (now - 5) * 60);
    pass_and_copies(&node, now - 5).await;
    assert_eq!((copies(&node, &w.app).len(), segments()), (2, 2));

    // Minutes of the last week need them, though the newest copy does not.
    uploaded(&node, now_secs());
    assert_eq!(cleaned(&node).await, 0);
    pass(&node, now - 4).await.unwrap();
    assert_eq!((copies(&node, &w.app).len(), segments()), (2, 2));

    days_go_by(&node).await;
    uploaded(&node, 1);
    let had = pieces(&node, &w.app);
    let _without_entries = cleaned(&node).await;
    // The bytes that the copies list are not uploaded.
    assert_eq!(copies(&node, &w.app).len(), 2);
    assert_eq!(pieces(&node, &w.app), had);
    uploaded(&node, now_secs());
    not_uploaded(&node, &format!("{}/{}", w.app, copies_of(&node, &w.app)[0]));
    let _packs = cleaned(&node).await;
    assert_eq!(copies(&node, &w.app).len(), 2);
    pass(&node, now - 3).await.unwrap();
    assert_eq!(segments(), 2, "the first copy still lists it");
    uploaded(&node, now_secs());
    let dir = node.config.backup_dir.as_ref().unwrap().join(&w.app);
    let unread = dir.join(copies_of(&node, &w.app)[0].replacen('0', "1", 1));
    std::fs::write(&unread, "x").unwrap();
    days_go_by(&node).await;
    assert!(cleaned(&node).await > 0);
    assert_eq!(copies(&node, &w.app).len(), 1);
    pass(&node, now - 2).await.unwrap();
    assert_eq!(segments(), 2, "a file that does not read may list it");
    std::fs::remove_file(unread).unwrap();
    // A look in which a voter does not answer in time keeps them.
    eventually(EVENTUALLY, "they are gone", || async {
        let _none = cleaned(&node).await;
        pass(&node, now - 1).await.unwrap();
        (segments() == 1).then_some(()).ok_or("not yet")
    })
    .await;
    // The copy left still has all it lists.
    let last = read(&node).pop().unwrap().minute;
    let (built, _) = build_as(&node, &w.app, last, true).unwrap();
    assert_eq!(built.plan.minute, last);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_copy_of_a_group_the_node_left_replaces_nothing() {
    let w = World::on_nodes(4).await;
    let node = w.leader().await;
    let _last = with_older_files(&w, &node).await;
    let left = group(&w, &node);
    let others = w.c.nodes.iter().flatten().map(|r| r.node.config.node_id);
    let others: Vec<u64> = others.filter(|id| *id != node.config.node_id).collect();
    let path = format!("ops/apps/{}/replicas", w.app);
    let ops = ops_of(&w, &node).await;
    let _moved = ops_signed(&ops, &path, json!({ "replicas": others }))
        .await
        .unwrap();
    until(EVENTUALLY, "the node holds the group no more", || {
        !node.holds_app_group(left)
    })
    .await;
    uploaded(&node, now_secs());
    assert_eq!(cleaned(&node).await, 0);
    assert_eq!(copies(&node, &w.app).len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_look_without_root_asks_it_once_and_not_for_each_app() {
    let w = World::new().await;
    let node = w.leader().await;
    for _ in 0..2 {
        let _app = another_app(&w, &node).await;
    }
    let _last = with_older_files(&w, &node).await;
    uploaded(&node, now_secs());
    let _compared = node.compare_digests().await;
    let failures = || async {
        let ops = ops_of(&w, &node).await;
        let text = ops.ops().metrics().await.unwrap();
        let name = "calimero_catch_up_failures_total{family=\"root\"} ";
        let mut found = text.lines().filter_map(|l| l.strip_prefix(name));
        // Not there before the first.
        found.next().map_or(0, |n| n.parse::<u64>().unwrap())
    };
    let before = failures().await;
    node.set_system_outage(true);
    let gone = node.clean_up_backups().await.unwrap();
    node.set_system_outage(false);
    let failed = failures().await - before;
    assert!(
        (1..3).contains(&failed),
        "{failed} failed rounds for 3 apps"
    );
    assert_eq!(gone, 0);
    let _in_no_pack = another_app(&w, &node).await;
    assert!(cleaned(&node).await > 0);
    let waits = node.apps_not_compared();
    assert_eq!(waits, [], "of the others it asked nothing again");
}

/// Copies the files of `from` that `to` lacks, those of the apps' directories and of the packs.
fn copy_missing(from: &Path, to: &Path) {
    for of in std::fs::read_dir(from).unwrap().map(Result::unwrap) {
        let there = to.join(of.file_name());
        std::fs::create_dir_all(&there).unwrap();
        for file in std::fs::read_dir(of.path()).unwrap().map(Result::unwrap) {
            let path = there.join(file.file_name());
            if file.file_type().unwrap().is_file() && !path.exists() {
                let _bytes = std::fs::copy(file.path(), path).unwrap();
            }
        }
    }
}

/// The app is led by one node after the other, and each uploads its files and deletes what it may.
/// What the nodes have left and what was uploaded together still give every minute back.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_minute_is_restored_from_what_all_nodes_left_and_what_was_uploaded() {
    let w = World::new().await;
    let bucket = tempfile::tempdir().unwrap();
    let dir = |node: &Node| node.config.backup_dir.clone().unwrap();
    let nodes = || w.c.nodes.iter().flatten().map(|r| &r.node);
    let mut node = w.leader().await;
    let mut had = Vec::new();
    let first_led = Arc::clone(&node);
    let others = nodes().filter(|n| !Arc::ptr_eq(n, &first_led));
    for (n, next) in [&first_led].into_iter().chain(others).enumerate() {
        if n > 0 {
            hand_lead_among(&w, next).await;
            node = Arc::clone(next);
        }
        let first = now_secs() / 60 - (40 - 10 * n as u64) * DAY;
        had.extend(with_two_copies(&w, &node, first).await);
        // The last state is proven by the row of the next pack.
        uploading_pass(&node, first + 9 * DAY + 3).await;
        copy_missing(&dir(&node), bucket.path());
        uploaded(&node, now_secs());
        assert!(cleaned(&node).await > 0);
        let (built, rows) = build(&node, &w.app, first + 9 * DAY + 2).unwrap();
        assert!(
            built.plan.proven && rows == had.last().unwrap().1,
            "from its own files"
        );
    }
    // The last leader's copy covers all that the others have.
    for former in nodes().filter(|n| !Arc::ptr_eq(n, &node)) {
        days_go_by(former).await;
        uploaded(former, now_secs());
        assert!(cleaned(former).await > 0);
        assert_eq!(copies(former, &w.app), []);
        assert_eq!(pieces(former, &w.app), []);
    }
    let own = build(&node, &w.app, had[0].0);
    assert!(own.is_err(), "the node has nothing of the first minute");
    // The node counts the times of its files in seconds.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    for other in nodes() {
        copy_missing(&dir(other), &dir(&node));
    }
    copy_missing(bucket.path(), &dir(&node));
    for (minute, rows) in &had {
        let (built, got) = build(&node, &w.app, *minute).unwrap();
        assert_eq!((built.plan.minute, built.plan.proven), (*minute, true));
        assert!(got == *rows, "minute {minute}");
    }
    // What was brought back stays for the restore, though the program has it.
    uploaded(&node, now_secs());
    let brought = files(&node);
    assert_eq!(cleaned(&node).await, 0);
    assert_eq!(files(&node), brought);

    let ops = ops_of(&w, &node).await;
    let (minute, rows) = &had[1];
    let built = wire(
        ops.ops()
            .build(&w.app, *minute, None, None, None)
            .await
            .unwrap(),
    );
    assert_eq!(built["proven"], json!(true), "{built}");
    let body = json!({ "built": built["name"] });
    let path = format!("ops/apps/{}/restore", w.app);
    let _restored = ops_signed(&ops, &path, body).await.unwrap();
    let given = crate::builds::given_back;
    let now = w.leader().await;
    assert!(
        given(&live_rows(&now, &w.app)) == given(rows),
        "not as it was"
    );
    w.write(1).await;
}

/// How long the bucket keeps a file that a node deleted: 45 days from its last upload, of which the
/// node goes by one of the last 9 days.
const KEPT_AFTER_DELETION: u64 = (45 - 9) * DAY;
/// Every minute up to this long ago can be restored.
const RESTORABLE: u64 = 35 * DAY;

/// Each node leads an app for a while, and all delete what they may at once. The bucket lets go of each
/// file as early as it can.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn each_minute_of_the_last_35_days_is_restored_after_the_nodes_and_the_bucket_deleted_files()
{
    let w = World::new().await;
    let nodes = || w.c.nodes.iter().flatten().map(|r| &r.node);
    let dir = |node: &Node| node.config.backup_dir.clone().unwrap();
    for node in nodes() {
        testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
        std::fs::create_dir_all(dir(node)).unwrap();
    }
    let bucket = tempfile::tempdir().unwrap();
    // By day the leader, and whether it writes a full copy: a week after its first pack since the last.
    let writes = [
        (0, 0, true),
        (17, 1, true),
        (23, 1, false),
        (26, 1, false),
        // The oldest minute to be restored. It needs the copy of 12 days before.
        (29, 1, false),
        (30, 1, true),
        (31, 1, false),
        (38, 1, true),
        (46, 2, true),
    ];
    let first = now_secs() / 60;
    let today = first + 29 * DAY + RESTORABLE;
    let (mut had, mut deleted, mut day_before) = (Vec::new(), BTreeMap::new(), 0);
    // The pack of day 31 never gets away.
    let mut stuck = None;
    for (value, (day, leader, copied)) in (1..).zip(writes) {
        let leader = nodes().nth(leader).unwrap();
        hand_lead_among(&w, leader).await;
        let minute = first + day * DAY;
        let before = (files(leader), copies(leader, &w.app).len());
        write_in(&w, leader, value, minute).await;
        had.push((minute, live_rows(leader, &w.app)));
        assert_eq!(copies(leader, &w.app).len() > before.1, copied, "day {day}");
        if day == 31 {
            let pack = files(leader).difference(&before.0).next().unwrap().clone();
            stuck = Some((leader, format!("pieces/{pack}")));
        }
        // Its row proves the state.
        uploading_pass(leader, minute + 1).await;
        // Only a file of an earlier second is older than the days that go by.
        let written = now_secs();
        until(EVENTUALLY, "the next second", || now_secs() > written).await;
        for node in nodes() {
            let days = Duration::from_secs((day - day_before) * 86_400);
            testing::clean_up_ahead(&node.config.data_dir, days);
            copy_missing(&dir(node), bucket.path());
            uploaded(node, now_secs());
            if let Some((_, path)) = stuck.as_ref().filter(|(of, _)| Arc::ptr_eq(of, node)) {
                assert!(dir(node).join(path).exists(), "nobody has it any more");
                std::fs::remove_file(bucket.path().join(path)).unwrap();
                not_uploaded(node, path);
            }
        }
        for node in nodes() {
            let there = paths_in(&dir(node));
            let _files = cleaned(node).await;
            let left = paths_in(&dir(node));
            deleted.extend(there.difference(&left).map(|path| (path.clone(), minute)));
        }
        day_before = day;
    }
    let expired = deleted
        .iter()
        .filter(|(_, at)| **at + KEPT_AFTER_DELETION <= today);
    for (path, _) in expired {
        std::fs::remove_file(bucket.path().join(path)).unwrap();
    }

    let node = nodes().nth(2).unwrap();
    let (past, promised) = had.split_at(4);
    for other in nodes() {
        copy_missing(&dir(other), &dir(node));
    }
    let on_nodes = |minute: u64| build(node, &w.app, minute).is_ok();
    assert!(!on_nodes(promised[0].0), "no node deleted its files");
    copy_missing(bucket.path(), &dir(node));
    for (minute, rows) in promised {
        let ago = (today - minute) / DAY;
        let built = build(node, &w.app, *minute);
        let (built, got) = built.unwrap_or_else(|e| panic!("{ago} days ago: {}", e.code()));
        assert_eq!((built.plan.minute, built.plan.proven), (*minute, true));
        assert!(got == *rows, "{ago} days ago");
    }
    assert!(!on_nodes(past[0].0), "the bucket deleted nothing");
}

/// Right after a full copy is uploaded, from the node's own directory. The app is quiet between its
/// writes, and the node names it every ten minutes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_builds_each_minute_of_the_last_week_alone_unless_its_disk_is_short() {
    let w = World::new().await;
    let node = w.leader().await;
    let dir = node.config.backup_dir.clone().unwrap();
    testing::orphaned_after(&node.config.data_dir, Duration::ZERO);
    // So that each write comes at the same time between two rows of the quiet app.
    let today = (now_secs() / 60 + 2 * DAY) / 10 * 10 + 5;
    let mut had = Vec::new();
    for (value, ago) in (1..).zip([16 * DAY, 15 * DAY, 8 * DAY, 7 * DAY + 20, 3 * DAY, DAY, 2]) {
        let minute = today - ago;
        write_in(&w, &node, value, minute).await;
        let rows = live_rows(&node, &w.app);
        for later in [1, 6, 16, 26].into_iter().filter(|later| *later < ago) {
            uploading_pass(&node, minute + later).await;
        }
        had.push((minute, rows));
    }
    let count = copies(&node, &w.app).len();
    assert_eq!(count, 3, "of 16 and 8 days ago, and of just now");
    // Two days for files that came just now, which is what `today` says.
    tokio::time::sleep(Duration::from_millis(1_100)).await;
    testing::clean_up_ahead(&node.config.data_dir, Duration::from_secs(2 * 86_400));
    uploaded(&node, now_secs());

    assert!(cleaned(&node).await > 0);
    assert_eq!(copies(&node, &w.app).len(), 2);
    let builds = |minute: u64, rows: &Rows| {
        let built = build(&node, &w.app, minute);
        let ago = today - minute;
        let (built, got) = built.unwrap_or_else(|e| panic!("{ago} minutes ago: {}", e.code()));
        assert_eq!((built.plan.minute, built.plan.proven), (minute, true));
        assert!(got == *rows, "{ago} minutes ago");
    };
    // The week begins between two rows.
    builds(today - 7 * DAY, &had[3].1);
    for (minute, rows) in &had[4..6] {
        for later in [0, 1, 3, 12, 26] {
            builds(minute + later, rows);
        }
    }
    builds(had[6].0, &had[6].1);
    assert!(
        build(&node, &w.app, had[0].0).is_err(),
        "it deleted nothing"
    );

    testing::disk_free(&dir, 20);
    assert_eq!(cleaned(&node).await, 0);
    testing::disk_free(&dir, 19);
    assert!(cleaned(&node).await > 0);
    assert_eq!(copies(&node, &w.app).len(), 1);
    assert!(build(&node, &w.app, had[5].0).is_err());
    builds(had[6].0, &had[6].1);
}

/// Every file of a backup directory, by its path there.
fn paths_in(dir: &Path) -> BTreeSet<String> {
    let dirs = std::fs::read_dir(dir).unwrap().map(Result::unwrap);
    let files = dirs.flat_map(|of| {
        let files = std::fs::read_dir(of.path()).unwrap().map(Result::unwrap);
        files.map(move |f| [of.file_name(), f.file_name()].map(|n| n.into_string().unwrap()))
    });
    files.map(|names| names.join("/")).collect()
}
