use super::*;
use crate::system::Quotas;

const NOW: u64 = 2_000_000_000;
const KEPT_SECS: u64 = 7 * 86_400;
const HOUR: u64 = 3_600;

fn log_of(app: &str, group: u64, founding: &str) -> History {
    History {
        app: app.to_owned(),
        group,
        founding: founding.to_owned(),
    }
}

/// A log of `app` in the present founding.
fn log(app: &str, group: u64) -> Arc<History> {
    log_of(app, group, "f").into()
}

/// Uploaded, and here for `hours` longer than the node keeps all.
fn file(name: &str, hours: u64) -> File {
    let written = NOW - KEPT_SECS - hours * HOUR;
    File {
        name: name.to_owned(),
        uploaded: true,
        arrived: written,
        written,
    }
}

fn proven(index: u64) -> Option<Proven> {
    decided(index, None)
}

/// A proof of entry `index` that counts after the decision of `decided_at`.
fn decided(index: u64, decided_at: Option<u64>) -> Option<Proven> {
    Some(Proven { index, decided_at })
}

fn doubt(from: u64, decided_at: Option<u64>, open: bool) -> Option<Doubt> {
    Some(Doubt {
        from,
        decided_at,
        open,
    })
}

/// A whole and proven copy of group 3.
fn copy(name: &str, app: &str, index: u64, hours: u64) -> FullCopy {
    FullCopy {
        file: file(name, hours),
        of: log(app, 3),
        index,
        at: NOW - KEPT_SECS - hours * HOUR,
        whole: true,
        proof: proven(index),
    }
}

/// A row of group 3 with entries.
fn row(app: &str, index: u64) -> Row {
    Row {
        of: log(app, 3),
        index,
        has_entries: true,
        confirmed_at: None,
        proof: None,
        doubt: None,
    }
}

/// One that only says where the log stood.
fn still(app: &str, index: u64) -> Row {
    Row {
        has_entries: false,
        ..row(app, index)
    }
}

fn pack(name: &str, hours: u64, rows: Vec<Row>) -> Pack {
    Pack {
        file: file(name, hours),
        minute: (NOW - KEPT_SECS - hours * HOUR) / 60,
        rows: rows.into(),
    }
}

fn listing(apps: &[&str]) -> Listing {
    let app = |name: &&str| {
        let app = App {
            keeper: Keeper::This,
            group: 3,
            held: false,
            doubts: Vec::new(),
        };
        ((*name).to_owned(), app)
    };
    Listing {
        now: NOW,
        limits: Quotas::default().backup_limits(),
        disk_is_short: false,
        built: None,
        founding: "f".to_owned(),
        apps: apps.iter().map(app).collect(),
        copies: Vec::new(),
        states: Vec::new(),
        packs: Vec::new(),
    }
}

/// A chain of app `a`, a newer copy, and what came after it.
fn replaced() -> Listing {
    let mut l = listing(&["a"]);
    l.copies = vec![copy("old", "a", 10, 200), copy("base", "a", 20, 30)];
    l.packs = vec![
        pack("p20", 31, vec![row("a", 20)]),
        pack("p21", 29, vec![row("a", 21)]),
        pack("p22", 28, vec![row("a", 22)]),
    ];
    l.states = vec![State {
        file: file("s15", 300),
        app: "a".to_owned(),
        group: 3,
        index: 15,
    }];
    l
}

const REPLACED: [&str; 3] = ["old", "p20", "s15"];

impl Listing {
    fn goes(&self) -> Vec<&str> {
        self.may_go().into_iter().collect()
    }

    fn app(&mut self, name: &str) -> &mut App {
        self.apps.get_mut(name).unwrap()
    }

    /// The only row of pack `n`.
    fn row(&mut self, n: usize) -> &mut Row {
        &mut Arc::make_mut(&mut self.packs[n].rows)[0]
    }

    fn with_app(mut self, name: &str) -> Self {
        self.apps.extend(listing(&[name]).apps);
        self
    }
}

impl Pack {
    fn add(&mut self, row: Row) {
        self.rows = self.rows.iter().cloned().chain([row]).collect();
    }
}

