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
    let behind = (leader + 1) % 3;
    let other = (leader + 2) % 3;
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

    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&w.org]);
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let joining = erin.orgs().invite_redeem(&token);
    let watching = async {
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let _put = w
            .alice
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
