//! What a call's run read, so its entry can follow other calls that ran beside it
//! (`calimero_log::Group::propose_parallel`): every key `StateView::get` answered and every
//! range `StateView::range` yielded, recorded as the run reads them, and checked again on the
//! state the entry will follow. A run that reads the same answers there would run the same
//! there (a guest sees nothing of the state but these, its own invocation and the applied
//! index, which `Reads::index` notes), so its entry is logged on that state as it is.
//! Spec: [Parallel runs within one app](https://calimero-network.github.io/core/protocol/write-path/#parallel-runs-within-one-app)

use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, PoisonError};

use calimero_app_host::{KeyValue, StateView};
use sha2::{Digest, Sha256};

/// A value as a read saw it: its hash, or absent.
type Seen = Option<[u8; 32]>;

fn seen(value: Option<&[u8]>) -> Seen {
    value.map(|v| Sha256::digest(v).into())
}

/// One `StateView::range` a run read: its bounds and what it yielded, in order.
struct RangeRead {
    start: Vec<u8>,
    end: Vec<u8>,
    reverse: bool,
    /// The entries the run took, by key and value hash.
    yielded: Vec<(Vec<u8>, [u8; 32])>,
    /// Whether the run read past the last entry (the iterator answered `None`).
    ended: bool,
}

/// Everything a run read from its state.
#[derive(Default)]
struct Log {
    keys: Vec<(Vec<u8>, Seen)>,
    ranges: Vec<RangeRead>,
}

/// A run's reads, shared by the view that records them and the build that checks them.
pub(crate) struct Reads {
    log: Mutex<Log>,
    /// Set when the guest read the applied index (`env::applied_index`).
    pub(crate) index: Arc<AtomicBool>,
}

impl Reads {
    /// `state` as the run sees it, recording what it reads into a new `Reads`.
    pub(crate) fn record(state: Arc<dyn StateView>) -> (Arc<dyn StateView>, Arc<Self>) {
        let reads = Arc::new(Self {
            log: Mutex::new(Log::default()),
            index: Arc::new(AtomicBool::new(false)),
        });
        let view = Arc::new(Recorded {
            inner: state,
            reads: Arc::clone(&reads),
        });
        (view, reads)
    }

    fn log(&self) -> std::sync::MutexGuard<'_, Log> {
        self.log.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether `state` answers every read the run made as the run's own state did.
    pub(crate) fn hold_on(&self, state: &dyn StateView) -> bool {
        let log = self.log();
        let keys = log
            .keys
            .iter()
            .all(|(key, was)| seen(state.get(key).as_deref()) == *was);
        keys && log.ranges.iter().all(|r| {
            let mut now = state.range(&r.start, &r.end, r.reverse);
            let same = r.yielded.iter().all(|(key, hash)| {
                now.next()
                    .is_some_and(|(k, v)| k == *key && seen(Some(&v)) == Some(*hash))
            });
            same && (!r.ended || now.next().is_none())
        })
    }
}

/// A state view that records what it answers.
struct Recorded {
    inner: Arc<dyn StateView>,
    reads: Arc<Reads>,
}

impl StateView for Recorded {
    fn get(&self, key: &[u8]) -> Option<Vec<u8>> {
        let value = self.inner.get(key);
        self.reads
            .log()
            .keys
            .push((key.to_vec(), seen(value.as_deref())));
        value
    }

    fn range<'s>(
        &'s self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
    ) -> Box<dyn Iterator<Item = KeyValue> + 's> {
        let at = {
            let mut log = self.reads.log();
            log.ranges.push(RangeRead {
                start: start.to_vec(),
                end: end.to_vec(),
                reverse,
                yielded: Vec::new(),
                ended: false,
            });
            log.ranges.len() - 1
        };
        Box::new(RecordedRange {
            inner: self.inner.range(start, end, reverse),
            reads: &self.reads,
            at,
        })
    }
}

/// A range of a [`Recorded`] view, recording each entry as the run takes it.
struct RecordedRange<'s> {
    inner: Box<dyn Iterator<Item = KeyValue> + 's>,
    reads: &'s Reads,
    at: usize,
}

impl Iterator for RecordedRange<'_> {
    type Item = KeyValue;

    fn next(&mut self) -> Option<KeyValue> {
        let next = self.inner.next();
        let mut log = self.reads.log();
        let Some(range) = log.ranges.get_mut(self.at) else {
            return next;
        };
        match &next {
            Some((k, v)) => range.yielded.push((k.clone(), Sha256::digest(v).into())),
            None => range.ended = true,
        }
        next
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;

    fn state(rows: &[(&str, &str)]) -> BTreeMap<Vec<u8>, Vec<u8>> {
        rows.iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v.as_bytes().to_vec()))
            .collect()
    }

    #[test]
    fn a_read_key_that_changed_or_appeared_fails_the_check() {
        let before = state(&[("a", "1")]);
        let (view, reads) = Reads::record(Arc::new(before.clone()));
        assert_eq!(view.get(b"a"), Some(b"1".to_vec()));
        assert_eq!(view.get(b"b"), None);
        assert!(reads.hold_on(&before));
        assert!(reads.hold_on(&state(&[("a", "1"), ("c", "3")])));
        assert!(!reads.hold_on(&state(&[("a", "2")])));
        assert!(!reads.hold_on(&state(&[("a", "1"), ("b", "2")])));
    }

    #[test]
    fn a_range_holds_while_what_it_took_is_unchanged() {
        let before = state(&[("a", "1"), ("b", "2"), ("c", "3")]);
        let (view, reads) = Reads::record(Arc::new(before.clone()));
        // Takes two of the three: an entry past them may change.
        let took: Vec<_> = view.range(b"a", b"", false).take(2).collect();
        assert_eq!(took.len(), 2);
        assert!(reads.hold_on(&state(&[("a", "1"), ("b", "2"), ("d", "4")])));
        // An entry inserted within what it took, or one it took changed, fails.
        assert!(!reads.hold_on(&state(&[("a", "1"), ("aa", "0"), ("b", "2")])));
        assert!(!reads.hold_on(&state(&[("a", "1"), ("b", "9")])));
    }

    #[test]
    fn a_range_read_to_its_end_fails_on_an_entry_added_after() {
        let before = state(&[("a", "1")]);
        let (view, reads) = Reads::record(Arc::new(before.clone()));
        assert_eq!(view.range(b"a", b"z", false).count(), 1);
        assert!(reads.hold_on(&before));
        assert!(!reads.hold_on(&state(&[("a", "1"), ("b", "2")])));
        // Outside its bounds, nothing it read.
        assert!(reads.hold_on(&state(&[("a", "1"), ("z", "2")])));
    }
}
