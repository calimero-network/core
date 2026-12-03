//! `blobs.*`: what a run may know and share of its app's blobs, and the check that a stored
//! value refers only to blobs the app holds.
//! Spec: [Blobs](https://calimero-network.github.io/core/protocol/blobs/).

use super::HostCore;
use crate::blobs::{blob_refs, parse_blob_id, MAX_GRANT_TTL_SECS};
use crate::read_set::ReadSet;
use crate::types::{BlobInfo, HostDenied, InvocationKind};

impl HostCore {
    /// A blob's metadata, if it is one of the app's blobs or a sealed file the provider
    /// holds or this run finished (with an empty `mime`); `None` for any other id.
    /// Every kind but actions (which read through views) and migrations.
    pub fn blobs_info(&self, id: &str) -> Result<Option<BlobInfo>, HostDenied> {
        self.note(ReadSet::blobs);
        self.burn_bytes(id.len());
        self.may_use_blobs("blobs.info")?;
        let blob = parse_blob_id(id).and_then(|id| self.blobs.info(&id));
        Ok(blob.or_else(|| {
            self.file_info(id).map(|f| BlobInfo {
                size: f.size,
                sha256: f.sha256,
                mime: String::new(),
            })
        }))
    }

    /// A download grant for one of the app's blobs, valid for `ttl_seconds` (1 to
    /// [`MAX_GRANT_TTL_SECS`]) from the run's wall clock. An unknown blob or a TTL out of
    /// range, a sealed file (only the app's code reads those), or a published blob outside a
    /// logged write, is refused: the WIT result has no error case.
    pub fn blobs_grant(&mut self, id: &str, ttl_seconds: u32) -> Result<String, HostDenied> {
        self.burn_bytes(id.len());
        self.may_use_blobs("blobs.grant")?;
        if ttl_seconds == 0 || ttl_seconds > MAX_GRANT_TTL_SECS {
            return Err(HostDenied::new("grant ttl out of range"));
        }
        if self.file_info(id).is_some() {
            return Err(HostDenied::new("a sealed file cannot be granted"));
        }
        let Some(id) = parse_blob_id(id).filter(|id| self.blobs.info(id).is_some()) else {
            return Err(HostDenied::new("unknown blob"));
        };
        if self.blobs.published(&id) && !self.is_logged_write() {
            return Err(self.denied("blobs.grant of a published blob"));
        }
        let expires_ms = self
            .wall_ms()
            .saturating_add(u64::from(ttl_seconds).saturating_mul(1_000));
        Ok(self.blobs.grant(&id, expires_ms))
    }

    /// Blobs are read by every kind but actions and migrations.
    fn may_use_blobs(&self, what: &str) -> Result<(), HostDenied> {
        if matches!(
            self.inv.kind,
            InvocationKind::Action | InvocationKind::Migrate
        ) {
            return Err(self.denied(what));
        }
        Ok(())
    }

    /// A value may refer only to blobs the app holds, sealed files the provider holds or
    /// this run finished, and blobs this run published: retention follows the references,
    /// so one to anything else would keep nothing alive.
    pub(super) fn check_blob_refs(&self, value: &[u8]) -> Result<(), HostDenied> {
        let unknown = |id: &[u8; 32]| {
            let hex = hex::encode(id);
            self.blobs.info(id).is_none()
                && self.file_info(&hex).is_none()
                && !self.files.published(&hex)
        };
        if blob_refs(value).iter().any(unknown) {
            return Err(HostDenied::new("unknown blob"));
        }
        Ok(())
    }
}
