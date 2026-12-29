//! A replay of an app's log in a store of its own ends with the app's own rows, whatever the
//! entries: every [`Rig`] is replayed when its test is done with it.

use std::collections::BTreeSet;

use calimero_log::machine::replay::REPLAY_MEMORY;
use calimero_log::state_copy::CopyWriter;
use calimero_log::{Replay, StateDigest};

use super::job_ticks::submitted;
use super::runs::{job_key, World, INPUT};
use super::*;
use crate::component::blobs::Blobs;
use crate::idempotency::Limits;

/// The entries a rig applied, each with the state's digest after it.
#[derive(Default)]
pub(super) struct Log {
    entries: Vec<(u64, Vec<u8>, StateDigest)>,
    out_of_order: bool,
    /// The state in memory as the last entry left it.
    left: Option<(ComponentHead, Kv, Blobs)>,
    /// What a test set by hand: the entries after it build on what no log holds.
    edited: bool,
}

impl Log {
    /// Notes what the test changed in `machine` since the last entry, as the next one is applied.
    pub(super) fn before(&mut self, machine: &AppMachine, state: &GroupState) {
        let c = &machine.state.component;
        let mut rows = StateTx::new(state);
        c.tables.clone().flush(&mut rows);
        let (head, kv, blobs) = (&c.head, &c.kv, &c.blobs.records);
        self.edited |= rows.digest() != StateDigest::default().to_bytes()
            || (self.left.as_ref()).is_some_and(|l| l.0 != *head || l.1 != *kv || l.2 != *blobs)
            || machine.idem_limits != Limits::default();
    }

    pub(super) fn after(&mut self, machine: &AppMachine) {
        let c = &machine.state.component;
        self.left = Some((c.head.clone(), c.kv.clone(), c.blobs.records.clone()));
    }

    /// `cmd` applied at `index` in a batch of its own, which moved the digest by `moved`.
    pub(super) fn push(&mut self, index: u64, cmd: &[u8], moved: [u8; 32]) {
        self.push_after(index, cmd, StateDigest::default().to_bytes(), moved);
    }

    /// `cmd` applied at `index` in a batch that had moved the digest by `before`, and by `after`
    /// with it.
    pub(super) fn push_after(&mut self, index: u64, cmd: &[u8], before: [u8; 32], after: [u8; 32]) {
        let last = self.entries.last();
        self.out_of_order |= last.is_some_and(|(at, ..)| *at >= index);
        let digest = last.map_or_else(StateDigest::default, |(.., d)| *d);
        let moved = StateDigest::from_bytes(&after).minus(StateDigest::from_bytes(&before));
        (self.entries).push((index, cmd.to_vec(), digest.plus(moved)));
    }

    /// The log from its first index, a blank entry at each a test left out.
    pub(super) fn whole(&self) -> Vec<calimero_log::types::Entry> {
        let mut next = 0;
        let mut out = Vec::new();
        for (index, cmd, _) in &self.entries {
            out.extend((next..*index).map(|i| calimero_log::testing::entry(1, i, None)));
            out.push(calimero_log::testing::entry(1, *index, Some(cmd.clone())));
            next = index + 1;
        }
        out
    }
}

fn digest_of(rows: &[(Vec<u8>, Vec<u8>)]) -> StateDigest {
    let row = |d: StateDigest, (k, v): &(Vec<u8>, Vec<u8>)| d.plus(StateDigest::of_row(k, v));
    rows.iter().fold(StateDigest::default(), row)
}

fn rows_of(state: &GroupState) -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut out = Vec::new();
    let each = |k: &[u8], v: &[u8]| {
        out.push((k.to_vec(), v.to_vec()));
        Ok(true)
    };
    state.scan(&[], each).unwrap();
    out
}

fn replay(dir: &tempfile::TempDir) -> Replay<AppMachine> {
    Replay::new(
        dir.path(),
        &[7; 32],
        5,
        AppMachine::new("app".into()),
        REPLAY_MEMORY,
    )
    .unwrap()
}

/// Whether the rig's rows come from its log alone: a test may write rows or set limits of its
/// own, and those no replay can know of.
fn from_its_log_alone(r: &Rig, rows: &[(Vec<u8>, Vec<u8>)]) -> bool {
    let logged = r.log.entries.last().map(|(.., d)| *d);
    !r.log.out_of_order && !r.log.edited && logged == Some(digest_of(rows))
}

