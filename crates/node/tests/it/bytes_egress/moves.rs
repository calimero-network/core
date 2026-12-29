//! An app that moves or is released again starts with egress off.

use super::*;

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_arrives_with_egress_off_until_an_admin_there_turns_it_on() {
    let mut w = open(true).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let _moved = w
        .alice
        .apps()
        .app_move(&w.app, &target, Some(false), Some(&mut w.alice_pk))
        .await
        .unwrap();
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.switch.is_some_and(|sw| !sw.on), "off in the target");
    for client in &w.carol {
        not_found(stream(&w, client).await, "moved, off");
    }
    egress_off(
        read_view(&w, &w.alice).await,
        "the owner's view after the move",
    );
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[1]).await.unwrap(), file_bytes());
    assert_eq!(read_view(&w, &w.alice).await.unwrap(), read_ok());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn declaring_again_after_a_release_that_does_not_needs_a_fresh_turn_on() {
    let mut w = open(true).await;
    let key = ed25519_dalek::SigningKey::from_bytes(&common::PUBLISHER);
    let wasm = common::component("fixture-files");
    let bare = common::component_without_public_views("fixture-files");
    let plain = common::mpk_parts(PACKAGE, "1.1.0", Some(&bare), None, "0.1.0", &key);
    let again = common::mpk_with_bytes_egress(PACKAGE, "1.2.0", &wasm, &key);
    for mpk in [plain, again] {
        let _ok = w.alice.packages().upload(mpk, Some(&w.org)).await.unwrap();
    }
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    for version in ["1.1.0", "1.2.0"] {
        let up = w
            .alice
            .apps()
            .upgrade(
                &w.app,
                typed(json!({ "version": version })),
                Some(&mut w.alice_pk),
            )
            .await
            .map(wire)
            .unwrap();
        assert_eq!(up["status"], "ok", "{version}: {up}");
    }
    let state = w.alice.apps().bytes_egress_read(&w.app).await.unwrap();
    assert!(state.declared, "{state:?}");
    assert!(state.switch.is_some_and(|sw| !sw.on), "off after the gap");
    not_found(
        stream(&w, &w.carol[0]).await,
        "declared again, not turned on",
    );
    egress_off(read_view(&w, &w.alice).await, "declared again, a view");
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
}

/// The switch ends with a move as soon as the organization's own record says so, before root's
/// mirror of it does: no stream, view or call reads bytes on the old consent.
async fn a_moved_app_is_off_while_roots_mirror_still_names_the_old_epoch_in(lag: Lag) {
    let mut w = open_with(true, |cfg| lag.configure(cfg)).await;
    set(&mut w, true).await;
    assert_eq!(stream(&w, &w.carol[0]).await.unwrap(), file_bytes());
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let moving = lagging(&mut w, &target, lag).await;
    let node = w.c.nodes[0].as_ref().unwrap().node.clone();
    assert_eq!(
        node.sys(|s| s.apps.records[&w.app].org.clone()),
        w.org,
        "root's mirror must still lag"
    );
    if lag == Lag::LetGo {
        // Side by side: the client repeats what is refused for now.
        let streams = w.carol.iter().chain([&w.alice]).map(|c| stream(&w, c));
        let (streams, view, call) = tokio::join!(
            futures_util::future::join_all(streams),
            read_view(&w, &w.alice),
            read_call(&w, &w.alice)
        );
        assert!(streams.iter().all(Result::is_err), "served by nobody yet");
        assert!(view.is_err() && call.is_err(), "served by nobody yet");
        moving.ends().await;
        for client in &w.carol {
            not_found(stream(&w, client).await, "moved");
        }
        egress_off(read_view(&w, &w.alice).await, "a view");
        return;
    }
    for client in &w.carol {
        not_found(stream(&w, client).await, "moved, mirror behind");
    }
    egress_off(read_view(&w, &w.alice).await, "a view, mirror behind");
    egress_off(read_call(&w, &w.alice).await, "a call, mirror behind");
    set(&mut w, true).await;
    assert_eq!(
        stream(&w, &w.carol[1]).await.unwrap(),
        file_bytes(),
        "turned on in the target"
    );
    assert_eq!(read_view(&w, &w.alice).await.unwrap(), read_ok());
    moving.ends().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_is_off_while_roots_mirror_still_names_the_old_epoch() {
    a_moved_app_is_off_while_roots_mirror_still_names_the_old_epoch_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_moved_app_is_off_while_roots_mirror_still_names_the_old_epoch_while_it_moves() {
    a_moved_app_is_off_while_roots_mirror_still_names_the_old_epoch_in(Lag::LetGo).await;
}

/// A node that applied the source letting the app go and not the target taking it holds no
/// record of it but root's mirror, which still says on: it serves nothing from that.
async fn a_node_between_the_two_halves_of_a_move_does_not_trust_roots_mirror_in(lag: Lag) {
    let mut w = open_with(true, |cfg| {
        lag.configure(cfg);
        cfg.read_wait = SHORT_READ_WAIT;
    })
    .await;
    set(&mut w, true).await;
    let target = s(&w
        .alice
        .orgs()
        .create("Target", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]);
    let behind = (1..3)
        .find(|i| !w.c.nodes[*i].as_ref().unwrap().node.leads_org(&target))
        .unwrap();
    assert_eq!(stream(&w, &w.carol[behind]).await.unwrap(), file_bytes());
    let node = w.c.nodes[behind].as_ref().unwrap().node.clone();
    let tenant = node.sys(|st| st.tenant_groups[&target]);
    let dir = w.c.configs[behind].data_dir.clone();
    calimero_log::testing::hold_apply(&dir, tenant);
    let moving = lagging(&mut w, &target, lag).await;
    let got = stream(&w, &w.carol[behind]).await;
    calimero_log::testing::release_apply(&dir, tenant);
    moving.ends().await;
    got.expect_err("a stream on a node between the halves of the move");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_between_the_two_halves_of_a_move_does_not_trust_roots_mirror() {
    a_node_between_the_two_halves_of_a_move_does_not_trust_roots_mirror_in(Lag::Landed).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_node_between_the_two_halves_of_a_move_does_not_trust_roots_mirror_while_it_moves() {
    a_node_between_the_two_halves_of_a_move_does_not_trust_roots_mirror_in(Lag::LetGo).await;
}