/// `change` alone keeps every file of [`replaced`].
fn keeps_all(what: &str, change: impl FnOnce(&mut Listing)) {
    let mut l = replaced();
    change(&mut l);
    assert_eq!(l.goes(), [""; 0], "{what}");
}

#[test]
fn what_a_newer_good_copy_covers_goes_and_all_after_it_stays() {
    assert_eq!(replaced().goes(), REPLACED);
}

#[test]
fn only_a_whole_proven_and_uploaded_copy_of_the_present_log_lets_others_go() {
    keeps_all("not whole", |l| l.copies[1].whole = false);
    keeps_all("not proven", |l| l.copies[1].proof = None);
    keeps_all("not uploaded", |l| l.copies[1].file.uploaded = false);
    keeps_all("the app is in a later group", |l| l.app("a").group = 4);
    keeps_all("of another founding", |l| {
        l.copies[1].of = log_of("a", 3, "g").into();
    });
    keeps_all("another node leads the app, or it is deleted", |l| {
        l.apps.clear();
    });
}

#[test]
fn an_app_that_differs_or_is_restored_moved_or_built_keeps_everything() {
    keeps_all("held", |l| l.app("a").held = true);
}

/// No copy of it is proven for as long as that lasts: these are the last good ones there are.
#[test]
fn a_held_app_keeps_its_files_however_old_and_holds_no_others_packs_back() {
    let year = 365 * 24;
    let mut l = replaced().with_app("b");
    l.copies.push(copy("b9", "b", 9, 1));
    let files =
        (l.copies.iter_mut().map(|c| &mut c.file)).chain(l.packs.iter_mut().map(|p| &mut p.file));
    files.for_each(|f| f.arrived -= year * HOUR);
    l.packs[1].add(row("b", 8));
    l.packs.push(pack("b8", year, vec![row("b", 8)]));
    l.packs.push(pack("now", 0, vec![still("b", 9)]));
    l.app("a").held = true;
    assert_eq!(l.goes(), ["b8"]);
}

/// A copy counts by the proof the reader would take, and not by its file alone.
#[test]
fn a_copy_whose_proof_a_difference_voids_replaces_nothing() {
    let known =
        |doubt| move |l: &mut Listing| l.app("a").doubts = vec![(log_of("a", 3, "f"), doubt)];
    keeps_all("root knows of an open one", known(doubt(20, None, true)));
    keeps_all("decided after the proof", known(doubt(20, Some(9), false)));
    keeps_all("only a pack says so", |l| {
        l.row(2).doubt = doubt(1, None, true);
    });
    keeps_all("open in the group before", |l| {
        l.app("a").doubts = vec![(log_of("a", 2, "f"), doubt(900, None, true))];
    });
    keeps_all("no pack names its log", |l| {
        l.packs.clear();
    });

    let mut l = replaced();
    known(doubt(21, None, true))(&mut l);
    assert_eq!(l.goes(), REPLACED, "from after the copy on");
    known(doubt(20, Some(9), false))(&mut l);
    l.copies[1].proof = decided(20, Some(9));
    assert_eq!(l.goes(), REPLACED, "proven again since");
    known(doubt(20, Some(10), false))(&mut l);
    assert_eq!(l.goes(), [""; 0], "decided once more");
}

#[test]
fn a_file_goes_only_once_it_is_uploaded_itself() {
    let mut l = replaced();
    l.copies[0].file.uploaded = false;
    assert_eq!(l.goes(), ["p20", "s15"]);
    l.packs[0].file.uploaded = false;
    assert_eq!(l.goes(), ["s15"]);
    l.states[0].file.uploaded = false;
    assert_eq!(l.goes(), [""; 0]);
}

#[test]
fn files_of_another_founding_stay() {
    let mut l = replaced();
    l.copies[0].of = log_of("a", 3, "g").into();
    l.row(0).of = log_of("a", 3, "g").into();
    assert_eq!(l.goes(), ["s15"]);
}

