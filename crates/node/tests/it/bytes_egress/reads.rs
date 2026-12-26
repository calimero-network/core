//! Views and calls that read a file's bytes follow the switch too.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_release_with_no_declaration_hands_no_file_bytes_to_a_view_or_a_call() {
    let w = open(false).await;
    egress_off(read_view(&w, &w.alice).await, "the owner's view");
    egress_off(read_call(&w, &w.alice).await, "the owner's call");
    assert_eq!(
        stream(&w, &w.alice).await.unwrap(),
        file_bytes(),
        "a stream passes a ref, not content"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_reads_no_file_bytes_while_egress_is_off_because_a_call_could_copy_them_into_state(
) {
    let mut w = open(true).await;
    egress_off(
        read_view(&w, &w.bob).await,
        "a member's view, declared and off",
    );
    egress_off(
        read_call(&w, &w.bob).await,
        "a member's call, declared and off",
    );
    set(&mut w, true).await;
    assert_eq!(read_view(&w, &w.bob).await.unwrap(), read_ok());
    assert_eq!(read_call(&w, &w.bob).await.unwrap(), read_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn reads_work_within_the_bounds_while_on_and_fail_on_every_node_once_it_is_off() {
    let mut w = open(true).await;
    egress_off(read_view(&w, &w.alice).await, "declared, off");
    set(&mut w, true).await;
    assert_eq!(read_view(&w, &w.alice).await.unwrap(), read_ok());
    assert_eq!(read_call(&w, &w.alice).await.unwrap(), read_ok());
    let over = (1_048_576 + 1).to_string();
    let e = w
        .alice
        .apps()
        .view(
            &w.app,
            "readSum",
            Some(json!({ "id": w.file, "max": over, "rounds": "1" })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await
        .unwrap_err();
    assert!(
        format!("{:?}", e.details()).contains("read too large"),
        "{e}"
    );

    set(&mut w, false).await;
    for i in 0..3 {
        let client = w.c.client(i);
        let _s = client.sign_in(&mut w.alice_pk).await;
        egress_off(read_view(&w, &client).await, "off again, a view");
    }
    egress_off(read_call(&w, &w.alice).await, "off again, a call");
}

#[allow(clippy::result_large_err, reason = "the client's own error type")]
async fn stale_view(w: &World, client: &Client) -> Result<Value, calimero_client::Error> {
    let got = client
        .apps()
        .view(
            &w.app,
            "readFile",
            Some(json!({ "id": w.file })),
            Some(ViewsRequestConsistency::Stale),
            None,
        )
        .await;
    got.map(|v| v.result)
}

/// A follower that has not applied the turn-off still answers a stale view from its own
/// state, which says on: the view runs, but is told egress is off.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_follower_behind_the_turn_off_serves_no_bytes_to_a_stale_view() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let client = w.c.client(behind);
    let _s = client.sign_in(&mut w.alice_pk).await;
    assert_eq!(
        stale_view(&w, &client).await.unwrap(),
        read_ok(),
        "on, a stale view reads"
    );

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let group = node.hosted(&w.app).unwrap().id();
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, group);
    set(&mut w, false).await;
    let still_on = node
        .hosted(&w.app)
        .unwrap()
        .read_local(|m, _| m.bytes_egress(false).on_under().is_some());
    assert!(still_on, "the follower must still hold the switch on");
    egress_off(
        stale_view(&w, &client).await,
        "a stale view on the follower behind",
    );
    calimero_log::testing::release_apply(&dir, group);
}

/// A follower whose system state lags cannot confirm the switch with the leader: a view there
/// answers `503` and does not run with a wrong permission, so no "no such file" is cached.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_that_cannot_confirm_egress_answers_503_not_the_off_branch() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    let behind = (leader + 1) % 3;
    let client = w.c.client(behind);
    let _s = client.sign_in(&mut w.alice_pk).await;
    assert_eq!(stale_view(&w, &client).await.unwrap(), read_ok(), "on");

    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    let _noise = w.alice.orgs().create("Noise", None, None).await.unwrap();
    let req = Request::new(Method::POST, format!("apps/{}/views", w.app)).json(json!({
        "method": "readFile", "args": { "id": w.file }, "consistency": "stale"
    }));
    let got = client.transport().send(req).await.unwrap();
    calimero_log::testing::release_apply(&dir, calimero_node::node::SYSTEM_GROUP);
    assert_eq!(got.status().as_u16(), 503, "{:?}", got.text().await);
}

/// A watched view that cannot confirm the switch sends nothing, instead of an answer of off
/// the client would hold as the app's.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_watched_view_pushes_no_off_answer_while_its_node_cannot_confirm_the_switch() {
    let mut w = open_with(true, |cfg| cfg.read_wait = SHORT_READ_WAIT).await;
    set(&mut w, true).await;
    let leader = w.c.app_leader(&w.app).unwrap();
    // Not the organization's leader: the other nodes go on judging access through it.
    let leads_org = |i: usize| w.c.nodes[i].as_ref().unwrap().node.leads_org(&w.org);
    let behind = (0..3).find(|i| *i != leader && !leads_org(*i)).unwrap();
    let other = 3 - leader - behind;
    let client = w.c.client(behind);
    let _s = client.sign_in(&mut w.alice_pk).await;
    let mut stream = client.watch_stream(&w.app, None).await.unwrap();
    let watch = client
        .add_watch(
            &w.app,
            &stream.id,
            "watchFile",
            json!({ "id": w.file }),
            None,
        )
        .await
        .unwrap();
    assert_eq!(
        watch.answer,
        read_ok(),
        "on, the watch starts with the bytes read"
    );
    let (erin, _pk) = signed_up(&w.c, other, "erin").await;
    let token = w
        .alice
        .orgs()
        .invite_create(
            &w.org,
            typed(json!({ "role": "member" })),
            Some(&mut w.alice_pk),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let elsewhere = w.c.client(other);
    let _s = elsewhere.sign_in(&mut w.alice_pk).await.unwrap();

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let joining = erin.orgs().invite_redeem(&token);
    let watching = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let _put = elsewhere
            .call_with_body(&w.app, "putBody", &json!({}), None, file_bytes())
            .await
            .unwrap();
        let mut frames = Vec::new();
        let until = tokio::time::Instant::now() + std::time::Duration::from_millis(1500);
        while let Ok(Some(f)) = tokio::time::timeout_at(until, stream.frames.next()).await {
            frames.push(f);
        }
        calimero_log::testing::release_apply(&dir, tenant);
        frames
    };
    let (joined, frames) = tokio::join!(joining, watching);
    let _joined = joined.unwrap();
    assert!(frames.is_empty(), "pushed while unconfirmed: {frames:?}");
}

/// With egress on, a view or call that opens a file for a caller outside the organization is
/// logged before its answer goes out; a member's run and a run that opens no file are not.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_non_members_run_that_opens_a_file_is_logged_and_a_members_is_not() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    let carol_id = s(&w.carol[0].auth().me().await.map(wire).unwrap()["accountId"]);
    for (who, client) in [("the owner", &w.alice), ("a member", &w.bob)] {
        assert_eq!(read_view(&w, client).await.unwrap(), read_ok(), "{who}");
        assert_eq!(read_call(&w, client).await.unwrap(), read_ok(), "{who}");
    }
    assert!(log(&w).await.is_empty(), "members' reads are not logged");

    let info = w.carol[0]
        .apps()
        .view(
            &w.app,
            "fileInfo",
            Some(json!({ "id": w.file })),
            Some(ViewsRequestConsistency::Strong),
            None,
        )
        .await;
    let _info = info.unwrap();
    assert!(log(&w).await.is_empty(), "a run that opens no file");

    assert_eq!(read_view(&w, &w.carol[0]).await.unwrap(), read_ok());
    let rows = log(&w).await;
    assert_eq!(rows.len(), 1, "{rows:?}");
    assert_eq!(rows[0].by, format!("account:{carol_id}"));
    assert_eq!(rows[0].refs, [w.file.clone()]);
    assert_eq!((rows[0].ref_count, rows[0].count), (1, 1));

    assert_eq!(read_call(&w, &w.carol[0]).await.unwrap(), read_ok());
    let rows = log(&w).await;
    assert_eq!(rows.iter().map(|r| r.count).sum::<u64>(), 2, "{rows:?}");
}

