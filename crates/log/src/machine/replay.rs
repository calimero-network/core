//! A group's state built again from its log, in a store of its own beside the running group: from
//! nothing or from a snapshot file, then entry by entry.
//!
//! It keeps the group's id and indexes, so its rows are the group's rows, byte for byte, and its
//! digest is the group's digest at the same index.
//!
//! Spec: [The state of a minute](https://calimero-network.github.io/core/protocol/operator/#the-state-of-a-minute)

use std::io::Seek;
use std::path::Path;

use super::*;
use crate::state_copy::read_copy;
use crate::store::MemoryBudget;

const MIB: usize = 1024 * 1024;
/// What a replay's own store may take, unless its caller has less: a cache whose shards are smaller
/// than an index block reads and unpacks that block again at every write.
pub const REPLAY_MEMORY: MemoryBudget = MemoryBudget {
    block_cache_bytes: 256 * MIB,
    write_buffer_bytes: 128 * MIB,
    max_wal_bytes: 256 * MIB as u64,
};

/// Why a replay did not go on.
#[derive(Debug, thiserror::Error)]
pub enum ReplayError {
    /// What it was given is not of the state: a damaged copy, an entry that does not follow, or one
    /// that the machine cannot apply.
    #[error("{0:#}")]
    Given(eyre::Report),
    /// Its own store failed, as on a full disk.
    #[error("{0:#}")]
    Store(#[from] eyre::Report),
}

/// A state being built again. It blocks on the disk; `dir` is the caller's to delete. Once `load`
/// has failed, or `apply` other than by refusing its entries, only `state` still answers.
pub struct Replay<M: Machine> {
    sm: StateMachine<M>,
    recorded: Vec<DigestAt>,
    /// It may stand at an entry whose state it does not hold.
    failed: bool,
}

impl<M: Machine> Replay<M> {
    /// The empty state of `group`, before its first entry, in `dir`; `key` is the storage key of
    /// the cluster the entries come from.
    pub fn new(
        dir: &Path,
        key: &[u8; 32],
        group: GroupId,
        machine: M,
        memory: MemoryBudget,
    ) -> eyre::Result<Self> {
        if M::IN_MEMORY {
            eyre::bail!("an in-memory machine's state is not rebuilt from entries");
        }
        let db = Db::open_with(dir, key, memory)?;
        let sm = StateMachine::open(group, db, machine, Arc::new(watch::channel(0).0))?;
        eyre::ensure!(
            sm.shared.read().is_ok_and(|st| st.last_applied.is_none()),
            "the directory holds a state already"
        );
        Ok(Self {
            sm,
            recorded: Vec::new(),
            failed: false,
        })
    }

    fn usable(&self) -> eyre::Result<()> {
        eyre::ensure!(!self.failed, "the replay failed before");
        Ok(())
    }

    /// Start from the snapshot file at `path`, sealed as `snapshot_id`: the group's state once
    /// `last` was applied, whose digest was `digest`.
    #[cfg(any(test, feature = "testing"))]
    pub fn load(
        &mut self,
        snapshot_id: &str,
        path: &Path,
        last: LogId,
        digest: StateDigest,
    ) -> eyre::Result<()> {
        eyre::ensure!(
            self.stands_at()?.0.is_none(),
            "the replay has begun already"
        );
        self.failed = true;
        let shared = self.sm.shared();
        shared.write().map_err(|e| eyre::eyre!("{e}"))?.last_applied = Some(last);
        let group = self.sm.group;
        let _rows = replace_state(
            &self.sm.state,
            &shared,
            group,
            snapshot_id,
            path,
            |_, value| Ok(Some(value)),
        )?;
        eyre::ensure!(
            self.standing()?.1 == digest,
            "the snapshot is not of the state it is said to be"
        );
        self.failed = false;
        Ok(())
    }

