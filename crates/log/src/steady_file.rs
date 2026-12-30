//! A file that reaches the disk as it is written.
//!
//! Spec: [Storage](https://calimero-network.github.io/core/protocol/storage/)

use std::fs::File;
use std::io::Write;
use std::path::Path;

/// How much of a large file may wait in memory for the disk.
pub(crate) const SYNC_EVERY_BYTES: u64 = 8 * 1024 * 1024;

/// A large file, synced after every 8 MiB. Synced only at its end, it would go to the disk at
/// once, and the log's own syncs, which heartbeats wait for, would queue behind it for seconds.
#[derive(Debug)]
pub struct SteadyFile {
    file: File,
    written: u64,
}

impl SteadyFile {
    /// A new file at `path`, in place of one that is there.
    ///
    /// # Errors
    /// It cannot be created.
    pub fn create(path: impl AsRef<Path>) -> std::io::Result<Self> {
        #[expect(
            clippy::disallowed_methods,
            reason = "the steady writes are this type's"
        )]
        let file = File::create(path)?;
        Ok(Self::after(file, 0))
    }

    /// `file`, which `written` bytes are in already.
    #[must_use]
    pub const fn after(file: File, written: u64) -> Self {
        Self { file, written }
    }

    /// Makes all of it durable.
    ///
    /// # Errors
    /// The disk refused.
    pub fn sync_all(&self) -> std::io::Result<()> {
        self.file.sync_all()
    }
}

impl Write for SteadyFile {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let wrote = self.file.write(bytes)?;
        let before = self.written;
        self.written += wrote as u64;
        if before / SYNC_EVERY_BYTES != self.written / SYNC_EVERY_BYTES {
            self.file.sync_data()?;
        }
        Ok(wrote)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.file.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `/dev/null` takes every write and refuses every sync, so a sync shows as an error.
    #[test]
    fn a_large_file_is_synced_as_it_is_written() {
        let mib = vec![0; 1024 * 1024];
        let synced_at = |written: u64| {
            let null = File::options().write(true).open("/dev/null").unwrap();
            let mut file = SteadyFile::after(null, written);
            (1..=20).find(|_| file.write_all(&mib).is_err())
        };
        assert_eq!(synced_at(0), Some(8));
        assert_eq!(synced_at(5 * 1024 * 1024), Some(3), "a file gone on with");
    }
}
