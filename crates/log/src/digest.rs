//! A digest of a group's applied state, kept as entries apply, so the replicas of
//! a group can compare their states at the same log index and a replica that
//! applied differently from the others is noticed instead of serving on silently.
//!
//! The digest is a sum, modulo 2^256, of `SHA-256(label ‖ len(key) ‖ key ‖ value)`
//! over every state row of the group (its stored key, hidden keys included, and
//! its value as stored). A sum depends on the rows alone, not on the order they
//! were written in, how entries were batched, or whether the state arrived by
//! applying entries or by a snapshot install, so two replicas at the same index
//! hold the same digest exactly when they hold the same rows. A write moves it by
//! the row it adds less the row it replaces ([`StateDigest::replace`]), which
//! costs one read of the row it replaces, never a scan.
//!
//! Only disk machines have one: an in-memory machine (a test's) writes no
//! rows as it applies.

use std::collections::{BTreeMap, VecDeque};
use std::fmt;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use openraft::{Instant as _, ServerState};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

use crate::machine::{read_applied, Machine};
use crate::types::{LogId, Metrics};
use crate::{Group, NodeId};

/// What the digest of a row is taken over. Raise it when a row's stored shape, or
/// this sum, changes: replicas on releases with different versions do not compare.
pub const DIGEST_VERSION: u32 = 1;

/// A replica records its digest at every index that is a multiple of this, so
/// replicas that batched their applies differently still meet at the same index.
pub const DIGEST_EVERY: u64 = 16;

/// How long a replica keeps those recorded digests, in memory only.
pub const DIGEST_KEPT_FOR: Duration = Duration::from_secs(180);

/// The latest digests, kept whatever their age and answered by [`Group::digests`]: a replica that
/// lags by more than `DIGEST_EVERY * DIGEST_KEPT` entries is compared once it catches up.
pub const DIGEST_KEPT: usize = 16;

/// The most digests a replica keeps of one group.
pub const DIGEST_KEPT_MOST: usize = 4096;

const ROW_LABEL: &[u8] = b"calimero.log.state-digest.v1";

/// A digest of a group's state rows ([`self`]).
#[derive(Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct StateDigest([u64; 4]);

impl StateDigest {
    /// The digest of one row.
    #[must_use]
    pub fn of_row(key: &[u8], value: &[u8]) -> Self {
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        ctx.update(ROW_LABEL);
        ctx.update(&u32::try_from(key.len()).unwrap_or(u32::MAX).to_be_bytes());
        ctx.update(key);
        ctx.update(value);
        let h = ctx.finish();
        Self::from_bytes(h.as_ref())
    }

    /// From 32 bytes, little-endian (a shorter slice reads as zeros past its end).
    #[must_use]
    pub fn from_bytes(b: &[u8]) -> Self {
        let mut limbs = [0_u64; 4];
        for (i, limb) in limbs.iter_mut().enumerate() {
            let mut w = [0_u8; 8];
            for (j, byte) in w.iter_mut().enumerate() {
                *byte = b.get(i * 8 + j).copied().unwrap_or(0);
            }
            *limb = u64::from_le_bytes(w);
        }
        Self(limbs)
    }

    #[must_use]
    pub fn to_bytes(self) -> [u8; 32] {
        let mut out = [0_u8; 32];
        for (i, limb) in self.0.iter().enumerate() {
            for (j, byte) in limb.to_le_bytes().into_iter().enumerate() {
                out[i * 8 + j] = byte;
            }
        }
        out
    }

    /// `self + other`, modulo 2^256.
    #[must_use]
    pub fn plus(self, other: Self) -> Self {
        let mut out = [0_u64; 4];
        let mut carry = false;
        for (i, o) in out.iter_mut().enumerate() {
            let (s, c1) = self.0[i].overflowing_add(other.0[i]);
            let (s, c2) = s.overflowing_add(u64::from(carry));
            *o = s;
            carry = c1 || c2;
        }
        Self(out)
    }

