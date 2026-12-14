//! Every item of a list route, following `next` to the last page
//! ([Pagination](https://calimero-network.github.io/core/operate/api-reference/#pagination)).

use std::future::Future;

use crate::Result;

/// The items of every page `fetch` answers, from the first to the one whose `next` is `None`.
/// `fetch` gets the cursor to ask for (`None`: the first page) and answers its items and `next`.
///
/// # Errors
/// The first page `fetch` fails on.
pub async fn all_pages<T, F, Fut>(mut fetch: F) -> Result<Vec<T>>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<(Vec<T>, Option<String>)>>,
{
    let (mut all, mut cursor) = (Vec::new(), None);
    loop {
        let (items, next) = fetch(cursor).await?;
        all.extend(items);
        match next {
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
}