#[test]
fn an_unproven_copy_stays_until_a_later_one_is_good() {
    let mut l = replaced();
    for (name, index) in [("u30", 30), ("u40", 40)] {
        l.copies.push(copy(name, "a", index, 2));
        l.copies.last_mut().unwrap().proof = None;
    }
    assert_eq!(l.goes(), REPLACED);
    l.copies[3].proof = proven(40);
    assert_eq!(l.goes(), ["base", "old", "p20", "p21", "s15", "u30"]);
}

#[test]
fn of_two_copies_of_one_state_one_stays() {
    let mut l = replaced();
    l.copies = vec![copy("x", "a", 20, 40), copy("y", "a", 20, 30)];
    assert_eq!(l.goes(), ["p20", "s15", "x"]);
}

#[test]
fn an_earlier_groups_files_go_by_the_present_ones_copy_and_a_later_ones_stay() {
    let mut l = replaced();
    (l.copies[0].of, l.copies[0].index) = (log("a", 2), 90);
    (l.row(0).of, l.row(0).index) = (log("a", 2), 95);
    l.states[0].group = 4;
    assert_eq!(l.goes(), ["old", "p20"]);
}

#[test]
fn a_file_brought_back_for_a_restore_stays_for_a_day() {
    let mut l = replaced();
    l.copies[0].file.arrived = NOW - 23 * HOUR;
    l.packs[0].file.arrived = NOW - 23 * HOUR;
    // Also when a new copy comes after it.
    l.copies[1].file = file("base", 1);
    assert_eq!(l.goes(), ["s15"]);
    l.now += HOUR;
    assert_eq!(l.goes(), REPLACED);
    l.now = 0;
    assert_eq!(l.goes(), [""; 0], "the clock was set");
    l.disk_is_short = true;
    assert_eq!(l.goes(), ["s15"], "it still says nothing of these");
    l.copies[0].file.arrived = l.copies[0].file.written + 601;
    assert_eq!(l.goes(), ["s15"]);
    l.copies[0].file.arrived -= 1;
    assert_eq!(l.goes(), ["old", "s15"]);
    l.copies[0].file.arrived = l.copies[0].file.written - 601;
    assert_eq!(l.goes(), ["s15"], "the clock is behind");
}

#[test]
fn a_pack_that_only_says_that_nothing_was_written_stays_for_a_day() {
    // Whether its app has a copy that lets others go or not.
    for app in ["a", "b"] {
        let mut l = replaced().with_app("b");
        l.packs = (1..=3)
            .map(|n| pack(&format!("p{n}"), 4 - n, vec![still(app, 20)]))
            .collect();
        for (pack, hours) in l.packs.iter_mut().zip([3, 2, 1]) {
            pack.file.arrived = NOW - hours * HOUR;
        }
        l.packs.push(pack("p21", 1, vec![row("a", 21)]));
        assert_eq!(l.goes(), ["old", "s15"]);
        l.now += 23 * HOUR;
        let go: &[_] = if app == "a" {
            &["p1", "p2", "p3"]
        } else {
            &["p1", "p2"]
        };
        assert_eq!(l.goes(), [&["old"], go, &["s15"]].concat());
    }
}

/// By the copy that every minute of the week comes after, and not by the newest.
#[test]
fn all_that_was_written_in_the_last_week_stays() {
    let mut l = replaced();
    l.copies.push(copy("new", "a", 22, 0));
    // As when a quiet app's state is copied again.
    l.copies.push(copy("again", "a", 20, 0));
    l.packs.push(pack("quiet", 0, vec![still("a", 20)]));
    l.packs.push(pack("p23", 0, vec![row("a", 23)]));
    for copy in &mut l.copies[2..] {
        copy.file.written = NOW - KEPT_SECS + 1;
    }
    l.packs[3].file.written = NOW - KEPT_SECS + 1;
    assert_eq!(l.goes(), REPLACED);
    // As the app's leader now names that copy to others.
    assert_eq!(l.bases()[0].file.name, "base");
    l.disk_is_short = true;
    assert_eq!(l.bases()[0].file.name, "new");
    let all_but_the_last = ["again", "base", "old", "p20", "p21", "p22", "quiet", "s15"];
    assert_eq!(l.goes(), all_but_the_last);
}