/// Replays the first half into a full copy, and the rest on top of that copy in small batches.
fn assert_replays(r: &Rig) {
    let live = state_rows(r);
    if !from_its_log_alone(r, &live) {
        return;
    }
    let log = r.log.whole();
    let (first, rest) = log.split_at(log.len().div_ceil(2));
    let dirs = [tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap()];
    let mut half = replay(&dirs[0]);
    half.apply(first.to_vec()).unwrap();
    let (last, digest) = half.stands_at().unwrap();
    let at = last.unwrap().index;
    let known = r.log.entries.iter().rfind(|(index, ..)| *index <= at);
    assert_eq!(
        digest,
        known.map_or_else(StateDigest::default, |(.., d)| *d),
        "the state replayed to entry {at} is not the app's there"
    );
    // An app of no rows yet has no copy to start from.
    let mut whole = if digest == StateDigest::default() {
        half
    } else {
        let mut copy = CopyWriter::new(Vec::new(), &[7; 32], b"half", |_| false).unwrap();
        for (k, v) in rows_of(&half.state()) {
            copy.row(&k, &v).unwrap();
        }
        let (copy, wrote) = copy.finish().unwrap();
        let mut whole = replay(&dirs[1]);
        let from = std::io::Cursor::new(&copy);
        whole
            .load_copy(from, &[7; 32], b"half", wrote.bytes, last.unwrap(), digest)
            .unwrap();
        whole
    };
    for batch in rest.chunks(3) {
        whole.apply(batch.to_vec()).unwrap();
    }
    assert!(
        rows_of(&whole.state()) == live,
        "the replayed rows are not the app's"
    );
}

impl Drop for Rig {
    fn drop(&mut self) {
        if !std::thread::panicking() {
            assert_replays(self);
        }
    }
}

const KINDS: usize = 22;

/// A new kind of entry gets the next number here, and an entry in
/// [`every_kind_of_entry_is_replayed`].
fn kind(cmd: &ComponentCmd) -> usize {
    match cmd {
        ComponentCmd::Init { .. } => 0,
        ComponentCmd::Call(_) => 1,
        ComponentCmd::Tick(_) => 2,
        ComponentCmd::Upgrade { .. } => 3,
        ComponentCmd::File { .. } => 4,
        ComponentCmd::BytesEgress { .. } => 5,
        ComponentCmd::Egressed { .. } => 6,
        ComponentCmd::Exported { .. } => 7,
        ComponentCmd::SecretSet { .. } => 8,
        ComponentCmd::SecretClear { .. } => 9,
        ComponentCmd::Barrier => 10,
        ComponentCmd::ActionEnd { .. } => 11,
        ComponentCmd::UnloggedRun { .. } => 12,
        ComponentCmd::XcallDone { .. } => 13,
        ComponentCmd::JobDeliveryDone { .. } => 14,
        ComponentCmd::JobCancel { .. } => 15,
        ComponentCmd::JobsTransferred { .. } => 16,
        ComponentCmd::Restored { .. } => 17,
        ComponentCmd::BlobsCollected { .. } => 18,
        ComponentCmd::Sweep { .. } => 19,
        ComponentCmd::ComputeAttempt(_) => 20,
        ComponentCmd::ComputeFinal(_) => 21,
    }
}

/// The kinds of the entries of `r` that changed its state; a barrier never does.
fn kinds_that_applied(r: &Rig) -> BTreeSet<usize> {
    assert!(from_its_log_alone(r, &state_rows(r)), "it is not replayed");
    let mut before = StateDigest::default();
    let mut kinds = BTreeSet::new();
    for (_, cmd, digest) in &r.log.entries {
        let cmd = crate::component::decode_entry(cmd).unwrap();
        if before != *digest || matches!(cmd, ComponentCmd::Barrier) {
            let _new = kinds.insert(kind(&cmd));
        }
        before = *digest;
    }
    kinds
}