    /// `self - other`, modulo 2^256.
    #[must_use]
    pub fn minus(self, other: Self) -> Self {
        let mut out = [0_u64; 4];
        let mut borrow = false;
        for (i, o) in out.iter_mut().enumerate() {
            let (s, b1) = self.0[i].overflowing_sub(other.0[i]);
            let (s, b2) = s.overflowing_sub(u64::from(borrow));
            *o = s;
            borrow = b1 || b2;
        }
        Self(out)
    }

    /// The digest after row `key` goes from `old` to `new` (`None`: absent).
    #[must_use]
    pub fn replace(self, key: &[u8], old: Option<&[u8]>, new: Option<&[u8]>) -> Self {
        let mut d = self;
        if let Some(old) = old {
            d = d.minus(Self::of_row(key, old));
        }
        if let Some(new) = new {
            d = d.plus(Self::of_row(key, new));
        }
        d
    }
}

impl fmt::Display for StateDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&hex::encode(self.to_bytes()))
    }
}

impl fmt::Debug for StateDigest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "StateDigest({self})")
    }
}

impl Serialize for StateDigest {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.to_string())
    }
}

impl<'de> Deserialize<'de> for StateDigest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let s = String::deserialize(deserializer)?;
        let b = hex::decode(s.as_bytes()).map_err(serde::de::Error::custom)?;
        if b.len() != 32 {
            return Err(serde::de::Error::custom("a state digest is 32 bytes"));
        }
        Ok(Self::from_bytes(&b))
    }
}

/// The digest a group's state had at one index, as it is kept with the applied
/// index (meta row `digest`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DigestAt {
    pub index: u64,
    pub digest: StateDigest,
}

/// The digests a replica recorded at the indexes that are multiples of [`DIGEST_EVERY`], oldest
/// first, each with when it was recorded.
#[derive(Debug, Default)]
pub struct Recorded(VecDeque<(Instant, DigestAt)>);

impl Recorded {
    /// Keep `at`, and of those before it the ones of the last [`DIGEST_KEPT_FOR`], at least
    /// [`DIGEST_KEPT`] and at most [`DIGEST_KEPT_MOST`] in all.
    pub(crate) fn record(&mut self, at: DigestAt, now: Instant) {
        self.0.push_back((now, at));
        while let Some((oldest, _)) = self.0.front() {
            let old = now.saturating_duration_since(*oldest) > DIGEST_KEPT_FOR;
            if self.0.len() <= DIGEST_KEPT || (!old && self.0.len() <= DIGEST_KEPT_MOST) {
                return;
            }
            let _oldest = self.0.pop_front();
        }
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    /// The latest [`DIGEST_KEPT`].
    pub(crate) fn latest(&self) -> Vec<DigestAt> {
        let from = self.0.len().saturating_sub(DIGEST_KEPT);
        self.0.range(from..).map(|(_, at)| *at).collect()
    }

    fn has(&self, at: DigestAt) -> bool {
        self.0.iter().any(|(_, kept)| *kept == at)
    }

    /// Those after `index`.
    fn after(&self, index: u64) -> Vec<DigestAt> {
        let from = self.0.partition_point(|(_, at)| at.index <= index);
        self.0.range(from..).map(|(_, at)| *at).collect()
    }
}

/// The group meta row that says which snapshot a disk machine's state came from ([`Installed`]).
pub(crate) const INSTALLED_META: &str = "installed";

/// The index from which on the entries lead to this state: of the snapshot it came from, the next one
/// where another state was put in place at an index, 0 for one built from the group's first entry. And
/// the state generation that is true of: an install by a release without the row moves on from it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Installed {
    pub index: u64,
    pub generation: u32,
    /// The last index a majority had this state at ([`Group::note_proven`]). Gone with the state.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proven: Option<u64>,
}

impl Installed {
    pub(crate) const fn new(index: u64, generation: u32) -> Self {
        Self {
            index,
            generation,
            proven: None,
        }
    }
}

/// A replica's own [`Digests`], and the last index its present state was proven at.
#[derive(Clone, Debug)]
pub struct OwnDigests {
    pub digests: Digests,
    pub proven: Option<u64>,
}

/// Where a group's log ends on one replica ([`Group::log_end`]).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct LogEnd {
    /// The last entry of this replica's own log, committed or not.
    pub last: Option<LogId>,
    /// On a leader a majority just answered: the last committed entry.
    pub committed: Option<LogId>,
}

