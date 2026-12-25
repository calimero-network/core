//! What this process last stored, or found good, of each group, so a pass over an idle group seals and writes
//! nothing. Nothing else counts, never a file found in the directory: a cluster founded
//! again, or an app restored into a new group, starts at a low index beside files at higher ones.
//!
//! Spec: [Backups](https://calimero-network.github.io/core/protocol/operator/#backups)

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use crate::backup::{stamp, FileStamp};

/// By directory and subject.
#[derive(Default)]
pub(crate) struct LastWritten(Mutex<HashMap<PathBuf, Written>>);

#[derive(Clone)]
struct Written {
    group: u64,
    index: u64,
    files: Vec<FileStamp>,
}

impl LastWritten {
    /// Whether `group` was stored under `subject` at exactly `index`, every file of it still as
    /// it was written.
    pub(crate) fn holds(&self, subject: &Path, group: u64, index: u64) -> bool {
        // Not under the lock: a disk that hangs here holds up no other group's note.
        let last = self.lock().get(subject).cloned();
        last.is_some_and(|w| {
            let as_written = |f: &FileStamp| stamp(f.0.clone()).as_ref() == Some(f);
            w.group == group && w.index == index && w.files.iter().all(as_written)
        })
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
        };
        let _earlier = self.lock().insert(subject, written);
    }

    /// What was stored does not open.
    pub(crate) fn forget(&self, subject: &Path) {
        let _last = self.lock().remove(subject);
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
        let holds = |group, index| last.holds(&subject, group, index);
        assert!(!holds(7, 5), "nothing written");
        store(7, 5);
        assert!(holds(7, 5) && !holds(7, 4) && !holds(7, 6));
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
        last.forget(&subject);
        assert!(!holds(8, 1), "its state was replaced");
    }

    #[test]
    fn another_process_s_files_do_not_count() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("a");
        std::fs::write(&file, "rows").unwrap();
        let before = LastWritten::default();
        before.note(dir.path().to_owned(), 1, 100_000, vec![file]);
        assert!(before.holds(dir.path(), 1, 100_000));
        assert!(!LastWritten::default().holds(dir.path(), 1, 100_000));
    }
}
