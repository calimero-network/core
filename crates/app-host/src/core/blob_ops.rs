//! The check that a stored value refers only to files the app holds.
//! Spec: [Blobs](https://calimero-network.github.io/core/protocol/blobs/).

use super::HostCore;
use crate::blobs::{blob_refs, may_hold_refs};
use crate::types::HostDenied;

/// The largest value an attempt (`HostCore::with_attempt`) decodes to find its references.
const LIGHT_DECODED_BYTES: usize = 64 * 1024;

impl HostCore {
    /// A value may refer only to sealed files the provider holds or this run finished:
    /// retention follows the references, so one to anything else would keep nothing alive.
    pub(super) fn check_blob_refs(&self, value: &[u8]) -> Result<(), HostDenied> {
        if value.len() > LIGHT_DECODED_BYTES && may_hold_refs(value) {
            self.begin_heavy_call()?;
        }
        let unknown = |id: &[u8; 32]| self.file_info(&hex::encode(id)).is_none();
        if blob_refs(value).iter().any(unknown) {
            return Err(HostDenied::new("unknown blob"));
        }
        Ok(())
    }
}
