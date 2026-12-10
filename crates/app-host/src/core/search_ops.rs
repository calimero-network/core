//! `search.query` and `search.query-any`: kept so components built against the search
//! interface still link; every query answers [`SEARCH_MOVED`].

use super::HostCore;

/// The answer to every search: full-text search lives in Confidential Docs now.
pub const SEARCH_MOVED: &str = "full-text search moved to Confidential Docs";

impl HostCore {
    /// Pays for the bytes handed in and answers [`SEARCH_MOVED`].
    pub fn search_query(&mut self, table: &str, text: &str) -> String {
        self.burn_bytes(table.len().saturating_add(text.len()));
        SEARCH_MOVED.to_owned()
    }
}