#[test]
fn a_copy_lets_nothing_go_before_it_is_a_week_old() {
    let mut l = replaced();
    l.now -= 30 * HOUR + 1;
    assert_eq!(l.goes(), [""; 0]);
    l.now += 1;
    assert_eq!(l.goes(), REPLACED);
    l.copies[1].file.written = l.now + HOUR;
    assert_eq!(l.goes(), [""; 0], "the clock is behind");
}

#[test]
fn each_file_that_names_an_app_stays_while_it_is_built() {
    let mut l = replaced().with_app("b");
    l.packs
        .insert(0, pack("p19", 32, vec![row("a", 19), still("b", 1)]));
    l.packs.push(pack("p1", 27, vec![still("b", 2)]));
    assert_eq!(l.goes(), ["old", "p19", "p20", "s15"]);
    l.built = Some("b".to_owned());
    assert_eq!(l.goes(), REPLACED);
    l.built = Some("a".to_owned());
    assert_eq!(l.goes(), [""; 0]);
}

#[test]
fn a_pack_waits_for_every_app_with_entries_in_it() {
    let mut l = replaced().with_app("b");
    l.packs[0].add(row("b", 7));
    l.packs[2].add(row("b", 8));
    assert_eq!(l.goes(), ["old", "s15"]);
    l.copies.push(copy("b7", "b", 7, 27));
    assert_eq!(l.goes(), REPLACED);
    assert_eq!(
        l.apps_in(&["p20".to_owned()].into()),
        ["a", "b"].map(str::to_owned).into()
    );
}

#[test]
fn a_quiet_app_holds_back_only_the_pack_with_its_newest_row_and_its_newest_proof() {
    let mut l = replaced().with_app("b");
    let packs = (1..=4).map(|n| {
        let rows = vec![row("a", 10 + n), still("b", 7)];
        pack(&format!("p{n}"), 40 - n, rows)
    });
    l.packs = packs.collect();
    assert_eq!(l.goes(), ["old", "p1", "p2", "p3", "s15"]);
    Arc::make_mut(&mut l.packs[1].rows)[1].proof = proven(7);
    assert_eq!(l.goes(), ["old", "p1", "p3", "s15"]);
    // Also where a copy of its own covers both.
    l.copies.push(copy("b8", "b", 8, 28));
    assert_eq!(l.goes(), ["old", "p1", "p3", "s15"]);
}

/// Where a proof is void, the pack that says it stands for none.
#[test]
fn of_two_packs_that_prove_one_entry_the_one_whose_proof_counts_stays() {
    let mut l = replaced().with_app("b");
    let proofs = [decided(7, Some(9)), decided(7, None), None];
    let packs = (1..).zip(proofs).map(|(n, proof)| {
        let b = Row {
            proof,
            doubt: doubt(1, Some(9), false),
            ..still("b", 7)
        };
        pack(&format!("p{n}"), 40 - n, vec![row("a", 10 + n), b])
    });
    l.packs = packs.collect();
    assert_eq!(l.goes(), ["old", "p2", "s15"]);
}

#[test]
fn what_the_packs_left_say_of_differences_is_what_all_said() {
    let mut l = replaced();
    l.packs = [
        doubt(4, Some(5), false),
        doubt(9, Some(8), false),
        None,
        None,
    ]
    .into_iter()
    .zip(1..)
    .map(|(doubt, n)| {
        pack(
            &format!("p{n}"),
            40 - n,
            vec![Row {
                doubt,
                ..row("a", 10 + n)
            }],
        )
    })
    .collect();
    l.copies[1].proof = decided(20, Some(8));
    assert_eq!(
        l.goes(),
        ["old", "p3", "s15"],
        "the lowest, the latest and the newest"
    );
    l.row(2).doubt = doubt(4, Some(8), false);
    assert_eq!(l.goes(), ["old", "p1", "p2", "s15"], "one says both");
    // Of a group the app left too.
    for n in 0..3 {
        l.row(n).of = log("a", 2);
    }
    assert_eq!(l.goes(), ["old", "p1", "p2", "s15"]);
}

