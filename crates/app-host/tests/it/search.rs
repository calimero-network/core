//! Full-text search: views only, bounded queries and the per-request budget.

use std::sync::Arc;

use calimero_app_host::{
    InvocationKind, SearchHit, SearchHost, SearchMode, SearchPage, SearchQuery, MAX_SEARCH_LIMIT,
};

use crate::common::{base, core_for, inv};

#[test]
fn only_views_search_and_queries_are_bounded() {
    let state = base(&[]);
    let mut view = core_for(&state, &inv(InvocationKind::View)).with_search(Arc::new(OneHit));
    assert_eq!(
        view.search_query(&query(10, "eggs"))
            .unwrap()
            .unwrap()
            .total,
        1
    );
    assert!(view.search_query(&query(0, "eggs")).unwrap().is_err());
    assert!(view
        .search_query(&query(MAX_SEARCH_LIMIT + 1, "eggs"))
        .unwrap()
        .is_err());
    assert!(view
        .search_query(&query(10, &"x".repeat(257)))
        .unwrap()
        .is_err());
    for kind in [
        InvocationKind::Call,
        InvocationKind::Init,
        InvocationKind::Action,
    ] {
        let mut host = core_for(&state, &inv(kind)).with_search(Arc::new(OneHit));
        assert!(host.search_query(&query(10, "eggs")).is_err(), "{kind:?}");
    }
    // Without the node's index no table is searchable.
    let mut bare = core_for(&state, &inv(InvocationKind::View));
    assert!(bare.search_query(&query(10, "eggs")).unwrap().is_err());
}

/// A request makes at most `MAX_SEARCHES_PER_RUN` searches, across its run and the views
/// its xcalls reach, and each one owes fuel for the documents it matched and the hits it
/// returned.
#[test]
fn searches_are_capped_per_run_and_owe_fuel() {
    let state = base(&[]);
    let mut view = core_for(&state, &inv(InvocationKind::View)).with_search(Arc::new(OneHit));
    for _ in 0..calimero_app_host::MAX_SEARCHES_PER_RUN {
        assert!(view.search_query(&query(10, "eggs")).unwrap().is_ok());
    }
    assert_eq!(
        view.search_query(&query(10, "eggs")).unwrap(),
        Err(calimero_app_host::SEARCH_TOO_MANY.to_owned())
    );
    let owed = view.take_host_fuel();
    assert!(
        owed >= u64::from(calimero_app_host::MAX_SEARCHES_PER_RUN)
            * (calimero_app_host::FUEL_SEARCH_QUERY + calimero_app_host::FUEL_PER_SEARCH_HIT),
        "{owed}"
    );
    assert_eq!(view.take_host_fuel(), 0, "taken once");

    // Another run of the same request (a view its xcall reached) shares the count: none left.
    let mut target = core_for(&state, &inv(InvocationKind::View))
        .with_search(Arc::new(OneHit))
        .with_search_budget(view.search_budget());
    assert_eq!(
        target.search_query(&query(10, "eggs")).unwrap(),
        Err(calimero_app_host::SEARCH_TOO_MANY.to_owned())
    );
    // A fresh request has its own.
    let mut fresh = core_for(&state, &inv(InvocationKind::View)).with_search(Arc::new(OneHit));
    assert!(fresh.search_query(&query(10, "eggs")).unwrap().is_ok());
}

/// Answers every query with one hit on key `k`.
pub(crate) struct OneHit;

pub(crate) fn query(limit: u32, text: &str) -> SearchQuery {
    SearchQuery {
        table: "notes".into(),
        text: text.into(),
        mode: SearchMode::Words,
        cursor: 0,
        limit,
    }
}

impl SearchHost for OneHit {
    fn query(&self, _q: &SearchQuery) -> Result<SearchPage, String> {
        Ok(SearchPage {
            hits: vec![SearchHit {
                key: b"k".to_vec(),
                score: 1.0,
                snippet: String::new(),
            }],
            next: None,
            total: 1,
        })
    }
}
