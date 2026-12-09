//! The content type a byte body is sent with is kept on the stored file.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_keeps_the_content_type_it_was_sent_with() {
    let f = start().await;
    let follower = (f.leader() + 1) % 3;
    for (n, sent) in ["image/png", "text/plain; charset=utf-8"]
        .into_iter()
        .enumerate()
    {
        let r = f
            .typed_body_call(follower, sent, stream(3_000, 40 + n as u64))
            .await;
        let id = r.result.as_str().unwrap().to_owned();
        let (in_app, on_nodes) = f.type_everywhere(&id, r.index).await;
        assert_eq!(in_app.as_deref(), Some(sent));
        assert_eq!(on_nodes, vec![Some(sent.to_owned()); 3], "{sent}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_body_with_no_usable_content_type_keeps_none() {
    let f = start().await;
    let too_long = format!("image/{}", "p".repeat(130));
    for (n, sent) in ["application/octet-stream", "", too_long.as_str()]
        .into_iter()
        .enumerate()
    {
        let r = f
            .typed_body_call(0, sent, stream(3_000, 50 + n as u64))
            .await;
        let id = r.result.as_str().unwrap().to_owned();
        let (in_app, on_nodes) = f.type_everywhere(&id, r.index).await;
        assert_eq!(in_app, None, "{sent:?}");
        assert_eq!(on_nodes, vec![None; 3], "{sent:?}");
    }
}

/// As an upload of a file the app already holds: the record keeps the type it has.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn identical_bytes_sent_again_with_a_type_keep_the_first_record() {
    let f = start().await;
    let bytes = stream(3_000, 60);
    let first = f
        .typed_body_call(0, "application/octet-stream", bytes.clone())
        .await;
    let id = first.result.as_str().unwrap().to_owned();
    let again = f.typed_body_call(0, "image/png", bytes).await;
    assert_eq!(again.result.as_str(), Some(id.as_str()));
    let (in_app, on_nodes) = f.type_everywhere(&id, again.index).await;
    assert_eq!((in_app, on_nodes), (None, vec![None; 3]));
}
