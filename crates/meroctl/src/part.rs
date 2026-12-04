//! A file written whole or not at all: `<target>.part`, moved onto the target once complete.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

use eyre::WrapErr;
use tokio::fs::File;
use tokio::io::AsyncWriteExt;

/// A download in progress: written to `<target>.part`, moved onto the target by [`Part::commit`],
/// and removed when dropped first, so a failed download leaves the target as it was.
struct Part {
    file: File,
    part: Option<PathBuf>,
}

impl Part {
    async fn create(target: &Path) -> eyre::Result<Self> {
        let mut name = OsString::from(target.as_os_str());
        name.push(".part");
        let part = PathBuf::from(name);
        // Drop a stale `.part` (or a link planted there) so O_EXCL creates a fresh private file.
        if std::fs::symlink_metadata(&part).is_ok() {
            std::fs::remove_file(&part).wrap_err_with(|| part.display().to_string())?;
        }
        let file = calimero_utils_fs::create_owner_only(&part)
            .map(File::from_std)
            .wrap_err_with(|| part.display().to_string())?;
        Ok(Self {
            file,
            part: Some(part),
        })
    }

    async fn commit(mut self, target: &Path) -> eyre::Result<()> {
        self.file.flush().await?;
        let part = self.part.take().expect("committed once");
        tokio::fs::rename(&part, target)
            .await
            .wrap_err_with(|| target.display().to_string())
    }
}

impl Drop for Part {
    fn drop(&mut self) {
        if let Some(part) = &self.part {
            let _gone = std::fs::remove_file(part);
        }
    }
}

/// Fills a new file from `fetch` and puts it at `target` only when `fetch` succeeded; on an error
/// `target` is as it was and nothing is left beside it.
pub async fn write_atomically<T>(
    target: &Path,
    fetch: impl AsyncFnOnce(&mut File) -> eyre::Result<T>,
) -> eyre::Result<T> {
    let mut part = Part::create(target).await?;
    let done = fetch(&mut part.file).await?;
    part.commit(target).await?;
    Ok(done)
}

#[cfg(test)]
mod tests;
