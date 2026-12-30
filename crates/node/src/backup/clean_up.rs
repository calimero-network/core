//! Which of a node's own backups of apps it may delete, by a listing of its backup
//! directory ([operator](https://calimero-network.github.io/core/protocol/operator/#backups)).

use std::cmp::Reverse;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::Hash;
use std::sync::Arc;

use super::chain::latest_doubts;
use super::pack::{Doubt, History};

/// How long a node keeps all it wrote, so that its own directory gives the minutes since.
const KEPT_SECS: u64 = 7 * 86_400;
/// How long a file that may have been brought back for a restore stays.
pub(crate) const BROUGHT_BACK_SECS: u64 = 86_400;
/// How long after a file was written it may come into the directory without having been brought back.
const WRITTEN_WITHIN_SECS: u64 = 600;
/// How long the files of a deleted app stay once this node saw that it is gone.
pub(crate) const GONE_FOR_SECS: u64 = 7 * 86_400;

/// The backup directory as one look finds it. A file that does not read, or is of a later format, is
/// not listed, and so stays.
pub(crate) struct Listing {
    /// Unix seconds; 0 while the clock says nothing of the files' ages.
    pub(crate) now: u64,
    /// Whether the disk is so full that files go before [`KEPT_SECS`]: else it takes no new pack.
    pub(crate) disk_is_short: bool,
    /// The app whose state is built here now: each file that names it stays.
    pub(crate) built: Option<String>,
    /// The cluster's founding: files of another one stay.
    pub(crate) founding: String,
    /// The files of an app that is not here stay.
    pub(crate) apps: BTreeMap<String, App>,
    pub(crate) copies: Vec<FullCopy>,
    pub(crate) states: Vec<State>,
    pub(crate) packs: Vec<Pack>,
}

pub(crate) struct App {
    pub(crate) keeper: Keeper,
    /// Its present group.
    pub(crate) group: u64,
    /// Whether its files stay whatever they are: it is restored, moved or built, or its replicas had
    /// different states and the operator did not decide which was right, or that is not known.
    pub(crate) held: bool,
    /// What is known of differences between its replicas beside what the packs say.
    pub(crate) doubts: Vec<(History, Option<Doubt>)>,
}

/// Who backs an app up now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Keeper {
    /// This node.
    This,
    /// Another one, its leader: the last entry of its newest full copy of the app's present group that
    /// a restore may start from, as it just said.
    Leader(Option<u64>),
    /// None, as it was deleted [`GONE_FOR_SECS`] ago: whether that was just confirmed again.
    Nobody(bool),
}

impl App {
    /// What is known of the log `of` beside the packs: a difference in a group counts for the later
    /// ones too.
    fn known_of(&self, of: &History) -> Option<Doubt> {
        let earlier = self.doubts.iter().filter(|(log, _)| log.group <= of.group);
        let of_it = |(log, doubt): &(History, Option<Doubt>)| {
            doubt.map(|d| Doubt {
                from: if log.group == of.group { d.from } else { 0 },
                ..d
            })
        };
        earlier.filter_map(of_it).reduce(Doubt::and)
    }
}

/// Any file, or a copy or state with those beside it.
#[derive(Clone)]
pub(crate) struct File {
    pub(crate) name: String,
    /// Whether each of them is uploaded as it is now.
    pub(crate) uploaded: bool,
    /// The latest `ctime` of them, Unix seconds.
    pub(crate) arrived: u64,
    /// When they were written, as they say themselves, Unix seconds.
    pub(crate) written: u64,
}

/// An entry that a majority had one state at.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Proven {
    pub(crate) index: u64,
    /// The last decision on a difference it counts after ([`super::pack::Proof::decided_at`]).
    pub(crate) decided_at: Option<u64>,
}

/// A full copy with its manifest and proof.
pub(crate) struct FullCopy {
    pub(crate) file: File,
    pub(crate) of: Arc<History>,
    pub(crate) index: u64,
    /// A time shortly before the app had this state, Unix seconds.
    pub(crate) at: u64,
    /// Whether it read back whole, and every segment it lists is in the directory and uploaded.
    pub(crate) whole: bool,
    /// Where its proof proves it, if that is one.
    pub(crate) proof: Option<Proven>,
}

/// A whole state, backup format 1, with its manifest, which does not say its founding.
pub(crate) struct State {
    pub(crate) file: File,
    pub(crate) app: String,
    pub(crate) group: u64,
    pub(crate) index: u64,
}

