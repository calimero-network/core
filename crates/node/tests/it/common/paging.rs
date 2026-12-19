//! One check of the list convention for every list route: pages of one item reach every item,
//! the last page's `next` is null, and a bad cursor or limit is refused in the common error shape.

use std::future::Future;

use calimero_client::{Client, Request, Result};
use reqwest::Method;
use serde_json::Value;

const BAD_CURSORS: [&str; 2] = ["!!", ""];

/// Walks `fetch(cursor, limit)` one item at a time and returns every item in page order.
/// The route must hold at least two items.
pub async fn walk<F, Fut>(fetch: F) -> Vec<Value>
where
    F: Fn(Option<String>, Option<u64>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    walk_by(fetch, Value::clone).await
}

/// [`walk`], comparing the paged and whole lists by `stable(item)`: for a list of live
/// status, whose counters move between the two reads.
pub async fn walk_by<F, Fut>(fetch: F, stable: impl Fn(&Value) -> Value) -> Vec<Value>
where
    F: Fn(Option<String>, Option<u64>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    let mut items = Vec::new();
    let mut cursor: Option<String> = None;
    loop {
        let page = fetch(cursor.clone(), Some(1)).await.unwrap();
        let got = page["items"]
            .as_array()
            .unwrap_or_else(|| panic!("no items: {page}"));
        assert!(
            got.len() <= 1,
            "limit=1 answered {} items: {page}",
            got.len()
        );
        items.extend(got.iter().cloned());
        match page["next"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => {
                assert!(
                    page.get("next").is_some_and(Value::is_null),
                    "next is null: {page}"
                );
                break;
            }
        }
        assert!(items.len() < 1000, "the pages never end");
    }
    assert!(
        items.len() >= 2,
        "seed at least two items, saw {}",
        items.len()
    );
    let whole = fetch(None, None).await.unwrap();
    let stable_of = |list: &[Value]| list.iter().map(&stable).collect::<Vec<_>>();
    assert_eq!(
        stable_of(whole["items"].as_array().unwrap()),
        stable_of(&items),
        "paged and whole lists differ"
    );
    items
}

/// A malformed cursor is `400 BAD_CURSOR`; a limit of 0 or 101 is `400 BAD_LIMIT`.
pub async fn refuses_bad_input<F, Fut>(fetch: F)
where
    F: Fn(Option<String>, Option<u64>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    for cursor in BAD_CURSORS {
        let e = fetch(Some(cursor.to_owned()), None).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_CURSOR"), "cursor {cursor:?}");
    }
    for limit in [0, 101] {
        let e = fetch(None, Some(limit)).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_LIMIT"), "limit {limit}");
    }
}

/// A limit that is not a number, or is negative, is `400 BAD_LIMIT` like one out of range.
pub async fn refuses_unparsable_limits(client: &Client, path: &str) {
    for limit in ["-1", "abc"] {
        let req = Request::new(Method::GET, path.to_owned()).query("limit", limit.to_owned());
        let e = client.transport().json(req).await.unwrap_err();
        assert_eq!(e.code(), Some("BAD_LIMIT"), "limit {limit}");
    }
}

/// [`walk`] and [`refuses_bad_input`] on one route.
pub async fn check<F, Fut>(fetch: F) -> Vec<Value>
where
    F: Fn(Option<String>, Option<u64>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    refuses_bad_input(&fetch).await;
    walk(&fetch).await
}

/// [`refuses_bad_input`] and [`walk_by`] on one route.
pub async fn check_by<F, Fut>(fetch: F, stable: impl Fn(&Value) -> Value) -> Vec<Value>
where
    F: Fn(Option<String>, Option<u64>) -> Fut,
    Fut: Future<Output = Result<Value>>,
{
    refuses_bad_input(&fetch).await;
    walk_by(&fetch, stable).await
}
