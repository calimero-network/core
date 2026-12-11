//! `files.join` on a cluster, through the files fixture: parts uploaded as call bodies become one
//! file that lists their segments, the parts go, the bytes are counted once, and the joined file
//! reads like any other (whole, by range across a part boundary, and from a follower).

use super::bytes_bodies::BODY_MAX;
use super::streamed_views::{ranged, streamed, whole};
use super::*;

const TAIL: usize = 5 * MIB + 123; // the last part: not a whole segment, and it need not be

#[allow(
    clippy::result_large_err,
    reason = "passes on calimero_client::Error as the client returns it"
)]
impl Fixture {
    /// Joins the kept files `ids` through node 0: the id of the new file and its entry's index.
    async fn join(&self, ids: &[&str]) -> calimero_client::Result<(String, u64)> {
        let r = self.clients[0]
            .apps()
            .call(
                &self.app,
                "joinFiles",
                Some(json!({ "ids": ids })),
                None,
                None,
                None,
            )
            .await?;
        Ok((r.result.as_str().unwrap().to_owned(), r.index))
    }

    /// Waits for each of the three replicas to apply the entry at `index`.
    async fn all_applied(&self, index: u64) {
        for i in 0..3 {
            self.node_applied(i, index).await;
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn two_parts_join_into_one_file_the_parts_go_and_the_bytes_are_counted_once() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (a, _) = f.kept_body(BODY_MAX, 1).await;
    let (b, _) = f.kept_body(TAIL, 2).await;
    let total = (BODY_MAX + TAIL) as u64;
    f.until_charged(total).await;
    let parts = [f.segments_of(&a), f.segments_of(&b)].concat();
    // A quota of exactly the parts' bytes: charging the joined file on top of them would refuse.
    f.set_file_quota(total).await;

    let (joined, index) = f.join(&[&a, &b]).await.unwrap();
    f.all_applied(index).await;
    assert_eq!(f.charged().await, total, "once, not twice");
    assert_eq!(
        f.segments_of(&joined),
        parts,
        "the parts' segments, in order"
    );
    for i in 0..3 {
        assert!(
            f.mark(i, &a).is_none() && f.mark(i, &b).is_none(),
            "node {i}"
        );
        let record = f.mark(i, &joined).expect("every replica holds the file");
        assert_eq!(record.size, total);
    }
    f.sweep_past_grace();
    let want = [stream(BODY_MAX, 1), stream(TAIL, 2)].concat();
    let seen = f.read_on(1, &joined, index).await.unwrap();
    assert_eq!(
        seen,
        json!({ "size": total.to_string(), "sha256": sha256_hex(&want) }),
        "the sweep kept the segments the joined file lists"
    );
    f.until_charged(total).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_joined_file_streams_whole_and_by_range_across_the_part_boundary_from_a_follower() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (a, _) = f.kept_body(BODY_MAX, 3).await;
    let (b, _) = f.kept_body(TAIL, 4).await;
    let (joined, index) = f.join(&[&a, &b]).await.unwrap();
    let follower = (f.leader() + 1) % 3;
    f.node_applied(follower, index).await;
    let want = [stream(BODY_MAX, 3), stream(TAIL, 4)].concat();
    let edge = BODY_MAX;
    let cases = [
        (whole(&joined), want.clone()),
        (
            ranged(&joined, edge as u64 - 5, edge as u64 + 5),
            want[edge - 5..edge + 5].to_vec(),
        ),
        (
            ranged(&joined, 100, edge as u64 + 100),
            want[100..edge + 100].to_vec(),
        ),
        (
            ranged(&joined, edge as u64, want.len() as u64),
            want[edge..].to_vec(),
        ),
    ];
    for (part, bytes) in cases {
        let (got, out) = streamed(&f.clients[follower], &f.app, json!([part.clone()]), None).await;
        let done = got.unwrap();
        assert_eq!(out, bytes, "{part}");
        assert_eq!(hex::encode(done.sha256), sha256_hex(&bytes), "{part}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_join_the_node_refuses_leaves_the_parts_and_their_bytes_as_they_were() {
    let f = start_with(Cluster::start_with(3, more_time).await).await;
    let (small, _) = f.kept_body(5000, 5).await;
    let (other, index) = f.kept_body(TAIL, 6).await;
    // The call answers once its entry commits and node 0 applied it: a follower may not hold
    // `other` yet, and `marks` counts every replica's records.
    f.all_applied(index).await;
    f.until_charged((5000 + TAIL) as u64).await;
    let before = (f.marks(), f.charged().await);
    let ghost = "0".repeat(64);
    // A part that is not whole segments cannot sit before another; a file the app lacks; a repeat.
    let cases = [
        ([&small[..], &other], "must be whole segments"),
        ([&ghost[..], &small], "no such file"),
        ([&other[..], &other], "joined once"),
    ];
    for (ids, why) in cases {
        let e = f.join(&ids).await.unwrap_err();
        let text = e.to_string();
        assert_eq!(status(e).0, 422, "{text}");
        assert!(text.contains(why), "{ids:?}: {text}");
    }
    // Whatever the leader applied by now, every replica has too, before their records are counted.
    f.all_applied(f.c.applied_on(f.leader(), &f.app)).await;
    assert_eq!((f.marks(), f.charged().await), before);
    let (one, _) = f.join(&[&small]).await.unwrap();
    assert_eq!(one, small, "one part is that file");
}