pub(crate) struct Pack {
    pub(crate) file: File,
    pub(crate) minute: u64,
    pub(crate) rows: Arc<[Row]>,
}

/// What a pack says of an app. A week of packs may hold millions of these.
#[derive(Clone, Debug)]
pub(crate) struct Row {
    pub(crate) of: Arc<History>,
    /// The last entry it knows of.
    pub(crate) index: u64,
    /// Whether it holds entries, up to that one.
    pub(crate) has_entries: bool,
    /// Up to when nothing came after `index`, if its writer learned that.
    pub(crate) confirmed_at: Option<u64>,
    /// The newest proof it names, which may be of an entry in an earlier pack.
    pub(crate) proof: Option<Proven>,
    pub(crate) doubt: Option<Doubt>,
}

/// By log, the latest word on a difference between its replicas.
type Doubts = BTreeMap<History, Option<Doubt>>;
/// By app, the copy that makes its older files unnecessary.
type Bases<'a> = BTreeMap<&'a str, &'a FullCopy>;

/// What makes files unnecessary.
struct Covers<'a> {
    bases: Bases<'a>,
    /// The apps nothing here is needed of.
    needless: BTreeSet<&'a str>,
}

/// Whether `proof` of the log `of` counts, as the reader judges it.
fn counts(doubts: &Doubts, of: &History, proof: Proven) -> bool {
    let voids = |d: Doubt| d.voids_at(proof.index, proof.decided_at);
    doubts
        .get(of)
        .is_some_and(|latest| !latest.is_some_and(voids))
}

impl Listing {
    /// The names of the files that may go. Of a copy and of a state all that is beside it goes too.
    pub(crate) fn may_go(&self) -> BTreeSet<&str> {
        let doubts = self.doubts();
        let covers = Covers {
            bases: self.bases_by(&doubts),
            needless: self.needless(),
        };
        let goes = |app: &str, group: u64, index: u64, file: &File| {
            file.uploaded && self.is_past(file) && self.lets_go(&covers, app, (group, index), file)
        };
        let copies = (self.copies.iter())
            .filter(|c| self.is_present(&c.of) && goes(&c.of.app, c.of.group, c.index, &c.file));
        let states = (self.states.iter()).filter(|s| goes(&s.app, s.group, s.index, &s.file));
        let mut out: BTreeSet<&str> = copies.map(|c| c.file.name.as_str()).collect();
        out.extend(states.map(|s| s.file.name.as_str()));
        let needed = self.packs_needed_for_rows(&covers, &doubts);
        let packs = self.packs.iter().filter(|p| {
            let mut entries = p.rows.iter().filter(|r| r.has_entries).peekable();
            // One without entries is all that says of its minute that nothing was written.
            let is_settled = match entries.peek() {
                Some(_) => self.is_settled(&p.file),
                None => self.is_old(&p.file),
            };
            !needed.contains(p.file.name.as_str())
                && p.file.uploaded
                && self.is_past(&p.file)
                && is_settled
                && !p.rows.iter().any(|r| self.is_built(&r.of.app))
                && entries.all(|r| {
                    self.is_present(&r.of) && goes(&r.of.app, r.of.group, r.index, &p.file)
                })
        });
        out.extend(packs.map(|p| p.file.name.as_str()));
        out
    }

    /// Takes what a node says of its newest full copy: that it is of the log `of`, up to `index`.
    pub(crate) fn hear(&mut self, of: &History, index: u64) {
        let is_present = self.is_present(of);
        let app = self.apps.get_mut(&of.app);
        if let Some(app) = app.filter(|app| is_present && app.group == of.group) {
            if let Keeper::Leader(told) = &mut app.keeper {
                *told = Some(index).max(*told);
            }
        }
    }

    /// The names of the copies that make other files unnecessary.
    pub(crate) fn bases(&self) -> Vec<&FullCopy> {
        self.bases_by(&self.doubts()).into_values().collect()
    }