    /// Start from the full copy `from` of `bytes` of rows, bound to `context`: the group's state once
    /// `last` was applied, whose digest was `digest`.
    pub fn load_copy(
        &mut self,
        from: impl Read + Seek,
        storage_key: &[u8; 32],
        context: &[u8],
        bytes: u64,
        last: LogId,
        digest: StateDigest,
    ) -> Result<(), ReplayError> {
        if self.stands_at()?.0.is_some() {
            return Err(eyre::eyre!("the replay has begun already").into());
        }
        self.failed = true;
        let shared = self.sm.shared();
        shared.write().map_err(|e| eyre::eyre!("{e}"))?.last_applied = Some(last);
        let (mut unwritten, mut unread) = (false, false);
        let replaced = replace_state_with(&self.sm.state, &shared, |put| {
            let each = |k: &[u8], v| put(k, v).inspect_err(|_| unwritten = true);
            let read = read_copy(from, storage_key, context, bytes, each);
            let read = read.and_then(|rows| {
                eyre::ensure!(rows.count > 0, "the copy holds no state");
                Ok(())
            });
            unread = read.is_err() && !unwritten;
            read
        });
        if unread {
            return replaced.map(drop).map_err(ReplayError::Given);
        }
        let _rows = replaced.map_err(|e| {
            let of_store = e.chain().any(|c| c.is::<rocksdb::Error>());
            if e.is::<NotRestored>() && !of_store {
                ReplayError::Given(e)
            } else {
                ReplayError::Store(e)
            }
        })?;
        if self.standing()?.1 != digest {
            let why = eyre::eyre!("the copy is not of the state it is said to be");
            return Err(ReplayError::Given(why));
        }
        self.failed = false;
        Ok(())
    }

    /// Apply `entries` as one batch. Those applied already are passed over; one that does not
    /// follow the last applied, or belongs to another history of the group, is refused before
    /// anything of the batch applies.
    pub fn apply(&mut self, entries: Vec<Entry>) -> Result<(), ReplayError> {
        self.usable()?;
        let shared = self.sm.shared();
        let mut st = shared.write().map_err(|e| eyre::eyre!("{e}"))?;
        let next = Self::following(st.last_applied, entries).map_err(ReplayError::Given)?;
        let applied = self.sm.apply_batch(&mut st, next);
        self.failed = applied.is_err();
        let (_answers, _last, recorded) = applied.map_err(|e| {
            let of_entry = e.get_ref().is_some_and(|e| e.is::<NotApplied>());
            if of_entry {
                ReplayError::Given(e.into())
            } else {
                ReplayError::Store(e.into())
            }
        })?;
        self.recorded.extend(recorded);
        Ok(())
    }

    /// Those of `entries` after `at`, if they follow it.
    fn following(mut at: Option<LogId>, entries: Vec<Entry>) -> eyre::Result<Vec<Entry>> {
        let mut next = Vec::with_capacity(entries.len());
        for entry in entries {
            let id = entry.log_id;
            let index = at.map_or(0, |l| l.index);
            if id.index < index {
                continue;
            }
            if id.index == index && at.is_some() {
                eyre::ensure!(at == Some(id), "entry {index} is of another history");
                continue;
            }
            // Raft's first entry of a group, its first membership, has index 0.
            let follows = at.map_or(id.index == 0, |l| Some(id.index) == l.index.checked_add(1));
            eyre::ensure!(follows, "entry {} does not follow entry {index}", id.index);
            eyre::ensure!(Some(id) > at, "entry {} is of another history", id.index);
            at = Some(id);
            next.push(entry);
        }
        Ok(next)
    }

    /// The digests at the indexes every replica records one at, of the entries applied since this
    /// was last asked.
    pub fn take_recorded(&mut self) -> eyre::Result<Vec<DigestAt>> {
        self.usable()?;
        Ok(std::mem::take(&mut self.recorded))
    }

    /// The last entry applied, or the one the replay started from, and the state's digest there.
    pub fn stands_at(&self) -> eyre::Result<(Option<LogId>, StateDigest)> {
        self.usable()?;
        self.standing()
    }

    fn standing(&self) -> eyre::Result<(Option<LogId>, StateDigest)> {
        let st = read_applied(&self.sm.shared).map_err(|e| eyre::eyre!("{e}"))?;
        Ok((st.last_applied, st.digest))
    }

    /// The group's durable state as rebuilt so far.
    #[must_use]
    pub fn state(&self) -> GroupState {
        self.sm.state()
    }

    /// Write the state as it stands to a snapshot file: its index, id and the file, which goes with
    /// its lease. The replay can go on after it.
    pub fn write(&mut self) -> eyre::Result<(u64, String, SnapshotLease)> {
        self.usable()?;
        let (record, file, _) = self.sm.write_snapshot()?;
        let index = record.meta.last_log_id.map_or(0, |l| l.index);
        Ok((index, record.id, file))
    }
}

#[cfg(test)]
mod tests {
    use openraft::impls::leader_id_adv::LeaderId as CommittedLeaderId;

    use super::*;

    const KEY: [u8; 32] = [3; 32];
    const GROUP: GroupId = 9;

