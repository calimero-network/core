//! `crypto.sign` and `crypto.verify`: HMAC-SHA256 under the app's key.

use ring::hmac;

use super::HostCore;
use crate::types::{HostDenied, InvocationKind};
use crate::xcall::MAX_SYNC_XCALL_ARGS_BYTES;

/// The most data one `crypto.sign` or `crypto.verify` takes.
pub const MAX_CRYPTO_DATA_BYTES: usize = MAX_SYNC_XCALL_ARGS_BYTES;
pub const CRYPTO_DATA_TOO_LARGE: &str = "data too large";

impl HostCore {
    /// HMAC-SHA256 of `data` under the app's key, so any node of the cluster can verify it.
    /// Calls, views, timers and actions (`HostDenied` in a migration, a compute run and a
    /// host without a key); data over [`MAX_CRYPTO_DATA_BYTES`] is the WIT result's error.
    pub fn crypto_sign(&mut self, data: &[u8]) -> Result<Result<Vec<u8>, String>, HostDenied> {
        let Some(key) = self.mac_key_for("crypto.sign", data.len())? else {
            return Ok(Err(CRYPTO_DATA_TOO_LARGE.to_owned()));
        };
        Ok(Ok(hmac::sign(&key, data).as_ref().to_vec()))
    }

    /// Whether `tag` is the tag of `data` under the app's key, compared in constant time.
    /// Allowed and refused as [`Self::crypto_sign`] is.
    pub fn crypto_verify(
        &mut self,
        data: &[u8],
        tag: &[u8],
    ) -> Result<Result<bool, String>, HostDenied> {
        self.burn_bytes(tag.len());
        let Some(key) = self.mac_key_for("crypto.verify", data.len())? else {
            return Ok(Err(CRYPTO_DATA_TOO_LARGE.to_owned()));
        };
        Ok(Ok(hmac::verify(&key, data, tag).is_ok()))
    }

    /// The app's key for a call handed `bytes` of data, which it pays for first; `None` when `bytes`
    /// is over [`MAX_CRYPTO_DATA_BYTES`].
    fn mac_key_for(&mut self, what: &str, bytes: usize) -> Result<Option<hmac::Key>, HostDenied> {
        self.burn_bytes(bytes);
        let Some(key) = &self.mac_key else {
            return Err(self.denied(what));
        };
        if self.inv.kind == InvocationKind::Migrate || self.inv.compute.is_some() {
            return Err(self.denied(what));
        }
        Ok((bytes <= MAX_CRYPTO_DATA_BYTES).then(|| key.clone()))
    }
}