    /// The apps by whose state now the `files` may go: those with something in them, and those another
    /// node backs up, or none, that a pack only names.
    pub(crate) fn apps_in(&self, files: &BTreeSet<String>) -> BTreeSet<String> {
        let named = |file: &File| files.contains(&file.name);
        let copies = self.copies.iter().filter(|c| named(&c.file));
        let states = self.states.iter().filter(|s| named(&s.file));
        let packs = self.packs.iter().filter(|p| named(&p.file));
        let is_left = |app: &str| (self.apps.get(app)).is_some_and(|a| a.keeper != Keeper::This);
        let counts = |r: &&Row| r.has_entries || is_left(&r.of.app);
        let rows = packs.flat_map(|p| p.rows.iter().filter(counts));
        let rows: BTreeSet<&str> = rows.map(|r| r.of.app.as_str()).collect();
        let copies = copies.map(|c| c.of.app.as_str());
        let all = copies.chain(states.map(|s| s.app.as_str())).chain(rows);
        all.map(str::to_owned).collect()
    }

    fn is_present(&self, of: &History) -> bool {
        of.founding == self.founding
    }

    /// By log, what the packs say of differences.
    fn said(&self) -> BTreeMap<&History, Option<Doubt>> {
        let mut said = BTreeMap::<&History, Option<Doubt>>::new();
        for row in self.packs.iter().flat_map(|p| &*p.rows) {
            let latest = said.entry(&row.of).or_default();
            *latest = (*latest).into_iter().chain(row.doubt).reduce(Doubt::and);
        }
        said
    }

    fn doubts(&self) -> Doubts {
        let said = self.said();
        let known: Vec<_> = self.apps.values().flat_map(|a| a.doubts.clone()).collect();
        let said = said.iter().map(|(of, doubt)| (*of, *doubt));
        latest_doubts(said, self.copies.iter().map(|c| &*c.of), &known)
    }

    /// The apps nothing here is needed of: those that were deleted, and those whose leader has a copy
    /// that covers every file here, unless this node knows more of a difference than root.
    fn needless(&self) -> BTreeSet<&str> {
        let mut covered = BTreeMap::new();
        for (name, app) in self.apps.iter().filter(|(_, app)| !app.held) {
            let is_open = |(_, doubt): &(_, Option<Doubt>)| doubt.is_some_and(|d| d.open);
            let up_to = match app.keeper {
                Keeper::Leader(Some(index)) if !app.doubts.iter().any(is_open) => {
                    (app.group, index)
                }
                Keeper::Nobody(true) => (u64::MAX, u64::MAX),
                _ => continue,
            };
            let _none = covered.insert(name.as_str(), up_to);
        }
        for (of, said) in self.said() {
            let app = self.apps.get(&of.app).filter(|_| self.is_present(of));
            let is_news = |app: &App| {
                let known = app.known_of(of);
                said.is_some_and(|said| known.is_none_or(|known| known.and(said) != known))
            };
            if app.is_some_and(|app| app.keeper != Keeper::Nobody(true) && is_news(app)) {
                let _more = covered.remove(of.app.as_str());
            }
        }
        let copies = self.copies.iter().filter(|c| self.is_present(&c.of));
        let copies = copies.map(|c| (c.of.app.as_str(), (c.of.group, c.index)));
        let states = self.states.iter();
        let states = states.map(|s| (s.app.as_str(), (s.group, s.index)));
        let rows = self.packs.iter().flat_map(|p| &*p.rows);
        let rows = rows.filter(|r| self.is_present(&r.of));
        let rows = rows.map(|r| (r.of.app.as_str(), (r.of.group, r.index)));
        for (app, at) in copies.chain(states).chain(rows) {
            if covered.get(app).is_some_and(|up_to| at > *up_to) {
                let _short = covered.remove(app);
            }
        }
        covered.into_keys().collect()
    }

