//! A non-member's call that opens files counts among its starts of the minute, so distinct calls
//! cannot flood the log.

use super::*;

const STARTS: u32 = 2; // a caller's starts of the minute

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_calls_past_its_starts_are_refused_and_logged_nowhere() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_starts_per_minute(&cfg.data_dir, STARTS);
    })
    .await;
    set(&mut w, true).await;
    for n in 0..STARTS {
        assert_eq!(read_call(&w, &w.carol[0]).await.unwrap(), read_ok(), "{n}");
    }
    let e = read_call(&w, &w.carol[0])
        .await
        .expect_err("past the starts");
    assert_eq!(code(&e), (429, "RATE_LIMITED".to_owned()), "{e}");
    let log = w.alice.apps().bytes_egress_log(&w.app).await.unwrap();
    assert_eq!(log.totals.rows, u64::from(STARTS), "{:?}", log.rows);
    for n in 0..=STARTS {
        assert_eq!(
            read_call(&w, &w.bob).await.unwrap(),
            read_ok(),
            "member {n}"
        );
    }
    let log = w.alice.apps().bytes_egress_log(&w.app).await.unwrap();
    assert_eq!(
        log.totals.rows,
        u64::from(STARTS),
        "a member is not counted"
    );
}
