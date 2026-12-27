//! What this process last stored, or found good, of each group, so a pass over an idle group seals and writes
//! nothing. Nothing else counts, never a file found in the directory: a cluster founded
//! again, or an app restored into a new group, starts at a low index beside files at higher ones.
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/operator/#backups)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use crate::backup::{stamp, FileStamp, RELIST_AFTER};

/// By directory and subject.
#[derive(Default)]
pub(crate) struct LastWritten(Mutex<HashMap<PathBuf, Written>>);

#[derive(Clone)]
struct Written {
    group: u64,
    index: u64,
    /// The stored file first.
    files: Vec<FileStamp>,
    /// When it was last found good: unchanged, it is not read again for a while.
    opened: Option<Instant>,
}

impl LastWritten {
    /// The index `group` was stored at under `subject`, if that is `since` or later and every file of
    /// it is still as it was written.
    pub(crate) fn holds(&self, subject: &Path, group: u64, since: u64) -> Option<u64> {
        // Not under the lock: a disk that hangs here holds up no other group's note.
        let last = self.lock().get(subject).cloned();
        let last = last.filter(|w| {
            let as_written = |f: &FileStamp| stamp(f.0.clone()).as_ref() == Some(f);
            w.group == group && w.index >= since && w.files.iter().all(as_written)
        });
        last.map(|w| w.index)
    }

    pub(crate) fn note(&self, subject: PathBuf, group: u64, index: u64, files: Vec<PathBuf>) {
        let files = files.into_iter().map(stamp);
        // One that is gone already: the next pass writes it again.
        let Some(files) = files.collect() else {
            return;
        };
        let written = Written {
            group,
            index,
            files,
            opened: None,
        };
        let _earlier = self.lock().insert(subject, written);
    }

    /// Forgets what was stored under `subject` if its file is `damaged`, or does not open
    /// (`opens`, asked by its name): the next pass then stores the group again, though it has not
    /// moved. Answers whether it did.
    pub(crate) fn recheck(
        &self,
        subject: &Path,
        damaged: Option<&str>,
        opens: impl FnOnce(&str) -> bool,
    ) -> bool {
        // Read without the lock, as in `holds`.
        let Some(last) = self.lock().get(subject).cloned() else {
            return false;
        };
        let name = last.files.first().and_then(|f| f.0.file_name()?.to_str());
        let lately = last.opened.is_some_and(|at| at.elapsed() < RELIST_AFTER);
        let good = name.is_some() && name != damaged && (lately || name.is_some_and(opens));
        let mut notes = self.lock();
        if !good {
            let _last = notes.remove(subject);
        } else if let Some(w) = notes.get_mut(subject).filter(|_| !lately) {
            w.opened = Some(Instant::now());
        }
        !good
    }

    fn lock(&self) -> MutexGuard<'_, HashMap<PathBuf, Written>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_group_counts_as_stored_while_its_files_are_as_written() {
        let dir = tempfile::tempdir().unwrap();
        let (file, manifest) = (dir.path().join("a"), dir.path().join("a.manifest"));
        let subject = dir.path().join("app");
        let last = LastWritten::default();
        let store = |group, index| {
            std::fs::write(&file, "rows").unwrap();
            std::fs::write(&manifest, "sealed").unwrap();
            last.note(
                subject.clone(),
                group,
                index,
                vec![file.clone(), manifest.clone()],
            );
        };
        let holds = |group, since| last.holds(&subject, group, since).is_some();
        assert!(!holds(7, 5), "nothing written");
        store(7, 5);
        assert!(holds(7, 5) && !holds(7, 6));
        assert_eq!(last.holds(&subject, 7, 4), Some(5));
        // Restored into a new group, which starts again.
        assert!(!holds(8, 1) && !holds(8, 5));
        store(8, 1);
        assert!(holds(8, 1) && !holds(7, 5));

        std::fs::write(&manifest, "torn").unwrap();
        assert!(!holds(8, 1), "its manifest changed");
        store(8, 1);
        std::fs::remove_file(&manifest).unwrap();
        assert!(!holds(8, 1), "its manifest is gone");
        store(8, 1);
        std::fs::remove_file(&file).unwrap();
        assert!(!holds(8, 1), "the file is gone");
        store(8, 1);
        assert!(last.recheck(&subject, None, |name| name != "a"));
        assert!(!holds(8, 1), "the file does not open");
    }

    #[test]
    fn a_file_found_good_is_not_read_again_for_a_while() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "rows").unwrap();
        let last = LastWritten::default();
        last.note(dir.path().to_owned(), 1, 5, vec![file]);
        assert!(!last.recheck(dir.path(), None, |_| true));
        let since = || last.lock()[dir.path()].opened.unwrap();
        let read = since();
        assert!(!last.recheck(dir.path(), Some("b"), |_| panic!("read again")));
        assert_eq!(since(), read, "not read, so no newer");
        assert!(last.holds(dir.path(), 1, 5).is_some());
        assert!(last.recheck(dir.path(), Some("a"), |_| panic!("read again")));
        assert!(
            last.holds(dir.path(), 1, 5).is_none(),
            "found damaged since"
        );

        last.note(dir.path().to_owned(), 1, 5, vec![dir.path().join("a")]);
        assert!(!last.recheck(dir.path(), None, |_| true));
        let mut notes = last.lock();
        *notes.get_mut(dir.path()).unwrap().opened.as_mut().unwrap() -= RELIST_AFTER;
        drop(notes);
        assert!(last.recheck(dir.path(), None, |_| false));
        assert!(
            last.holds(dir.path(), 1, 5).is_none(),
            "read again after a while"
        );
    }

    #[test]
    fn another_process_s_files_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "rows").unwrap();
        let before = LastWritten::default();
        before.note(dir.path().to_owned(), 1, 100_000, vec![file]);
        assert!(before.holds(dir.path(), 1, 100_000).is_some());
        assert!(LastWritten::default()
            .holds(dir.path(), 1, 100_000)
            .is_none());
    }
}