    /// Appends each command to the hidden row its first byte names; one of that byte alone wants the
    /// row to be there.
    struct Append;

    impl Machine for Append {
        const IN_MEMORY: bool = false;

        fn apply(&mut self, index: u64, command: &[u8], state: &mut StateTx<'_>) -> Vec<u8> {
            let row = state.get_hidden(b'k', &command[..1]);
            assert!(command.len() > 1 || row.is_some(), "no such row");
            let mut row = row.unwrap_or_default();
            row.extend_from_slice(&index.to_be_bytes());
            row.extend_from_slice(command);
            state.put_hidden(b'k', &command[..1], &row);
            Vec::new()
        }

        fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
            Ok(())
        }
    }

    fn entry(term: u64, index: u64) -> Entry {
        let log_id = LogId::new(CommittedLeaderId { term, node_id: 1 }, index);
        let payload = match index % 5 {
            0 => EntryPayload::Blank,
            n => EntryPayload::Normal(Bytes(vec![b'a' + u8::try_from(n % 3).unwrap(), 7])),
        };
        Entry { log_id, payload }
    }

    fn entries(indexes: std::ops::RangeInclusive<u64>) -> Vec<Entry> {
        indexes.map(|i| entry(1 + i / 10, i)).collect()
    }

    struct Scratch(tempfile::TempDir, Replay<Append>);

    fn scratch() -> Scratch {
        let dir = tempfile::tempdir().unwrap();
        let replay = Replay::new(dir.path(), &KEY, GROUP, Append, REPLAY_MEMORY).unwrap();
        Scratch(dir, replay)
    }

    /// [`Append`], kept in memory.
    struct InMemory;

    impl Machine for InMemory {
        const IN_MEMORY: bool = true;

        fn apply(&mut self, _: u64, _: &[u8], _: &mut StateTx<'_>) -> Vec<u8> {
            Vec::new()
        }

        fn restore(&mut self, _data: &[u8]) -> eyre::Result<()> {
            Ok(())
        }
    }

    fn rows(replay: &Replay<Append>) -> Vec<(Vec<u8>, Vec<u8>)> {
        let mut out = Vec::new();
        let each = |k: &[u8], v: &[u8]| {
            out.push((k.to_vec(), v.to_vec()));
            Ok(true)
        };
        replay.state().scan(&[], each).unwrap();
        out
    }

    /// Stopped at any entry, written to a file and taken up again from it, a replay ends with the
    /// rows and the digest of a group that applied every entry one by one.
    #[test]
    fn a_copy_taken_at_any_entry_and_the_entries_after_it_give_the_groups_state() {
        let Scratch(_live, mut live) = scratch();
        for e in entries(0..=23) {
            live.apply(vec![e]).unwrap();
        }
        for at in 1..=23 {
            let Scratch(_first, mut first) = scratch();
            first.apply(entries(0..=at)).unwrap();
            let (last, digest) = first.stands_at().unwrap();
            let (index, id, file) = first.write().unwrap();
            assert_eq!(index, at);

            let Scratch(_second, mut second) = scratch();
            second.load(&id, &file, last.unwrap(), digest).unwrap();
            // Overlapping pieces, as two writers leave them.
            second.apply(entries(at.saturating_sub(4)..=23)).unwrap();
            assert_eq!(
                second.stands_at().unwrap(),
                live.stands_at().unwrap(),
                "{at}"
            );
            assert_eq!(rows(&second), rows(&live), "{at}");
        }
    }

    /// However the entries were batched, and each once.
    #[test]
    fn the_digests_every_replica_records_are_handed_out() {
        let Scratch(_one, mut one) = scratch();
        let mut at = Vec::new();
        for e in entries(0..=600) {
            one.apply(vec![e]).unwrap();
            let (last, digest) = one.stands_at().unwrap();
            let index = last.unwrap().index;
            if index % 16 == 0 && index > 0 {
                at.push(DigestAt { index, digest });
            }
        }
        let Scratch(_all, mut all) = scratch();
        all.apply(entries(0..=600)).unwrap();
        let recorded = |r: &mut Replay<Append>| {
            let all = r.take_recorded().unwrap().into_iter();
            all.filter(|d| d.index > 0).collect::<Vec<_>>()
        };
        assert_eq!(recorded(&mut all), at);
        assert_eq!(recorded(&mut all), []);
        assert_eq!(recorded(&mut one), at);
    }