#[test]
fn packs_go_by_their_entries_and_not_by_the_minute_in_their_names() {
    let mut l = replaced();
    l.packs = vec![
        pack("named-late", 40, vec![row("a", 11)]),
        pack("after-base", 90, vec![row("a", 21)]),
        pack("newest", 91, vec![row("a", 22)]),
    ];
    l.packs[0].minute = NOW / 60;
    assert_eq!(l.goes(), ["named-late", "old", "s15"]);
    // Also where the newest entry is one the base covers.
    l.packs = vec![
        pack("named-late", 39, vec![row("a", 11)]),
        pack("newest", 40, vec![row("a", 12)]),
    ];
    assert_eq!(l.goes(), ["named-late", "old", "s15"]);
    // Of two that end alike, the one that knows of the later time.
    let known = |confirmed_at| Row {
        confirmed_at,
        ..row("a", 12)
    };
    l.packs = vec![
        pack("sooner", 39, vec![known(Some(8))]),
        pack("later", 40, vec![known(Some(9))]),
        pack("not-known", 38, vec![known(None)]),
    ];
    assert_eq!(l.goes(), ["not-known", "old", "s15", "sooner"]);
}

#[test]
fn the_first_proof_after_a_minute_that_can_still_be_built_stays() {
    let mut l = replaced().with_app("b");
    l.copies.push(copy("b7", "b", 7, 36));
    let with = |proof, row| Row { proof, ..row };
    // Entry 8 is proven only by later packs, which hold no entry of the app.
    let rows = [
        row("b", 8),
        with(proven(8), still("b", 8)),
        with(proven(8), still("b", 8)),
        with(proven(9), row("b", 9)),
    ];
    let packs = (1..).zip(rows).map(|(n, b)| {
        let rows = vec![row("a", 10 + n), b];
        pack(&format!("p{n}"), 40 - n, rows)
    });
    l.packs = packs.collect();
    assert_eq!(l.goes(), ["old", "p3", "s15"]);
    // A base of it that is newer needs neither.
    l.copies.push(copy("b8", "b", 8, 28));
    assert_eq!(l.goes(), ["b7", "old", "p1", "p2", "p3", "s15"]);
}

const ALL: [&str; 6] = ["base", "old", "p20", "p21", "p22", "s15"];

/// [`replaced`], of an app whose leader is another node now and told of a copy up to `index`.
fn handed_on(index: Option<u64>) -> Listing {
    let mut l = replaced();
    l.app("a").keeper = Keeper::Leader(index);
    l
}

/// `change` alone keeps every file of an app that another node has all of.
fn former_keeps_all(what: &str, change: impl FnOnce(&mut Listing)) {
    let mut l = handed_on(Some(22));
    assert_eq!(l.goes(), ALL);
    change(&mut l);
    assert_eq!(l.goes(), [""; 0], "{what}");
}

#[test]
fn a_former_leaders_files_go_once_the_leader_has_a_copy_that_covers_each() {
    assert_eq!(handed_on(Some(22)).goes(), ALL);
    former_keeps_all("no copy", |l| l.app("a").keeper = Keeper::Leader(None));
    former_keeps_all("a later entry", |l| {
        l.app("a").keeper = Keeper::Leader(Some(21));
    });
    former_keeps_all("a later copy", |l| l.copies[1].index = 23);
    former_keeps_all("a later state", |l| l.states[0].index = 23);
    former_keeps_all("a later group", |l| l.states[0].group = 4);
    former_keeps_all("a pack that knows of a later entry", |l| {
        l.packs[2].add(still("a", 23));
    });
    former_keeps_all("held", |l| l.app("a").held = true);
    former_keeps_all("built", |l| l.built = Some("a".to_owned()));
    // A pack that only names another founding's log stays for that.
    let mut l = handed_on(Some(22));
    l.packs[0].add(Row {
        of: log_of("a", 3, "g").into(),
        ..still("a", 1)
    });
    assert_eq!(l.goes(), ["base", "old", "p21", "p22", "s15"]);
}

