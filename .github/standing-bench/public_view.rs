
/// Prints how long a public view of a caught-up node takes, at the app's leader and at another node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_time_of_one_public_view() {
    let lease = std::env::var("ACCESS").unwrap().parse().unwrap();
    let mut w = open_with(true, |c| {
        c.sys_read_lease = std::time::Duration::from_millis(lease);
    })
    .await;
    set_everywhere(&mut w, true).await;
    let leads = |i: &usize| {
        let g = w.c.nodes[*i].as_ref().unwrap().node.hosted(&w.app);
        g.is_some_and(|g| g.status().is_leader)
    };
    let leader = (0..3).find(leads).unwrap();
    let http = reqwest::Client::new();
    for (what, node) in [("leader", leader), ("follower", (leader + 1) % 3)] {
        let mut took = Vec::new();
        // Below the 600 reads a minute one app takes from one node.
        for n in 0..550 {
            let u = url(&w, node, &w.app, "publicEcho", &args(&json!({ "text": "x" })));
            let began = std::time::Instant::now();
            let got = send(&http, Method::GET, u).await;
            assert_eq!(got.status, 200, "{n}: {:?}", String::from_utf8(got.body));
            if n >= 50 {
                took.push(began.elapsed().as_secs_f64() * 1e3);
            }
        }
        took.sort_by(f64::total_cmp);
        println!("FIGURE {what} {:.3} {:.3}", took[took.len() / 2], took[took.len() * 99 / 100]);
    }
}
