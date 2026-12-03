//! `search.query`: a view's query of the node's full-text index of its app.

use super::HostCore;
use crate::fuel::{
    FUEL_PER_SEARCH_BYTE, FUEL_PER_SEARCH_HIT, FUEL_PER_SEARCH_MATCH, FUEL_SEARCH_QUERY,
    SEARCH_TOO_MANY,
};
use crate::read_set::table_records;
use crate::search::{SearchPage, SearchQuery, MAX_SEARCH_LIMIT, MAX_SEARCH_QUERY_BYTES};
use crate::state::GENERATION;
use crate::types::{HostDenied, InvocationKind};

impl HostCore {
    /// Queries a table's full-text index: views only, the index brought up to the state the
    /// view reads. A limit of 0 or past [`MAX_SEARCH_LIMIT`], a query over
    /// [`MAX_SEARCH_QUERY_BYTES`], a search past the request's budget and the index's own
    /// refusal are the WIT result's error. A search that runs owes fuel for the documents
    /// it matched and the hits it returned.
    pub fn search_query(
        &mut self,
        query: &SearchQuery,
    ) -> Result<Result<SearchPage, String>, HostDenied> {
        self.burn_bytes(query.table.len().saturating_add(query.text.len()));
        if self.inv.kind != InvocationKind::View {
            return Err(self.denied("search"));
        }
        // The hits depend on every record of the table.
        self.note(|set| {
            let (start, end) = table_records(GENERATION, &query.table);
            set.range(start, end);
        });
        if query.limit == 0 || query.limit > MAX_SEARCH_LIMIT {
            return Ok(Err(format!("limit must be 1 to {MAX_SEARCH_LIMIT}")));
        }
        if query.text.len() > MAX_SEARCH_QUERY_BYTES {
            return Ok(Err(format!(
                "a query is at most {MAX_SEARCH_QUERY_BYTES} bytes"
            )));
        }
        if !self.searches.take() {
            return Ok(Err(SEARCH_TOO_MANY.to_owned()));
        }
        let page = self.search.query(query);
        self.burn(page.as_ref().map_or(FUEL_SEARCH_QUERY, search_fuel));
        Ok(page)
    }
}

/// What a search that ran owes: the query, plus its matches, hits and the hits' bytes.
fn search_fuel(page: &SearchPage) -> u64 {
    let bytes = page.hits.iter().fold(0usize, |n, h| {
        n.saturating_add(h.key.len())
            .saturating_add(h.snippet.len())
    });
    FUEL_SEARCH_QUERY
        .saturating_add(FUEL_PER_SEARCH_MATCH.saturating_mul(page.total))
        .saturating_add(FUEL_PER_SEARCH_HIT.saturating_mul(page.hits.len() as u64))
        .saturating_add(FUEL_PER_SEARCH_BYTE.saturating_mul(bytes as u64))
}