#[test]
fn only_a_copy_of_an_apps_present_log_is_heard_of() {
    let told = |of: History| {
        let mut l = handed_on(None);
        l.hear(&of, 22);
        l.hear(&of, 21);
        l.app("a").keeper
    };
    assert_eq!(told(log_of("a", 3, "f")), Keeper::Leader(Some(22)));
    for of in [
        log_of("a", 2, "f"),
        log_of("a", 3, "g"),
        log_of("b", 3, "f"),
    ] {
        assert_eq!(told(of), Keeper::Leader(None));
    }
    let mut l = replaced();
    l.hear(&log("a", 3), 22);
    assert_eq!(l.app("a").keeper, Keeper::This);
}

#[test]
fn a_former_leader_that_knows_more_of_a_difference_than_root_keeps_all() {
    former_keeps_all("it is open", |l| {
        l.app("a").doubts = vec![((*log("a", 2)).clone(), doubt(5, None, true))];
    });
    former_keeps_all("only a pack says it", |l| {
        l.row(1).doubt = doubt(21, None, true);
    });
    former_keeps_all("a pack says a later decision", |l| {
        l.app("a").doubts = vec![((*log("a", 3)).clone(), doubt(5, Some(6), false))];
        l.row(1).doubt = doubt(5, Some(7), false);
    });
    let mut l = handed_on(Some(22));
    l.app("a").doubts = vec![((*log("a", 2)).clone(), doubt(5, Some(6), false))];
    l.row(1).doubt = doubt(0, None, true);
    assert_eq!(l.goes(), ALL, "root has the decision on it");
}

#[test]
fn a_former_leader_keeps_what_is_not_uploaded_or_came_within_a_day() {
    let mut l = handed_on(Some(22));
    l.copies[1].file.uploaded = false;
    l.states[0].file.arrived = NOW - 23 * HOUR;
    l.packs[2].file.arrived = NOW - 23 * HOUR;
    assert_eq!(l.goes(), ["old", "p20", "p21"]);
}

#[test]
fn a_former_leader_keeps_what_it_wrote_in_the_last_week() {
    let mut l = handed_on(Some(22));
    l.packs[2].file.written = NOW - KEPT_SECS + 1;
    assert_eq!(l.goes(), ["base", "old", "p20", "p21", "s15"]);
    l.disk_is_short = true;
    assert_eq!(l.goes(), ALL);
}

#[test]
fn an_app_another_node_has_all_of_holds_no_pack_back() {
    let mut l = replaced().with_app("b");
    for pack in &mut l.packs {
        pack.add(row("b", 7));
    }
    l.packs[0].add(Row {
        proof: proven(7),
        ..still("b", 7)
    });
    assert_eq!(l.goes(), ["old", "s15"]);
    l.app("b").keeper = Keeper::Leader(Some(6));
    assert_eq!(l.goes(), ["old", "s15"]);
    l.app("b").keeper = Keeper::Leader(Some(7));
    assert_eq!(l.goes(), REPLACED);
}

#[test]
fn a_deleted_apps_uploaded_files_go_once_that_is_confirmed() {
    let gone = |confirmed| {
        let mut l = replaced();
        l.app("a").keeper = Keeper::Nobody(confirmed);
        l
    };
    assert_eq!(gone(false).goes(), [""; 0]);
    let mut l = gone(true);
    // Whatever was known of it.
    l.row(1).doubt = doubt(21, None, true);
    assert_eq!(l.goes(), ALL);
    l.copies[1].file.uploaded = false;
    l.packs[0].file.arrived = NOW - 23 * HOUR;
    l.row(2).of = log_of("a", 3, "g").into();
    assert_eq!(l.goes(), ["old", "p21", "s15"]);
    l.app("a").held = true;
    assert_eq!(l.goes(), [""; 0]);
}

#[test]
fn a_deletion_goes_by_each_app_another_node_keeps_that_a_pack_only_names() {
    let mut l = replaced().with_app("b").with_app("c");
    l.packs[0].add(still("b", 1));
    l.packs[0].add(still("c", 1));
    l.app("b").keeper = Keeper::Leader(Some(1));
    let apps = l.apps_in(&["p20".to_owned()].into());
    assert_eq!(apps, ["a", "b"].map(str::to_owned).into());
}
