//! Organizations: invites, members' capabilities, metadata, labels and deletion,
//! and access changes that hold at once on every node.

use super::*;

/// An owner who opens their own one-use invite link, out of curiosity,
/// gains nothing from it, so they spend nothing: the new account it was made
/// for still joins with it, and only then is it used up (`400 REJECTED`,
/// saying so). Before, the owner's redemption spent the only use and the
/// invitee was told "unknown invite".
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn an_owner_opening_their_own_invite_leaves_it_for_the_invitee() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let (carol, _c) = signed_up(&c, 2, "carol").await;
    let org = alice
        .orgs()
        .create("Docs", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let own = alice.orgs().invite_redeem(&token).await.map(wire).unwrap();
    assert_eq!(own["org"], json!(org), "{own}");
    let joined = bob.orgs().invite_redeem(&token).await.map(wire).unwrap();
    assert_eq!(joined["org"], json!(org), "{joined}");
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let alice_id = alice.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let listed = alice
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(listed["members"][&bob_id], "member", "{listed}");
    assert_eq!(listed["members"][&alice_id], "owner", "{listed}");
    let e = carol.orgs().invite_redeem(&token).await.unwrap_err();
    assert_eq!(e.code(), Some("REJECTED"), "{e}");
    assert!(e.to_string().contains("used up"), "{e}");
}

/// Member capabilities: a member who is not an admin creates apps in the
/// organization only with `CREATE_APP` and invites only with `INVITE_MEMBERS`.
/// Upgrading an org app is the organization's owner's and admins' alone:
/// `MANAGE_APPLICATION` does not give it, nor does creating the app; an admin upgrades with their own passkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_member_needs_the_capability_to_create_apps_or_invite() {
    const CREATE_APP: u32 = 1 << 0;
    const INVITE_MEMBERS: u32 = 1 << 1;
    const MANAGE_APPLICATION: u32 = 1 << 4;
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, mut bob_pk) = signed_up(&c, 1, "bob").await;
    let org = alice
        .orgs()
        .create("Docs", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let refused = |e: calimero_client::Error, why: &str| {
        let e = e.to_string();
        assert!(e.contains(why), "{e}");
    };
    let bundle = bob
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();

    let in_org = |name: &str| AppCreateRequest {
        name: Some(name.to_owned()),
        bundle: Some(bundle.clone()),
        org: Some(org.clone()),
        ..AppCreateRequest::default()
    };
    refused(
        bob.apps().create(in_org("b")).await.unwrap_err(),
        "CREATE_APP",
    );
    refused(
        bob.orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut bob_pk))
            .await
            .unwrap_err(),
        "INVITE_MEMBERS",
    );

    let _ok = alice
        .orgs()
        .capabilities(
            &org,
            u64::from(CREATE_APP | INVITE_MEMBERS | MANAGE_APPLICATION),
            Some(&bob_id),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();
    let bobs = bob.apps().create(in_org("b")).await.unwrap();
    let _invite = bob
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut bob_pk))
        .await
        .unwrap();
    // Never above the member's own role.
    refused(
        bob.orgs()
            .invite_create(&org, typed(json!({ "role": "admin" })), Some(&mut bob_pk))
            .await
            .unwrap_err(),
        "above your own role",
    );
    // Another's org app: only with MANAGE_APPLICATION.
    let alices = alice
        .apps()
        .create(in_org("a"))
        .await
        .map(|a| a.app_id)
        .unwrap();
    let next = bob
        .packages()
        .bundle_put(variant(&kv_wasm(), "v2"))
        .await
        .map(|b| b.hash)
        .unwrap();
    let _ok = alice
        .orgs()
        .capabilities(
            &org,
            u64::from(CREATE_APP | INVITE_MEMBERS),
            Some(&bob_id),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();
    refused(
        bob.apps()
            .upgrade(&alices, typed(json!({ "bundle": next })), Some(&mut bob_pk))
            .await
            .unwrap_err(),
        "owner or admin",
    );
    let _ok = alice
        .orgs()
        .capabilities(
            &org,
            u64::from(MANAGE_APPLICATION),
            Some(&bob_id),
            None,
            Some(&mut a),
        )
        .await
        .unwrap();
    // Neither MANAGE_APPLICATION nor having created the app lets a member upgrade.
    for app in [&alices, &bobs.app_id] {
        let e = bob
            .apps()
            .upgrade(app, typed(json!({ "bundle": next })), Some(&mut bob_pk))
            .await
            .unwrap_err();
        assert!(e.to_string().starts_with("403"), "{e}");
        refused(e, "owner or admin");
    }
    let _ok = alice
        .orgs()
        .set_member(&org, &bob_id, typed(json!("admin")), Some(&mut a))
        .await
        .unwrap();
    let _upgraded = bob
        .apps()
        .upgrade(&alices, typed(json!({ "bundle": next })), Some(&mut bob_pk))
        .await
        .unwrap();
    // Never an app of alice's own organization, which bob does not reach: as if missing.
    let personal = alice
        .apps()
        .create(typed(
            json!({ "name": "p", "bundle": &bundle, "newOrg": { "name": "Mine" } }),
        ))
        .await
        .map(|a| a.app_id)
        .unwrap();
    refused(
        bob.apps()
            .upgrade(
                &personal,
                typed(json!({ "bundle": next })),
                Some(&mut bob_pk),
            )
            .await
            .unwrap_err(),
        "404 NOT_FOUND: no such app",
    );
}