/// A member signed in on the app's own page reads as a member: its run's opens are not logged.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_on_the_apps_own_page_is_not_logged_for_a_member() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    set(&mut w, true).await;
    let (page, console) = member_on_page(&mut w).await;
    assert_eq!(read_view(&w, &console).await.unwrap(), read_ok(), "console");
    assert!(log(&w).await.is_empty());
    assert_eq!(read_view(&w, &page).await.unwrap(), read_ok(), "page");
    assert!(log(&w).await.is_empty());
}

/// A read that cannot be logged is not answered: past the caller's starts of the minute the view
/// is refused `429` and no content is returned.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_view_whose_read_cannot_be_logged_is_not_answered() {
    let mut w = open_with(true, |cfg| {
        calimero_node::testing::egress_starts_per_minute(&cfg.data_dir, 1);
    })
    .await;
    set(&mut w, true).await;
    assert_eq!(read_view(&w, &w.carol[0]).await.unwrap(), read_ok());
    let e = read_view(&w, &w.carol[0]).await.unwrap_err();
    assert_eq!(code(&e), (429, "RATE_LIMITED".to_owned()), "{e}");
    assert_eq!(read_view(&w, &w.bob).await.unwrap(), read_ok(), "a member");
}

/// A view or call that reads a file's bytes with `bytes.open` needs the owner's switch, whoever
/// signed in and wherever: a member on the app's own page is no exception.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn bytes_open_on_the_apps_own_page_still_follows_the_switch_for_a_member() {
    let mut w = open_with(true, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (page, _console) = member_on_page(&mut w).await;
    assert_eq!(
        stream(&w, &page).await.unwrap(),
        file_bytes(),
        "the page streams with the switch off"
    );
    egress_off(
        read_view(&w, &page).await,
        "a member's view on the page, off",
    );
    egress_off(
        read_call(&w, &page).await,
        "a member's call on the page, off",
    );
    set(&mut w, true).await;
    assert_eq!(read_view(&w, &page).await.unwrap(), read_ok(), "on");
    assert_eq!(read_call(&w, &page).await.unwrap(), read_ok(), "on");
}