fn of_the_host() -> Vec<ComponentCmd> {
    let usage = RunUsage {
        fuel: 40,
        wall_ms: 2,
        writes: 1,
        bytes_written: 0,
        events: 0,
        call_units: 5,
    };
    let file = || vec![fid(INPUT)];
    let by = || "account:alice".to_owned();
    vec![
        ComponentCmd::BytesEgress {
            on: true,
            by: by(),
            epoch: 0,
            ts_ms: 3,
        },
        ComponentCmd::Egressed {
            refs: file(),
            by: by(),
            bytes: 4,
            ts_ms: 4,
        },
        ComponentCmd::Exported {
            ref_count: 1,
            refs: file(),
            whole: false,
            by: by(),
            bytes: 4,
            ts_ms: 5,
        },
        ComponentCmd::SecretSet {
            name: "A".into(),
            secret: InstanceSecret {
                value: SecretValue("v".into()),
                fingerprint: SecretValue("v".into()).fingerprint(),
                set_by: by(),
                set_at: 1,
            },
        },
        ComponentCmd::SecretClear { name: "A".into() },
        ComponentCmd::Barrier,
        ComponentCmd::UnloggedRun { ts_ms: 6, usage },
        ComponentCmd::ActionEnd {
            id: "a1".into(),
            failed: None,
            retry: false,
            ts_ms: 7,
            attempt: None,
            usage: None,
        },
        ComponentCmd::XcallDone {
            seq: 0,
            dead: Some("the target app does not exist".into()),
            ts_ms: 8,
        },
        ComponentCmd::Restored { from_index: 7 },
        // Past the file's time: its bytes wait to be collected, and then are.
        ComponentCmd::Sweep {
            ts_ms: BLOB_IDLE_MS + 9,
        },
        ComponentCmd::BlobsCollected { ids: file() },
    ]
}

/// Logs that hold every kind of entry between them, each changing the state.
pub(super) fn every_kind() -> Vec<World> {
    let mut all = Vec::new();

    let mut w = World::new();
    let xcall = XcallOut {
        refs: Vec::new(),
        app: "no-such-app".into(),
        method: "set".into(),
        args: json!({}),
        on_behalf_of: None,
        declared: None,
        budget: None,
    };
    let action = ActionOut {
        id: "a1".into(),
        method: "work".into(),
        args: json!({}),
    };
    let base = w.last;
    let _a = w.push_bytes(&sending(base, vec![xcall], vec![action]));
    let base = w.last;
    let _a = w.push_bytes(&tick(base, 1_000, Status::Ok, vec![super::w("t", "1")]));
    for cmd in of_the_host() {
        let _a = w.push(&cmd);
    }
    all.push(w);

    let mut w = World::new();
    w.start("r1");
    let _a = w.assign("r1", &job_key(1));
    let done = w.done("r1", &job_key(1));
    let _a = w.finish(done);
    all.push(w);

    let (mut w, _file) = super::job_deliveries::queued();
    let _a = w.push(&ComponentCmd::JobDeliveryDone {
        job: "j0-1-0".into(),
        index: 0,
        code: crate::component::job_deliveries::FILE_GONE.into(),
        ts_ms: 9,
    });
    all.push(w);

    for end in [
        ComponentCmd::JobCancel {
            job: "j0-1-0".into(),
            ts_ms: 9,
        },
        ComponentCmd::JobsTransferred {
            owner: "carol".into(),
            ts_ms: 9,
        },
    ] {
        let mut w = submitted(None);
        let _a = w.push(&end);
        all.push(w);
    }
    all
}

/// ... and each is replayed as its rig here goes.
#[test]
fn every_kind_of_entry_is_replayed() {
    let logs = every_kind();
    let seen = logs.iter().flat_map(|w| kinds_that_applied(&w.r));
    assert_eq!(seen.collect::<BTreeSet<_>>(), (0..KINDS).collect());
}

/// The check every rig ends with fails for an entry left out of the log.
#[test]
#[should_panic(expected = "is not the app's there")]
fn a_replay_that_lacks_an_entry_is_noticed() {
    let mut r = Rig::new();
    let _i = r.apply(1, &init(0));
    let _a = r.apply(2, &call(1, None, vec![super::w("k", "v")]));
    let _a = r.apply(3, &call(2, None, vec![super::w("k", "w")]));
    let _a = r.apply(4, &call(3, None, vec![super::w("l", "w")]));
    r.log.entries[1].1 = crate::component::encode_entry(&ComponentCmd::Barrier);
}
