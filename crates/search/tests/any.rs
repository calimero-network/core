//! A query in `SearchMode::Any` matches free text against the index: a document holding
//! some of its words is a hit, ranked by how many and how rare, and a minimum asks for
//! that many of them.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use calimero_primitives::search::{
    SearchDoc, SearchFieldKind, SearchFieldSchema, SearchIndexSchema, SearchMode, SearchOrder,
    SearchRequest, SearchValue,
};
use calimero_search::index::{ContextIndex, SchemaOptions, MAX_ANY_WORDS};

fn articles(texts: &[&str]) -> ContextIndex {
    let schema = SearchIndexSchema {
        name: "articles".to_owned(),
        version: 1,
        fields: vec![SearchFieldSchema {
            name: "text".to_owned(),
            kind: SearchFieldKind::Text {
                weight: 100,
                infix: false,
            },
        }],
    };
    let dir = Box::new(tantivy::directory::RamDirectory::create());
    let (index, _state) = ContextIndex::open(dir, &schema, SchemaOptions::default()).unwrap();
    let index = index.expect("a new index opens fresh");
    let docs: Vec<SearchDoc> = texts
        .iter()
        .zip(1u8..)
        .map(|(text, n)| SearchDoc {
            id: [n; 32],
            fields: vec![("text".to_owned(), SearchValue::Str((*text).to_owned()))],
        })
        .collect();
    let _ = index.apply(docs.iter().map(|d| (&d.id, Some(d)))).unwrap();
    index.commit(1, [0; 32]).unwrap();
    index
}

/// The documents `query` finds in `mode`, best first, by their number.
fn found(index: &ContextIndex, query: &str, mode: SearchMode) -> Vec<u8> {
    let req = SearchRequest {
        index: "articles".to_owned(),
        query: query.to_owned(),
        mode,
        filters: vec![],
        order: SearchOrder::Relevance,
        cursor: 0,
        limit: 100,
    };
    index
        .search(&req)
        .unwrap()
        .hits
        .iter()
        .map(|h| h.id[0])
        .collect()
}

const fn any(min_match: u32) -> SearchMode {
    SearchMode::Any { min_match }
}

#[test]
fn a_document_holding_some_of_the_words_is_found_and_more_of_them_rank_first() {
    let index = articles(&[
        "Change the email address we write to",
        "Reset your password: we email you a reset link",
        "Invoices and refunds",
    ]);
    let text = "my password reset email never came";
    assert_eq!(found(&index, text, SearchMode::Words), Vec::<u8>::new());
    assert_eq!(found(&index, text, any(0)), [2, 1]);
    assert_eq!(found(&index, text, any(1)), [2, 1]);
    // Two words of it: only the reset article holds both.
    assert_eq!(found(&index, text, any(2)), [2]);
    // More words than the query has: every word, as `Words` asks.
    assert_eq!(found(&index, "reset email", any(9)), [2]);
    assert_eq!(found(&index, "", any(1)), [1, 2, 3]);
}

#[test]
fn a_repeated_word_counts_once() {
    let index = articles(&["password help", "email help"]);
    // "help" twice is one word, so the email article holds one of two.
    assert_eq!(found(&index, "help help password", any(2)), [1]);
}

#[test]
fn only_the_first_distinct_words_of_a_long_text_count() {
    let index = articles(&["the last word is zebra"]);
    let filler: Vec<String> = (0..MAX_ANY_WORDS).map(|i| format!("w{i}")).collect();
    let within = format!("zebra {}", filler.join(" "));
    let past = format!("{} zebra", filler.join(" "));
    assert_eq!(found(&index, &within, any(1)), [1]);
    assert_eq!(found(&index, &past, any(1)), Vec::<u8>::new());
}
