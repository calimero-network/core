//! The kernel's TSM report interface: a TD asks the TDX module for a quote by
//! creating a directory under configfs, writing its report data and reading
//! the quote back.
//!
//! Follows the kernel's ABI document for `/sys/kernel/config/tsm/report`
//! (`Documentation/ABI/testing/configfs-tsm-report`): `inblob` takes the 64
//! bytes of report data, `outblob` returns the quote, and `generation` counts
//! writes, so a reader can tell that nobody changed the request between its
//! write and its read.
//!
//! Spec: [Generating quotes](https://calimero-network.github.io/core/protocol/tee-attestation/#generating-quotes).

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Where the kernel exposes TSM reports.
const REPORT_ROOT: &str = "/sys/kernel/config/tsm/report";
/// The provider a TDX guest's reports come from.
const TDX_PROVIDER: &str = "tdx_guest";

/// One report directory, removed when dropped.
struct Report(PathBuf);

impl Drop for Report {
    fn drop(&mut self) {
        // configfs removes the attribute files with the directory.
        drop(fs::remove_dir(&self.0));
    }
}

/// Ask the TDX module for a quote over `report_data`.
pub(super) fn create_tdx_quote(report_data: &[u8; 64]) -> Result<Vec<u8>, String> {
    create_in(Path::new(REPORT_ROOT), report_data)
}

/// [`create_tdx_quote`] under `root`, so a test can stand in for configfs.
pub(super) fn create_in(root: &Path, report_data: &[u8; 64]) -> Result<Vec<u8>, String> {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = format!(
        "calimero-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    );
    let dir = root.join(name);
    fs::create_dir(&dir).map_err(|err| {
        format!(
            "cannot create a TSM report under {} (is this a TDX guest with configfs mounted?): {err}",
            root.display()
        )
    })?;
    let report = Report(dir);

    let provider = read_text(&report.0, "provider")?;
    if provider != TDX_PROVIDER {
        return Err(format!(
            "the TSM provider is {provider:?}, not {TDX_PROVIDER:?}"
        ));
    }
    fs::write(report.0.join("inblob"), report_data)
        .map_err(|err| format!("cannot write the report data: {err}"))?;
    let written = generation(&report.0)?;
    let quote = fs::read(report.0.join("outblob"))
        .map_err(|err| format!("the TDX module gave no quote: {err}"))?;
    if generation(&report.0)? != written {
        return Err("the report request changed while its quote was read".to_owned());
    }
    if quote.is_empty() {
        return Err("the TDX module gave an empty quote".to_owned());
    }
    Ok(quote)
}

fn read_text(dir: &Path, attribute: &str) -> Result<String, String> {
    fs::read_to_string(dir.join(attribute))
        .map(|text| text.trim().to_owned())
        .map_err(|err| format!("cannot read the report's {attribute}: {err}"))
}

fn generation(dir: &Path) -> Result<u64, String> {
    let text = read_text(dir, "generation")?;
    text.parse()
        .map_err(|_| format!("the report's generation {text:?} is not a number"))
}

#[cfg(test)]
mod tests;