impl<M: Machine> Group<M> {
    /// [`Group::digests`] with every recorded digest this replica still keeps after `index`, and
    /// the snapshot its state came from.
    #[must_use]
    pub fn digests_after(&self, index: u64) -> Option<OwnDigests> {
        if M::IN_MEMORY {
            return None;
        }
        let st = read_applied(&self.shared).unwrap_or_else(std::sync::PoisonError::into_inner);
        let digests = Digests {
            version: DIGEST_VERSION,
            applied: st.digest_at(),
            recorded: st.recorded.after(index),
            installed: st.installed.map(|from| from.index),
        };
        // Read under one lock with the digests: it is said of this state alone.
        let proven = st.installed.and_then(|from| from.proven);
        Some(OwnDigests { digests, proven })
    }

    /// Remember that a majority of the voters had this state at `at`, until another state takes its
    /// place. Nothing is kept where this state is not known to have had that digest there, nor of a
    /// group removed meanwhile.
    pub fn note_proven(&self, at: DigestAt) -> eyre::Result<()> {
        crate::store::wait_off_workers(|| {
            let mut st = (self.shared.write()).unwrap_or_else(std::sync::PoisonError::into_inner);
            // Set under this lock: the rows are gone, and may be of the group started again since.
            if self.state.flags.removed.load(Ordering::Acquire) {
                return Ok(());
            }
            let had = st.digest_at() == at || st.recorded.has(at);
            let from = st.installed.filter(|from| from.proven < Some(at.index));
            let Some(from) = from.filter(|_| had) else {
                return Ok(());
            };
            let from = Installed {
                proven: Some(at.index),
                ..from
            };
            let db = &self.reopen.db;
            let mut tx = crate::store::Transaction::default();
            db.stage_meta(&mut tx, self.id, INSTALLED_META, &from)?;
            db.commit(&tx, false)?;
            st.installed = Some(from);
            Ok(())
        })
    }

    /// Where the group's log ends, as this node's Raft core knows it: no message to another
    /// replica, so a quiet group stays quiet. Empty when the core has stopped.
    pub async fn log_end(&self) -> LogEnd {
        let raft = self.raft();
        let read = raft.with_raft_state(|st| {
            let committed = st.cluster_committed().copied();
            (st.log_ids.last().copied(), committed)
        });
        let Ok(Ok((last, committed))) = crate::from_core(&raft, read).await else {
            return LogEnd::default();
        };
        // Of the term it leads: until it commits one, a new leader does not know how far the last got.
        // Asked after the commit index: a majority that answered since then knew no later leader.
        let within = Duration::from_millis(raft.config().election_timeout_min);
        let term = |c: &LogId| c.committed_leader_id().term;
        let committed =
            committed.filter(|c| majority_answers(&self.metrics(), self.node, term(c), within));
        // Read last: voters asked to vote for another do so without waiting.
        let committed = committed.filter(|c| self.lease_slot().open_in(term(c)));
        LogEnd { last, committed }
    }
}

/// Whether `node` leads `term` and a majority answered it within the time in which none of them
/// votes for another. A voter alone is its own majority once it is elected.
fn majority_answers(m: &Metrics, node: NodeId, term: u64, within: Duration) -> bool {
    let sets = m.membership_config.membership().get_joint_config();
    let votes = sets.iter().any(|s| s.contains(&node));
    let alone = sets.iter().all(|s| s.iter().eq([&node]));
    let answered = m.last_quorum_acked.map(|at| at.elapsed());
    let leads = m.state == ServerState::Leader && m.current_term == term;
    leads && votes && (alone || answered.is_some_and(|age| age < within))
}

/// What one replica tells another of its state ([`crate::Group::digests`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Digests {
    /// [`DIGEST_VERSION`] of the release that took them.
    pub version: u32,
    /// The digest at the index this replica has applied.
    pub applied: DigestAt,
    /// Its digests at the latest indexes that are multiples of [`DIGEST_EVERY`],
    /// oldest first: at most [`DIGEST_KEPT`], or those asked for ([`Group::digests_after`]).
    pub recorded: Vec<DigestAt>,
    /// The index of the snapshot its state came from, 0 when it applied every entry of the group
    /// itself. `None`: not known, or not asked for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub installed: Option<u64>,
}