/// Org metadata, member metadata, app metadata, device labels and
/// owner-delete: who may set each, what reads them back, and that deleting an
/// organization takes its apps and invites, with the owner's passkey.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn org_metadata_labels_and_deletion_work_like_v1() {
    let c = Cluster::start(3).await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 1, "bob").await;
    let bob_id = account_id(&bob).await;
    let alice_id = account_id(&alice).await;
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice
        .orgs()
        .set_member(&org, &bob_id, OrgRole::Member, Some(&mut apk))
        .await
        .unwrap();

    // Organization metadata: an admin's; a member reads it.
    let _ = alice
        .orgs()
        .metadata(&org, json!({ "logo": "acme.svg" }))
        .await
        .map(wire)
        .unwrap();
    assert!(bob
        .orgs()
        .metadata(&org, json!({ "logo": "x" }))
        .await
        .is_err());
    // Someone outside it is answered as for an organization that does not exist, so the
    // refusal says nothing of it.
    let (carol, _cpk) = signed_up(&c, 2, "carol").await;
    let stranger = carol
        .orgs()
        .metadata(&org, json!({ "logo": "x" }))
        .await
        .unwrap_err()
        .to_string();
    let unknown = carol
        .orgs()
        .metadata("no-such-org", json!({ "logo": "x" }))
        .await
        .unwrap_err()
        .to_string();
    assert!(stranger.contains("no such organization"), "{stranger}");
    assert_eq!(
        stranger.replace(&org, "ID"),
        unknown.replace("no-such-org", "ID"),
        "a stranger's refusal reads as an unknown id's"
    );
    let o = bob
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["metadata"]["logo"], json!("acme.svg"));

    // Member metadata: the member's own, or an admin's; not another member's.
    let _ = bob
        .orgs()
        .member_metadata(&org, &bob_id, json!({ "title": "Engineer" }))
        .await
        .map(wire)
        .unwrap();
    assert!(bob
        .orgs()
        .member_metadata(&org, &alice_id, json!({ "title": "x" }))
        .await
        .is_err());
    let _ = alice
        .orgs()
        .member_metadata(&org, &bob_id, json!({ "title": "Lead" }))
        .await
        .unwrap();
    let o = alice
        .orgs()
        .get(&org, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert_eq!(o["memberMetadata"][&bob_id]["title"], json!("Lead"));
    // Over 16 KiB is refused.
    let big = "x".repeat(17 * 1024);
    assert!(alice
        .orgs()
        .metadata(&org, json!({ "big": big }))
        .await
        .is_err());

    // App metadata: its owner's or an org admin's; it reads back with the app.
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "kv", "bundle": bundle, "org": org, "metadata": { "icon": "a" } }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        alice.apps().get(&app).await.map(wire).unwrap()["metadata"]["icon"],
        json!("a")
    );
    assert!(bob
        .apps()
        .metadata(&app, json!({ "icon": "b" }))
        .await
        .is_err());
    let _ = alice
        .apps()
        .metadata(&app, json!({ "icon": "c" }))
        .await
        .unwrap();
    assert_eq!(
        bob.apps().get(&app).await.map(wire).unwrap()["metadata"]["icon"],
        json!("c")
    );

    // Passkey labels.
    let cred = alice.auth().me().await.map(wire).unwrap()["passkeys"][0]["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = alice.auth().passkey_label(&cred, "laptop").await.unwrap();
    assert_eq!(
        alice.auth().me().await.map(wire).unwrap()["passkeys"][0]["label"],
        json!("laptop")
    );
    assert!(bob.auth().passkey_label(&cred, "mine").await.is_err());

    // Deleting the organization: only the owner, with a passkey; its apps go.
    let invite = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut apk))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    assert!(bob.orgs().delete(&org, None).await.is_err());
    let e = alice.orgs().delete(&org, None).await.unwrap_err();
    assert_eq!(e.code(), Some("CONFIRM_REQUIRED"), "{e}");
    let gone = alice
        .orgs()
        .delete(&org, Some(&mut apk))
        .await
        .map(wire)
        .unwrap();
    assert_eq!(gone["apps"], json!([app]));
    assert!(alice.orgs().get(&org, None, None, None).await.is_err());
    assert!(alice.apps().get(&app).await.is_err());
    let (carol, _cpk) = signed_up(&c, 2, "carol").await;
    assert!(carol.orgs().invite_redeem(&invite).await.is_err());
    // Its tenant group is hosted, served and backed up by no node any more.
    for i in 0..3 {
        let node = std::sync::Arc::clone(&c.nodes[i].as_ref().unwrap().node);
        crate::harness::poll::until(
            crate::harness::poll::EVENTUALLY,
            "the deleted organization's tenant group is dropped",
            || !node.hosts_tenant(&org),
        )
        .await;
    }
}

