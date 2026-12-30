//! An app's records read from the node's database instead of a copy of them all in memory
//! (`merod run --records-on-disk`).
//!
//! Spec: [Records on disk](https://calimero-network.github.io/core/protocol/storage/#records-on-disk)

use calimero_app_host as host;
use calimero_log::records::{RecordsError, RecordsView};

use crate::app::rows;

/// The `calimero_log::Config::ordered_tags` of a node that reads apps' records from disk.
pub const ON_DISK: &[u8] = &[rows::CKV];

/// What the tests' nodes keep in order: `CALIMERO_TEST_RECORDS_ON_DISK=1` runs them on disk.
#[cfg(any(test, feature = "testing"))]
#[must_use]
pub fn as_tested() -> &'static [u8] {
    match std::env::var("CALIMERO_TEST_RECORDS_ON_DISK").as_deref() {
        Ok("1") => ON_DISK,
        _ => &[],
    }
}

/// An app's records as they were when a run began.
pub(super) struct DiskRecords(pub(super) RecordsView);

impl DiskRecords {
    fn fault(&self, e: &RecordsError) -> host::ReadFault {
        if matches!(e, RecordsError::NotCached) {
            return host::ReadFault::NotCached;
        }
        tracing::error!(view = ?self.0, error = %e, "a run could not read its app's records");
        host::ReadFault::Failed
    }
}

impl host::StateView for DiskRecords {
    fn get(&self, key: &[u8], cached: bool) -> Result<Option<Vec<u8>>, host::ReadFault> {
        self.0.get(key, cached).map_err(|e| self.fault(&e))
    }

    fn range<'s>(
        &'s self,
        start: &[u8],
        end: &[u8],
        reverse: bool,
        cached: bool,
    ) -> host::Entries<'s> {
        match self.0.range(start, end, reverse, cached) {
            Ok(rows) => Box::new(rows.map(|row| row.map_err(|e| self.fault(&e)))),
            Err(e) => Box::new(std::iter::once(Err(self.fault(&e)))),
        }
    }
}