    /// Of each app this node backs up the newest copy of its present log that a restore may start from,
    /// and that every minute the node keeps comes after.
    fn bases_by<'a>(&'a self, doubts: &Doubts) -> Bases<'a> {
        let mut bases = Bases::new();
        for copy in &self.copies {
            let app = self.apps.get(&copy.of.app);
            let app = app.filter(|a| a.keeper == Keeper::This && !a.held);
            let present =
                self.is_present(&copy.of) && app.is_some_and(|a| a.group == copy.of.group);
            let proven = copy.proof.is_some_and(|p| counts(doubts, &copy.of, p));
            let is_good = proven && copy.whole && copy.file.uploaded;
            if present && is_good && self.is_past(&copy.file) {
                let rank = |c: &'a FullCopy| (c.index, c.at, c.file.name.as_str());
                let base = bases.entry(copy.of.app.as_str()).or_insert(copy);
                *base = std::cmp::max_by_key(*base, copy, |c| rank(c));
            }
        }
        bases
    }

    /// Whether what `file` holds of `app` up to the entry `at`, a group and an index, is unnecessary.
    fn lets_go(&self, covers: &Covers<'_>, app: &str, at: (u64, u64), file: &File) -> bool {
        if covers.needless.contains(app) {
            return !self.is_built(app) && self.is_old(file);
        }
        covers.bases.get(app).is_some_and(|base| {
            let covered = at <= (base.of.group, base.index);
            let is_other = base.file.name != file.name;
            is_other && covered && !self.is_built(app) && self.is_settled(file)
        })
    }

    fn is_built(&self, app: &str) -> bool {
        self.built.as_deref() == Some(app)
    }

    /// Whether `file` is not of the time this node keeps all of.
    fn is_past(&self, file: &File) -> bool {
        let ago = self.now.checked_sub(file.written);
        self.disk_is_short || ago.is_some_and(|secs| secs >= KEPT_SECS)
    }

    /// Whether `file` was not brought back for a restore, as one that did not come when it was written
    /// may have been, or that was long ago. It came before that by a clock that is behind.
    fn is_settled(&self, file: &File) -> bool {
        file.arrived.abs_diff(file.written) <= WRITTEN_WITHIN_SECS || self.is_old(file)
    }

    /// Whether `file` has been here for a day.
    fn is_old(&self, file: &File) -> bool {
        let here_for = self.now.checked_sub(file.arrived);
        here_for.is_some_and(|secs| secs >= BROUGHT_BACK_SECS)
    }

    /// The packs that stay for what their rows say: those with an app's newest row and its newest
    /// proof; of each log those with the lowest and the latest word on a difference; and the first
    /// with each proof the base does not cover, as a minute after the base may have no other.
    fn packs_needed_for_rows(&self, covers: &Covers<'_>, doubts: &Doubts) -> BTreeSet<&str> {
        let (mut newest, mut proofs) = (Last::default(), Last::default());
        let (mut lowest, mut latest) = (Last::default(), Last::default());
        let mut first = HashMap::new();
        for pack in &self.packs {
            // By the log first: the minute in a pack's name does not order what it holds.
            let file = (pack.minute, pack.file.name.as_str());
            let needless = |r: &&Row| covers.needless.contains(r.of.app.as_str());
            let is_needed = |r: &&Row| !self.is_present(&r.of) || !needless(r);
            for row in pack.rows.iter().filter(is_needed) {
                let of = &*row.of;
                let app = (of.app.as_str(), of.founding.as_str());
                newest.see(app, ((of.group, row.index, row.confirmed_at), file));
                if let Some(d) = row.doubt {
                    lowest.see(of, (Reverse(d.from), file));
                    latest.see(of, ((d.decided_at, d.open), file));
                }
                let Some(proof) = row.proof.filter(|p| counts(doubts, of, *p)) else {
                    continue;
                };
                let at = (of.group, proof.index);
                proofs.see(app, ((at, proof.decided_at, row.confirmed_at), file));
                if !self.is_present(of) || !self.lets_go(covers, &of.app, at, &pack.file) {
                    let earliest = first.entry((of, proof.index)).or_insert(file);
                    *earliest = file.min(*earliest);
                }
            }
        }
        let kept = newest.packs().chain(proofs.packs());
        let kept = kept.chain(lowest.packs()).chain(latest.packs());
        kept.chain(first.into_values().map(|(_, name)| name))
            .collect()
    }
}

/// A pack by its minute and its name.
type Named<'a> = (u64, &'a str);

/// By key, the pack that ranks last.
struct Last<'a, K, R>(HashMap<K, (R, Named<'a>)>);

impl<K, R> Default for Last<'_, K, R> {
    fn default() -> Self {
        Self(HashMap::new())
    }
}

impl<'a, K: Eq + Hash, R: Ord + Copy> Last<'a, K, R> {
    fn see(&mut self, key: K, pack: (R, Named<'a>)) {
        let last = self.0.entry(key).or_insert(pack);
        *last = pack.max(*last);
    }

    fn packs(self) -> impl Iterator<Item = &'a str> {
        self.0.into_values().map(|(_, (_, name))| name)
    }
}

#[cfg(test)]
mod tests;