/// A grant or a revocation committed through one node holds at once for a call
/// through another: access is judged on the app record as of the fresh system
/// read the request makes, not on the record read before it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn access_changed_through_one_node_holds_at_once_through_another() {
    let c = Cluster::start(3).await;
    let (alice, mut a) = signed_up(&c, 0, "alice").await;
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let bundle = alice
        .packages()
        .bundle_put(kv_wasm())
        .await
        .map(|b| b.hash)
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "kv", "bundle": &bundle })))
        .await
        .map(|a| a.app_id)
        .unwrap();
    // Bob is in the app's organization (made with it): an `accounts` list reaches its
    // members.
    let org = alice.apps().get(&app).await.map(wire).unwrap()["org"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(&org, typed(json!({ "role": "member" })), Some(&mut a))
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let _r = bob.orgs().invite_redeem(&token).await.unwrap();
    for round in 0..20 {
        let _ok = alice.apps().access(&app, vec![]).await.unwrap();
        let refused = bob
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "k", "value": "no" })),
                None,
                None,
                None,
            )
            .await
            .expect_err("a revoked account is refused at once");
        assert_eq!(
            refused.code(),
            Some("NOT_FOUND"),
            "round {round}: {refused}"
        );
        let _ok = alice
            .apps()
            .access(
                &app,
                vec![typed(json!({ "kind": "account", "account": bob_id }))],
            )
            .await
            .unwrap();
        let _r = bob
            .apps()
            .call(
                &app,
                "set",
                Some(json!({ "key": "k", "value": "yes" })),
                None,
                None,
                None,
            )
            .await
            .unwrap_or_else(|e| {
                panic!("round {round}: a granted account is admitted at once: {e}")
            });
    }
}
