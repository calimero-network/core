//! Small helpers every module of the crate shares: file locks, TOML files and the error for a
//! Rust tool that is not installed.

use std::fs::{File, OpenOptions};
use std::io::{Error as IoError, ErrorKind};
use std::path::Path;

use eyre::{eyre, Report, Result as EyreResult, WrapErr};

use crate::cargo::TARGET;

/// Opens `path` (creating it) and takes an exclusive lock on it, across threads and
/// processes. The lock is released when the returned file is dropped.
pub(crate) fn lock_exclusive(path: &Path) -> EyreResult<File> {
    let file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path)
        .wrap_err_with(|| format!("opening {}", path.display()))?;
    file.lock()
        .wrap_err_with(|| format!("locking {}", path.display()))?;
    Ok(file)
}

/// The TOML document at `path`.
pub(crate) fn read_toml(path: &Path) -> EyreResult<toml::Table> {
    let text =
        std::fs::read_to_string(path).wrap_err_with(|| format!("reading {}", path.display()))?;
    text.parse()
        .wrap_err_with(|| format!("parsing {}", path.display()))
}

/// Writes `bytes` to `path`, naming the path in the error.
pub(crate) fn write_file(path: &Path, bytes: impl AsRef<[u8]>) -> EyreResult<()> {
    std::fs::write(path, bytes).wrap_err_with(|| format!("writing {}", path.display()))
}

/// The error for a Rust tool (`cargo`, `rustc`) that could not be started: it names the tool
/// and how to install it, rather than the OS's bare "No such file or directory".
pub(crate) fn missing_tool(tool: &str, e: IoError) -> Report {
    if e.kind() == ErrorKind::NotFound {
        eyre!(
            "{tool} not found: building an app needs Rust (https://rustup.rs) on PATH, \
             with `rustup target add {TARGET}`"
        )
    } else {
        eyre!("running {tool}: {e}")
    }
}
