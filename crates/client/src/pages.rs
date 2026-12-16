//! Every item of a list route, following `next` to the last page
//! ([Pagination](https://calimero-network.github.io/core/operate/api-reference/#pagination)).

use std::collections::HashSet;
use std::future::Future;

use crate::{Error, Result};

/// The items of every page `fetch` answers, from the first to the one whose `next` is `None`.
/// `fetch` gets the cursor to ask for (`None`: the first page) and answers its items and `next`.
///
/// # Errors
/// The first page `fetch` fails on, or a cursor the node repeats.
pub async fn all_pages<T, F, Fut>(mut fetch: F) -> Result<Vec<T>>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<(Vec<T>, Option<String>)>>,
{
    let (mut all, mut cursor, mut seen) = (Vec::new(), None, HashSet::new());
    loop {
        let (items, next) = fetch(cursor).await?;
        all.extend(items);
        match next {
            Some(next) if !seen.insert(next.clone()) => {
                return Err(Error::Transport(eyre::eyre!(
                    "the node repeated cursor {next} (a node of an older release ignores cursor)"
                )))
            }
            Some(next) => cursor = Some(next),
            None => return Ok(all),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn every_page_is_read_to_the_one_without_a_next() {
        let pages = [
            (vec![1, 2], Some("b")),
            (vec![3], Some("c")),
            (vec![4], None),
        ];
        let pages = &pages;
        let all = all_pages(|cursor| async move {
            let at = cursor.map_or(0, |c| usize::from(c.as_bytes()[0] - b'a'));
            let (items, next) = &pages[at];
            Ok((items.clone(), next.map(str::to_owned)))
        })
        .await
        .unwrap();
        assert_eq!(all, [1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn a_repeated_cursor_is_an_error_not_a_loop() {
        let calls = std::cell::Cell::new(0);
        let calls = &calls;
        let e = all_pages(|_| async move {
            calls.set(calls.get() + 1);
            assert!(calls.get() < 6, "kept asking");
            Ok((vec![calls.get()], Some("same".to_owned())))
        })
        .await
        .unwrap_err();
        assert!(e.to_string().contains("repeated cursor"), "{e}");
        assert_eq!(calls.get(), 2);
    }
}