    /// The same from a backup's full copy, which must be of the state and the place it is said to
    /// be.
    #[test]
    fn a_replay_starts_from_a_full_copy() {
        let Scratch(_live, mut live) = scratch();
        live.apply(entries(0..=9)).unwrap();
        let (last, digest) = live.stands_at().unwrap();
        let mut copy =
            crate::state_copy::CopyWriter::new(Vec::new(), &KEY, b"at 9", |_| false).unwrap();
        for (k, v) in rows(&live) {
            copy.row(&k, &v).unwrap();
        }
        let (copy, wrote) = copy.finish().unwrap();
        assert_eq!(wrote.digest, digest);
        let load = |context: &[u8], digest| {
            let Scratch(dir, mut replay) = scratch();
            let from = std::io::Cursor::new(&copy);
            replay.load_copy(from, &KEY, context, wrote.bytes, last.unwrap(), digest)?;
            eyre::Ok(Scratch(dir, replay))
        };
        assert!(load(b"at 8", digest).is_err());
        let Scratch(_short, mut short) = scratch();
        let (from, less) = (std::io::Cursor::new(&copy), wrote.bytes - 1);
        let e = short.load_copy(from, &KEY, b"at 9", less, last.unwrap(), digest);
        let e = e.unwrap_err().to_string();
        assert!(e.contains("more than it is said to"), "{e}");
        let other = load(b"at 9", StateDigest::default()).err().unwrap();
        assert!(other.to_string().contains("said to be"), "{other}");

        let Scratch(_dir, mut replay) = load(b"at 9", digest).unwrap();
        for r in [&mut live, &mut replay] {
            r.apply(entries(7..=23)).unwrap();
        }
        assert_eq!(replay.stands_at().unwrap(), live.stands_at().unwrap());
        assert_eq!(rows(&replay), rows(&live));
        let again = std::io::Cursor::new(&copy);
        let e = replay.load_copy(again, &KEY, b"at 9", wrote.bytes, last.unwrap(), digest);
        assert!(e.unwrap_err().to_string().contains("begun already"));
    }

    /// A full disk is no fault of the copy or of the entries.
    #[test]
    fn an_error_of_the_store_is_told_apart_from_one_of_what_it_was_given() {
        let Scratch(_live, mut live) = scratch();
        live.apply(entries(0..=9)).unwrap();
        let (last, digest) = live.stands_at().unwrap();
        let mut copy =
            crate::state_copy::CopyWriter::new(Vec::new(), &KEY, b"at 9", |_| false).unwrap();
        for (k, v) in rows(&live) {
            copy.row(&k, &v).unwrap();
        }
        let (copy, _) = copy.finish().unwrap();
        let cut = &copy[..copy.len() - 1];
        let empty =
            crate::state_copy::CopyWriter::new(Vec::new(), &KEY, b"at 9", |_| false).unwrap();
        let (empty, _) = empty.finish().unwrap();
        for (bytes, digest, fails, given) in [
            (&copy[..], digest, true, false),
            (cut, digest, false, true),
            (&empty[..], StateDigest::default(), false, true),
        ] {
            let Scratch(dir, mut replay) = scratch();
            if fails {
                crate::testing::fail_replace(dir.path(), GROUP);
            }
            let from = std::io::Cursor::new(bytes);
            let e = replay.load_copy(from, &KEY, b"at 9", u64::MAX, last.unwrap(), digest);
            let e = e.unwrap_err();
            assert_eq!(matches!(e, ReplayError::Given(_)), given, "{e}");
        }

        let Scratch(dir, mut replay) = scratch();
        crate::testing::fail_applies(dir.path(), GROUP, 1);
        let e = replay.apply(entries(0..=3)).unwrap_err();
        assert!(matches!(e, ReplayError::Store(_)), "{e}");
        let Scratch(dir, mut replay) = scratch();
        crate::testing::fail_state_reads(dir.path(), GROUP);
        let e = replay.apply(entries(0..=3)).unwrap_err();
        assert!(matches!(e, ReplayError::Store(_)), "{e}");
        // The machine panics over a row that is not there: that is its own fault, unless it is there
        // and did not read.
        let wants = |index, row| {
            let payload = EntryPayload::Normal(Bytes(vec![row]));
            Entry {
                payload,
                ..entry(1, index)
            }
        };
        for (fails, row, given) in [(false, b'z', true), (true, b'b', false)] {
            let Scratch(dir, mut replay) = scratch();
            replay.apply(vec![entry(1, 0), entry(1, 1)]).unwrap();
            if fails {
                crate::testing::fail_state_reads(dir.path(), GROUP);
            }
            let e = replay.apply(vec![wants(2, row)]).unwrap_err();
            assert!(e.to_string().contains("applying entry 2"), "{e}");
            assert_eq!(matches!(e, ReplayError::Given(_)), given, "{e}");
            assert!(replay.stands_at().is_err());
        }
    }

