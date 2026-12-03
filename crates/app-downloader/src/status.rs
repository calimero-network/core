//! A registry answer that is neither the artifact nor `404`.

use std::fmt;

use calimero_primitives::utils::loggable_url;
use reqwest::StatusCode;
use url::Url;

/// Carried inside the `eyre::Report` that [`HttpRegistry::fetch`] returns, so
/// a caller can `downcast_ref` it and act on the status, for example retry a
/// `401`/`403` with a credential.
///
/// [`HttpRegistry::fetch`]: crate::HttpRegistry::fetch
#[derive(Debug)]
pub struct RegistryStatus {
    pub status: StatusCode,
    pub url: Url,
    /// The `error` field of a JSON body `{ "error": "..." }`, when the
    /// registry sent one.
    pub error: Option<String>,
}

impl fmt::Display for RegistryStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let url = loggable_url(&self.url);
        write!(f, "registry returned HTTP {} for {url}", self.status)
    }
}

impl std::error::Error for RegistryStatus {}