/// How two replicas' [`Digests`] compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Comparison {
    /// Both had the same state at `index`, the latest index both know a digest at.
    Agree { index: u64 },
    /// They had different states at `index`.
    Differ {
        index: u64,
        ours: StateDigest,
        theirs: StateDigest,
    },
    /// No index both know a digest at (one lags too far, or they run releases
    /// whose digests are not comparable): nothing to say yet.
    Unknown,
}

impl Digests {
    /// Every digest it names, by index.
    #[must_use]
    pub fn at(&self) -> BTreeMap<u64, StateDigest> {
        self.recorded
            .iter()
            .chain(std::iter::once(&self.applied))
            .map(|d| (d.index, d.digest))
            .collect()
    }

    /// Compare at every index both know a digest at: a difference at any of them
    /// (the latest such) wins over agreement at others.
    #[must_use]
    pub fn compare(&self, theirs: &Self) -> Comparison {
        if self.version != theirs.version {
            return Comparison::Unknown;
        }
        let ours = self.at();
        let other = theirs.at();
        let mut agree = None;
        for (index, d) in ours.iter().rev() {
            let Some(t) = other.get(index) else { continue };
            if t != d {
                return Comparison::Differ {
                    index: *index,
                    ours: *d,
                    theirs: *t,
                };
            }
            agree = agree.or(Some(*index));
        }
        agree.map_or(Comparison::Unknown, |index| Comparison::Agree { index })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use openraft::type_config::alias::InstantOf;

    use super::*;
    use crate::types::TypeConfig;

    fn rows(r: &[(&str, &str)]) -> StateDigest {
        r.iter().fold(StateDigest::default(), |d, (k, v)| {
            d.plus(StateDigest::of_row(k.as_bytes(), v.as_bytes()))
        })
    }

    #[test]
    fn the_digest_is_of_the_rows_whatever_order_or_path_they_came_by() {
        let a = rows(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let b = rows(&[("c", "3"), ("a", "1"), ("b", "2")]);
        assert_eq!(a, b, "the order rows were written in does not count");
        // Written, overwritten and deleted on the way there.
        let c = StateDigest::default()
            .replace(b"b", None, Some(b"9"))
            .replace(b"a", None, Some(b"1"))
            .replace(b"x", None, Some(b"gone"))
            .replace(b"b", Some(b"9"), Some(b"2"))
            .replace(b"c", None, Some(b"3"))
            .replace(b"x", Some(b"gone"), None);
        assert_eq!(a, c, "a replaced or deleted row leaves nothing behind");
        assert_ne!(a, rows(&[("a", "1"), ("b", "2"), ("c", "4")]));
        assert_ne!(
            rows(&[("ab", "c")]),
            rows(&[("a", "bc")]),
            "where the key ends is part of the row"
        );
    }

    #[test]
    fn the_sum_carries_and_borrows_across_its_limbs() {
        let max = StateDigest([u64::MAX; 4]);
        let one = StateDigest([1, 0, 0, 0]);
        assert_eq!(max.plus(one), StateDigest::default());
        assert_eq!(StateDigest::default().minus(one), max);
        let r = StateDigest::of_row(b"k", b"v");
        assert_eq!(max.plus(r).minus(r), max);
    }

    #[test]
    fn a_digest_is_written_as_hex_and_read_back() {
        let d = rows(&[("k", "v")]);
        let json = serde_json::to_string(&d).unwrap();
        assert_eq!(json.len(), 66);
        assert_eq!(serde_json::from_str::<StateDigest>(&json).unwrap(), d);
        assert!(serde_json::from_str::<StateDigest>("\"00\"").is_err());
    }

    fn at(index: u64, d: StateDigest) -> DigestAt {
        DigestAt { index, digest: d }
    }

    #[test]
    fn digests_are_kept_for_three_minutes_within_a_least_and_a_most() {
        let start = Instant::now();
        let recorded = |times: &[(u64, u64)]| {
            let mut kept = Recorded::default();
            let mut index = 0;
            for (count, secs) in times {
                for _ in 0..*count {
                    index += DIGEST_EVERY;
                    kept.record(at(index, rows(&[])), start + Duration::from_secs(*secs));
                }
            }
            kept.after(0).len()
        };
        for (times, kept, why) in [
            (&[(100, 0), (1, 180)][..], 101, "none is older than that"),
            (&[(100, 0), (20, 1), (1, 181)], 21, "the older ones go"),
            (&[(100, 0), (1, 181)], DIGEST_KEPT, "the latest stay"),
            (&[(5000, 0)], DIGEST_KEPT_MOST, "no more than that"),
        ] {
            assert_eq!(recorded(times), kept, "{why}");
        }
    }

    #[test]
    fn a_leader_answers_for_the_term_it_leads_alone() {
        let of = |voter: NodeId| {
            let voters = openraft::Membership::new_with_defaults(vec![[voter].into()], []);
            Arc::new(openraft::StoredMembership::new(None, voters))
        };
        let mut m = Metrics::new_initial(1);
        m.membership_config = of(1);
        m.current_term = 2;
        let answers = |m: &Metrics, term| majority_answers(m, 1, term, Duration::ZERO);
        assert!(!answers(&m, 2), "a voter alone that is not elected yet");
        m.state = ServerState::Leader;
        assert!(answers(&m, 2));
        assert!(!answers(&m, 1), "a commit the leader before it told of");
        m.membership_config = of(2);
        m.last_quorum_acked = Some(InstantOf::<TypeConfig>::now().into());
        let within = Duration::from_secs(60);
        assert!(
            !majority_answers(&m, 1, 2, within),
            "voted out of its group"
        );
    }

    #[test]
    fn recorded_digests_are_answered_after_an_index_or_the_latest() {
        let mut kept = Recorded::default();
        for n in 1..=20 {
            kept.record(at(n * DIGEST_EVERY, rows(&[])), Instant::now());
        }
        let indexes = |d: Vec<DigestAt>| d.iter().map(|d| d.index).collect::<Vec<_>>();
        assert_eq!(indexes(kept.after(288)), [304, 320]);
        assert_eq!(indexes(kept.after(287)), [288, 304, 320]);
        assert_eq!(kept.after(320), []);
        let latest: Vec<u64> = (5..=20).map(|n| n * DIGEST_EVERY).collect();
        assert_eq!(indexes(kept.latest()), latest);
    }

    #[test]
    fn replicas_compare_at_the_latest_index_both_know() {
        let x = rows(&[("k", "1")]);
        let y = rows(&[("k", "2")]);
        let z = rows(&[("k", "3")]);
        let ours = Digests {
            version: DIGEST_VERSION,
            applied: at(40, z),
            recorded: vec![at(16, x), at(32, y)],
            installed: None,
        };
        // A follower a few entries behind: they meet at 32.
        let behind = Digests {
            version: DIGEST_VERSION,
            applied: at(35, y),
            recorded: vec![at(16, x), at(32, y)],
            installed: None,
        };
        assert_eq!(ours.compare(&behind), Comparison::Agree { index: 32 });
        let diverged = Digests {
            version: DIGEST_VERSION,
            applied: at(35, y),
            recorded: vec![at(16, x), at(32, z)],
            installed: None,
        };
        assert_eq!(
            ours.compare(&diverged),
            Comparison::Differ {
                index: 32,
                ours: y,
                theirs: z
            }
        );
        // An idle group: both at the same applied index between recordings.
        let same = Digests {
            version: DIGEST_VERSION,
            applied: at(40, z),
            recorded: vec![],
            installed: None,
        };
        assert_eq!(ours.compare(&same), Comparison::Agree { index: 40 });
        let far = Digests {
            version: DIGEST_VERSION,
            applied: at(3, x),
            recorded: vec![],
            installed: None,
        };
        assert_eq!(ours.compare(&far), Comparison::Unknown);
        let other_release = Digests {
            version: DIGEST_VERSION + 1,
            ..ours.clone()
        };
        assert_eq!(ours.compare(&other_release), Comparison::Unknown);
    }
}