    #[test]
    fn a_replay_begins_once_from_nothing_with_a_machine_of_the_disk() {
        let why = |e: Option<eyre::Report>| e.unwrap().to_string();
        let dir = tempfile::tempdir().unwrap();
        let e = Replay::new(dir.path(), &KEY, GROUP, InMemory, REPLAY_MEMORY).err();
        assert!(why(e).contains("in-memory"));

        let Scratch(dir, mut first) = scratch();
        first.apply(entries(0..=8)).unwrap();
        let (last, digest) = first.stands_at().unwrap();
        let (_, id, file) = first.write().unwrap();
        let e = first.load(&id, &file, last.unwrap(), digest).err();
        assert!(why(e).contains("begun already"));
        assert_eq!(first.stands_at().unwrap(), (last, digest), "still of use");

        drop((first, file));
        let e = Replay::new(dir.path(), &KEY, GROUP, Append, REPLAY_MEMORY).err();
        assert!(why(e).contains("holds a state already"));
    }

    /// It stands at an entry it did not apply.
    #[test]
    fn a_replay_that_failed_is_of_no_further_use() {
        let Scratch(_first, mut first) = scratch();
        first.apply(entries(0..=8)).unwrap();
        let (last, digest) = first.stands_at().unwrap();
        let (_, id, file) = first.write().unwrap();
        let last = last.unwrap();

        let Scratch(_a, mut loaded) = scratch();
        let _e = loaded.load("another", &file, last, digest).unwrap_err();
        let Scratch(_b, mut other) = scratch();
        let _e = other
            .load(&id, &file, last, StateDigest::default())
            .unwrap_err();
        let Scratch(dir, mut applied) = scratch();
        crate::testing::fail_applies(dir.path(), GROUP, 1);
        let _e = applied.apply(entries(0..=3)).unwrap_err();
        let Scratch(_c, mut copied) = scratch();
        let none = || std::io::Cursor::new(&[][..]);
        let _e = copied
            .load_copy(none(), &KEY, b"at 8", 0, last, digest)
            .unwrap_err();
        for replay in [&mut loaded, &mut other, &mut applied, &mut copied] {
            let copy = replay.load_copy(none(), &KEY, b"at 8", 0, last, digest);
            let said = [
                replay.load(&id, &file, last, digest).err(),
                copy.err().map(Into::into),
                replay.apply(entries(0..=3)).err().map(Into::into),
                replay.stands_at().err(),
                replay.take_recorded().err(),
                replay.write().err(),
            ];
            for e in said {
                assert!(e.unwrap().to_string().contains("failed before"));
            }
        }
    }

    #[test]
    fn a_hole_and_another_history_are_refused_and_apply_nothing() {
        let Scratch(_dir, mut replay) = scratch();
        let refused = |replay: &mut Replay<Append>, entries: Vec<Entry>, why: &str| {
            let before = replay.stands_at().unwrap();
            let e = replay.apply(entries).unwrap_err().to_string();
            assert!(e.contains(why), "{e}");
            assert_eq!(replay.stands_at().unwrap(), before);
        };
        refused(&mut replay, entries(1..=3), "does not follow");
        replay.apply(entries(0..=12)).unwrap();
        refused(&mut replay, entries(14..=15), "does not follow");
        let hole = [entries(13..=13), entries(15..=15)].concat();
        refused(&mut replay, hole, "does not follow");
        refused(&mut replay, vec![entry(3, 12)], "another history");
        refused(&mut replay, vec![entry(1, 13)], "another history");
        replay.apply(entries(5..=12)).unwrap();
        replay.apply(entries(13..=13)).unwrap();
    }

    #[test]
    fn a_copy_that_is_not_the_state_it_is_said_to_be_is_refused() {
        let Scratch(_first, mut first) = scratch();
        first.apply(entries(0..=8)).unwrap();
        let (last, digest) = first.stands_at().unwrap();
        let (_, id, file) = first.write().unwrap();
        let load = |id: &str, digest| {
            let Scratch(_dir, mut replay) = scratch();
            replay.load(id, &file, last.unwrap(), digest)
        };
        assert!(load(&id, StateDigest::default()).is_err());
        assert!(load("another", digest).is_err());
        load(&id, digest).unwrap();
    }
}
