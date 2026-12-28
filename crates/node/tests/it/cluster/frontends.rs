//! App frontends: their digests, attestation mirrors, and the sessions bound to
//! them.

use super::*;

/// `PUT /ops/app-names` serves a package at `{name}.{apps_domain}` as on its own host, on every
/// node with none restarted: one site, so a passkey made on either answers on both. A name whose
/// package the cluster lacks, one taken back, and any other name under the domain answer `404`; a
/// node whose own address is under the domain answers there, whatever is named after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_named_app_is_its_packages_own_site() {
    const PACKAGE: &str = "com.test.named";
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        cfg.public_url = cfg.public_url.replace("127.0.0.1", "n1.localhost");
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
    let html: &[u8] = b"<!doctype html><html><head></head><body>named</body></html>";
    let bundle = mpk_full(
        PACKAGE,
        "0.1.0",
        &kv_wasm(),
        &publisher,
        &[],
        &[("frontend/index.html", html)],
        None,
    );
    let _ = alice.packages().upload(bundle, None).await.unwrap();

    let ports: Vec<u16> = c
        .urls
        .iter()
        .map(|u| url::Url::parse(u).unwrap().port().unwrap())
        .collect();
    let port = ports[0];
    let web = reqwest::Client::new();
    let get = |port: u16, host: &str, path: &str| {
        web.get(format!("http://127.0.0.1:{port}{path}"))
            .header("host", format!("{host}:{port}"))
            .header("accept", "text/html")
            .send()
    };
    let ops = c.client(0);
    ops.use_api_key("ops-secret").await;
    let set = |names: serde_json::Value| {
        let request = Request::new(Method::PUT, "ops/app-names").json(json!({ "names": names }));
        let ops = &ops;
        async move {
            ops.transport()
                .approved(request, None, Some(&harness::operator_sign))
                .await
        }
    };

    assert_eq!(
        get(port, "chat.localhost", "/0.1.0/")
            .await
            .unwrap()
            .status(),
        404
    );
    let names = json!({ "chat": PACKAGE, "missing": "com.test.missing", "n1": PACKAGE });
    assert_eq!(set(names.clone()).await.unwrap(), json!({ "names": names }));
    assert_eq!(
        ops.ops().app_names_get().await.map(wire).unwrap(),
        json!({ "names": names })
    );
    let label = calimero_node::app_host::label(PACKAGE);
    for &port in &ports {
        // A node behind the leader serves the name once it has applied the entry.
        let mut page = get(port, "chat.localhost", "/0.1.0/").await.unwrap();
        for _ in 0..50 {
            if page.status() == 200 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            page = get(port, "chat.localhost", "/0.1.0/").await.unwrap();
        }
        assert_eq!(page.status(), 200, "node at {port}");
        assert_eq!(page.bytes().await.unwrap(), html, "node at {port}");
    }
    let page = get(port, &format!("{label}.localhost"), "/0.1.0/")
        .await
        .unwrap();
    assert_eq!(page.bytes().await.unwrap(), html);
    for host in ["missing.localhost", "other.localhost"] {
        let page = get(port, host, "/health").await.unwrap();
        assert_eq!(page.status(), 404, "{host}");
    }
    let own = get(port, "n1.localhost", "/health").await.unwrap();
    assert_eq!(own.status(), 200, "the node's own address");

    let node = &c.nodes[0].as_ref().unwrap().node;
    let named = format!("http://chat.localhost:{port}");
    let labelled = format!("http://{label}.localhost:{port}");
    assert_eq!(node.app_origin_package(&named).as_deref(), Some(PACKAGE));
    let site = |origin: &str| node.sys(|s| node.app_origin_site_in(s, origin));
    assert_eq!(site(&named), site(&labelled));

    let refused = set(json!({ "Chat": PACKAGE })).await.unwrap_err();
    assert_eq!(refused.code(), Some("REJECTED"), "{refused:?}");
    let _none = set(json!({})).await.unwrap();
    assert_eq!(
        get(port, "chat.localhost", "/0.1.0/")
            .await
            .unwrap()
            .status(),
        404
    );
}

/// `GET /packages/{package}/{version}/frontend` answers, to anyone signed out, every file the
/// node serves for a release's frontend with the SHA-256 of the bytes it serves at
/// `/{version}/{path}`: what a client that attested the node checks the page against. A release
/// that ships no frontend, and one the cluster does not hold, answer `404`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_releases_frontend_digests_match_the_files_it_serves() {
    use sha2::Digest;
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let html: &[u8] = b"<!doctype html><html><head><script type=\"module\" src=\"./assets/app.js\"></script></head><body></body></html>";
    let js: &[u8] = b"console.log('digests')";
    let _ = alice
        .packages()
        .upload(
            mpk_full(
                "com.test.digests",
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[],
                &[
                    ("frontend/index.html", html),
                    ("frontend/assets/app.js", js),
                ],
                None,
            ),
            None,
        )
        .await
        .unwrap();
    let _ = alice
        .packages()
        .upload(
            mpk(
                "com.test.nofront",
                "0.1.0",
                &variant(&kv_wasm(), "n"),
                &publisher,
            ),
            None,
        )
        .await
        .unwrap();

    let anyone = c.client(1);
    let listing = |path: String| {
        let anyone = &anyone;
        async move {
            anyone
                .transport()
                .json(Request::new(Method::GET, path))
                .await
        }
    };
    let digests = listing("packages/com.test.digests/0.1.0/frontend".into())
        .await
        .unwrap();
    assert_eq!(digests["entry"], "index.html");
    let files: BTreeMap<String, (String, u64)> = digests["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| {
            (
                f["path"].as_str().unwrap().to_owned(),
                (
                    f["sha256"].as_str().unwrap().to_owned(),
                    f["size"].as_u64().unwrap(),
                ),
            )
        })
        .collect();
    assert_eq!(
        files.keys().cloned().collect::<Vec<_>>(),
        ["assets/app.js", "index.html"]
    );

    // The files page by path like every list.
    let paged = crate::common::paging::check(|cursor, limit| {
        let mut req = Request::new(Method::GET, "packages/com.test.digests/0.1.0/frontend");
        if let Some(c) = cursor {
            req = req.query("cursor", c);
        }
        if let Some(l) = limit {
            req = req.query("limit", l.to_string());
        }
        let anyone = &anyone;
        async move { anyone.transport().json(req).await }
    })
    .await;
    assert_eq!(paged.len(), 2);

    // Each digest is the hash of the bytes the package's origin serves at that path.
    let label = calimero_node::app_host::label("com.test.digests");
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let host = format!("{label}.localhost");
    let web = reqwest::Client::builder()
        .resolve(&host, ([127, 0, 0, 1], port).into())
        .build()
        .unwrap();
    for (path, (sha256, size)) in &files {
        let served = web
            .get(format!("http://{host}:{port}/0.1.0/{path}"))
            .send()
            .await
            .unwrap()
            .bytes()
            .await
            .unwrap();
        assert_eq!(
            &hex::encode(sha2::Sha256::digest(&served)),
            sha256,
            "{path}"
        );
        assert_eq!(served.len() as u64, *size, "{path}");
    }

    for missing in [
        "packages/com.test.nofront/0.1.0/frontend",
        "packages/com.test.digests/9.9.9/frontend",
        "packages/com.test.unknown/0.1.0/frontend",
    ] {
        let e = listing(missing.into()).await.unwrap_err().to_string();
        assert!(e.starts_with("404"), "{missing}: {e}");
    }
}

/// A release whose file paths are longer than a cursor can carry still pages to every file.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn frontend_files_with_long_paths_page_to_every_file() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let long = |ch: char, dirs: usize| {
        let dir = ch.to_string().repeat(100);
        format!("frontend/{}f.js", format!("{dir}/").repeat(dirs))
    };
    let names = [long('a', 4), long('b', 5), long('c', 6)];
    let html: &[u8] = b"<!doctype html><html></html>";
    let mut files: Vec<(&str, &[u8])> = vec![("frontend/index.html", html)];
    files.extend(names.iter().map(|n| (n.as_str(), html)));
    let _ = alice
        .packages()
        .upload(
            mpk_full(
                "com.test.longpaths",
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[],
                &files,
                None,
            ),
            None,
        )
        .await
        .unwrap();

    let anyone = c.client(0);
    let paged = crate::common::paging::walk(|cursor, limit| {
        let mut req = Request::new(Method::GET, "packages/com.test.longpaths/0.1.0/frontend");
        if let Some(c) = cursor {
            req = req.query("cursor", c);
        }
        if let Some(l) = limit {
            req = req.query("limit", l.to_string());
        }
        let anyone = &anyone;
        async move { anyone.transport().json(req).await }
    })
    .await;
    let mut got: Vec<&str> = paged.iter().map(|f| f["path"].as_str().unwrap()).collect();
    got.sort_unstable();
    let mut want: Vec<&str> = names.iter().map(|n| &n["frontend/".len()..]).collect();
    want.push("index.html");
    want.sort_unstable();
    assert_eq!(got, want);
}

/// A page served under staging's apps domain names staging's attestation
/// mirror in its `connect-src`: mero-js on that page fetches the release and
/// Intel's collateral there, and with production's mirror in the policy the
/// browser refused both, so no staging page got past checking its node.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_page_on_staging_may_reach_stagings_attestation_mirror() {
    const STAGING: &str = "apps.relay.staging.cloud.calimero.network";
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(1, |cfg| {
        cfg.apps_domain = Some(STAGING.into());
        cfg.registry = Some(url.clone());
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[6; 32]);
    let html: &[u8] = b"<!doctype html><html><body></body></html>";
    registry.publish(
        "com.test.site",
        "0.1.0",
        mpk_full(
            "com.test.site",
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[],
            &[("frontend/index.html", html)],
            None,
        ),
    );
    let _ = alice
        .packages()
        .install("com.test.site", "0.1.0", None)
        .await
        .unwrap();

    let label = calimero_node::app_host::label("com.test.site");
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let host = format!("{label}.{STAGING}");
    let web = reqwest::Client::builder()
        .resolve(&host, ([127, 0, 0, 1], port).into())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let page = web
        .get(format!("http://{host}:{port}/0.1.0/"))
        .header("accept", "text/html")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 200);
    let csp = page.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(
        csp.contains("https://staging.cloud.calimero.network"),
        "staging's mirror is reachable: {csp}"
    );
    assert!(
        !csp.contains("https://cloud.calimero.network"),
        "production's mirror is not staging's: {csp}"
    );
}

/// A page is framed by another website only when three parties agree
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)):
/// a release that marks `widget/*` lists it in the well-known file, and its instance's route
/// redirects as before until the owner names a website; then the marked page is served at the
/// instance's URL with the same bytes and headers as on the release's route, the website added
/// to `frame-ancestors` and `no-cache`, and the instance's well-known file names the website,
/// while an unmarked page, the release's own route, an organization that switched embedding off
/// and an emptied list frame nothing. A list the API refuses is refused before the passkey, and
/// someone outside the organization learns nothing of the instance.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_marked_page_is_framed_on_its_instance_route_by_the_owners_sites_while_its_org_allows() {
    const DOMAIN: &str = "apps.test";
    const SHOP: &str = "https://shop.example.com";
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(1, |cfg| {
        cfg.apps_domain = Some(DOMAIN.into());
        cfg.registry = Some(url.clone());
    })
    .await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let (bob, _bpk) = signed_up(&c, 0, "bob").await;
    let org = alice
        .orgs()
        .create("Alice org", None, None)
        .await
        .unwrap()
        .org_id;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let index: &[u8] = b"<!doctype html><html><body>index</body></html>";
    let widget: &[u8] =
        b"<!doctype html><html><body><script src=\"app.js\"></script></body></html>";
    registry.publish(
        "com.test.embed",
        "0.1.0",
        mpk_edited(
            "com.test.embed",
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[],
            &[
                ("frontend/index.html", index),
                ("frontend/widget/index.html", widget),
                ("frontend/widget/app.js", b"console.log('w')"),
                ("frontend/assets/app.js", b"console.log('a')"),
            ],
            |m| {
                if let Some(f) = m.frontend.as_mut() {
                    f.embed = vec!["widget/*".into()];
                }
            },
        ),
    );
    let _ = alice
        .packages()
        .install("com.test.embed", "0.1.0", None)
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(AppCreateRequest {
            name: Some("shop".to_owned()),
            package: Some("com.test.embed".to_owned()),
            org: Some(org.clone()),
            ..AppCreateRequest::default()
        })
        .await
        .unwrap()
        .app_id;

    let label = calimero_node::app_host::label("com.test.embed");
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let host = format!("{label}.{DOMAIN}");
    let web = reqwest::Client::builder()
        .resolve(&host, ([127, 0, 0, 1], port).into())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let get = |path: String| {
        let web = &web;
        let at = format!("http://{host}:{port}{path}");
        async move {
            web.get(at)
                .header("accept", "text/html")
                .send()
                .await
                .unwrap()
        }
    };
    let ancestors = |r: &reqwest::Response| {
        let csp = r.headers()["content-security-policy"].to_str().unwrap();
        csp.split(';')
            .map(str::trim)
            .find(|d| d.starts_with("frame-ancestors"))
            .unwrap()
            .to_owned()
    };
    let known = |path: String| {
        let get = &get;
        async move { get(path).await.json::<Value>().await.unwrap() }
    };
    let instance = format!("/app/{app}");
    let well_known = format!("{instance}/.well-known/calimero.json");

    let listed = known("/.well-known/calimero.json".to_owned()).await;
    assert_eq!(
        listed["embed"],
        json!({ "0.1.0": ["widget/*"] }),
        "{listed}"
    );
    // No website named: the instance's route redirects, as it always did.
    assert_eq!(get(format!("{instance}/widget/")).await.status(), 302);
    let own = known(well_known.clone()).await;
    assert_eq!(own["app"], json!(app), "{own}");
    assert!(own.get("embedSites").is_none(), "{own}");

    // Refused before the passkey is asked for; someone outside the organization sees nothing.
    let refused = |e: calimero_client::Error| match e {
        calimero_client::Error::Api { status, code, .. } => (status, code),
        other => panic!("{other:?}"),
    };
    for (sites, code) in [
        (vec!["*".to_owned()], "BAD_EMBED_SITE"),
        (
            vec!["https://shop.example.com:8443".to_owned()],
            "BAD_EMBED_SITE",
        ),
        (vec![SHOP.to_owned(), SHOP.to_owned()], "BAD_EMBED_SITE"),
        (
            (0..17)
                .map(|i| format!("https://s{i}.example.com"))
                .collect(),
            "TOO_MANY_EMBED_SITES",
        ),
    ] {
        let e = alice
            .apps()
            .embed_sites_set(&app, sites, None)
            .await
            .unwrap_err();
        assert_eq!(refused(e), (400, code.to_owned()));
    }
    let e = bob
        .apps()
        .embed_sites_set(&app, vec![SHOP.to_owned()], None)
        .await
        .unwrap_err();
    assert_eq!(refused(e).0, 404);

    let set = alice
        .apps()
        .embed_sites_set(&app, vec![SHOP.to_owned()], Some(&mut apk))
        .await
        .unwrap();
    assert_eq!(
        (set.sites.clone(), set.allow_embedding),
        (vec![SHOP.to_owned()], true)
    );
    assert_eq!(
        alice.apps().embed_sites_get(&app).await.unwrap().sites,
        set.sites
    );

    // The marked page at the instance's URL: the release's bytes and headers, framed by the shop.
    let framed = get(format!("{instance}/widget/")).await;
    let released = get("/0.1.0/widget/".to_owned()).await;
    assert_eq!(
        (framed.status().as_u16(), released.status().as_u16()),
        (200, 200)
    );
    assert_eq!(ancestors(&framed), format!("frame-ancestors 'self' {SHOP}"));
    assert_eq!(
        ancestors(&released),
        "frame-ancestors 'self'",
        "the release's route"
    );
    assert_eq!(framed.headers()["cache-control"], "no-cache");
    for h in ["content-type", "x-content-type-options", "referrer-policy"] {
        assert_eq!(framed.headers()[h], released.headers()[h], "{h}");
    }
    let csp = |r: &reqwest::Response| {
        r.headers()["content-security-policy"]
            .to_str()
            .unwrap()
            .to_owned()
    };
    assert_eq!(
        csp(&framed),
        csp(&released).replace(
            "frame-ancestors 'self';",
            &format!("frame-ancestors 'self' {SHOP};")
        )
    );
    assert_eq!(
        framed.bytes().await.unwrap(),
        released.bytes().await.unwrap()
    );
    // Its marked script is served beside it; an unmarked file or page redirects to the release.
    let script = get(format!("{instance}/widget/app.js")).await;
    assert_eq!(script.status(), 200);
    assert_eq!(get(format!("{instance}/assets/app.js")).await.status(), 302);
    assert_eq!(get(format!("{instance}/")).await.status(), 302);
    let own = known(well_known.clone()).await;
    assert_eq!(own["embedSites"], json!([SHOP]), "{own}");

    // The organization switches embedding off: nothing is framed, the list stays.
    let _ = alice
        .orgs()
        .settings(&org, None, None, Some(false), Some(&mut apk))
        .await
        .unwrap();
    assert_eq!(get(format!("{instance}/widget/")).await.status(), 302);
    assert!(known(well_known.clone()).await.get("embedSites").is_none());
    let read = alice.apps().embed_sites_get(&app).await.unwrap();
    assert_eq!(
        (read.sites, read.allow_embedding),
        (vec![SHOP.to_owned()], false)
    );
    let _ = alice
        .orgs()
        .settings(&org, None, None, Some(true), Some(&mut apk))
        .await
        .unwrap();
    assert_eq!(get(format!("{instance}/widget/")).await.status(), 200);

    // An emptied list frames nothing again.
    let _ = alice
        .apps()
        .embed_sites_set(&app, Vec::new(), Some(&mut apk))
        .await
        .unwrap();
    assert_eq!(get(format!("{instance}/widget/")).await.status(), 302);
}

/// Below the cluster version that brings `embedSites`, naming an instance's websites and the
/// organization's `allowEmbedding` are refused `409 FEATURE_NOT_ACTIVE` before the passkey is
/// asked for, while its other settings change as before.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn embed_sites_wait_for_their_cluster_version() {
    let c = Cluster::start_with(1, |cfg| {
        calimero_node::testing::advertise_cluster_version(&cfg.public_url, Some("1.0.2"));
    })
    .await;
    let (alice, mut apk) = signed_up(&c, 0, "alice").await;
    let org = alice
        .orgs()
        .create("Alice org", None, None)
        .await
        .unwrap()
        .org_id;
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
    let _ = alice
        .packages()
        .upload(mpk("com.test.gate", "0.1.0", &kv_wasm(), &publisher), None)
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(AppCreateRequest {
            name: Some("gate".to_owned()),
            package: Some("com.test.gate".to_owned()),
            org: Some(org.clone()),
            ..AppCreateRequest::default()
        })
        .await
        .unwrap()
        .app_id;
    let code = |e: calimero_client::Error| e.code().map(str::to_owned);
    let e = alice
        .apps()
        .embed_sites_set(&app, vec!["https://shop.example.com".to_owned()], None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("FEATURE_NOT_ACTIVE"));
    let e = alice
        .orgs()
        .settings(&org, None, None, Some(false), None)
        .await
        .unwrap_err();
    assert_eq!(code(e).as_deref(), Some("FEATURE_NOT_ACTIVE"));
    let set = alice
        .orgs()
        .settings(&org, Some(false), None, None, Some(&mut apk))
        .await
        .unwrap();
    assert!(!set.allow_guests);
}

/// A release an older node installed is recorded without the pages it marks for framing (it
/// drops `frontendEmbed`), so none of them is framed. An update from it to a release marking
/// the same pages frames pages that were not: the node shows it red (`embedAdded`) and applies
/// it as the log judges it, never green from the manifests and then refused
/// `409 UPGRADE_CLASS_MISMATCH`
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_update_from_a_release_recorded_without_its_framed_pages_is_red() {
    use sha2::Digest;
    const PACKAGE: &str = "com.test.embedold";
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(1, |cfg| {
        cfg.apps_domain = Some("apps.test".into());
        cfg.registry = Some(url.clone());
    })
    .await;
    let (alice, mut pk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[8; 32]);
    let html: &[u8] = b"<!doctype html><html><body></body></html>";
    let release = |version: &str| {
        mpk_edited(
            PACKAGE,
            version,
            &kv_wasm(),
            &publisher,
            &[],
            &[
                ("frontend/index.html", html),
                ("frontend/widget/index.html", html),
            ],
            |m| {
                if let Some(f) = m.frontend.as_mut() {
                    f.embed = vec!["widget/*".into()];
                }
            },
        )
    };
    let older = release("0.1.0");
    registry.publish(PACKAGE, "0.1.0", older.clone());
    registry.publish(PACKAGE, "0.2.0", release("0.2.0"));
    let _ = alice
        .packages()
        .install(PACKAGE, "0.2.0", None)
        .await
        .unwrap();
    // 0.1.0 as an older node logs it: the same release, without `frontendEmbed`.
    let node = &c.nodes[0].as_ref().unwrap().node;
    let (signer_id, mut recorded) = node.sys(|s| {
        let p = &s.packages.records[PACKAGE];
        (p.signer_id.clone(), p.versions["0.2.0"].clone())
    });
    recorded.version = "0.1.0".into();
    recorded.mpk = hex::encode(sha2::Sha256::digest(&older));
    recorded.mpk_size = older.len() as u64;
    recorded.frontend_embed = Vec::new();
    let _ok = node
        .sys_write(&calimero_node::system::SystemCmd::InstallPackage {
            package: PACKAGE.into(),
            signer_id,
            release: recorded,
        })
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(
            json!({ "name": "old", "package": PACKAGE, "version": "0.1.0" }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let update: Value = alice
        .transport()
        .json(Request::new(Method::GET, format!("apps/{app}/update")))
        .await
        .unwrap();
    let available = &update["available"];
    assert_eq!(available["version"], "0.2.0", "{update}");
    assert_eq!(available["class"], "red", "{update}");
    assert_eq!(
        available["reasons"],
        json!([{ "code": "embedAdded", "member": null, "package": PACKAGE, "patterns": ["widget/*"] }]),
        "{update}"
    );
    let _ = alice
        .apps()
        .upgrade(&app, typed(json!({ "version": "0.2.0" })), Some(&mut pk))
        .await
        .unwrap();
    let last = node.sys(|s| s.apps.records[&app].last_upgrade.clone().unwrap());
    assert!(last.ok, "{last:?}");
    assert!(
        last.reasons
            .iter()
            .any(|r| matches!(r, calimero_bundle::update::Reason::EmbedAdded { .. })),
        "{last:?}"
    );
}

/// App frontends: each package's frontend on its own origin (and on its
/// cluster's host for it, `cluster_label`), served from the
/// release's verified `.mpk` under a strict CSP, with client routes and deep
/// links; and a passkey session opened from that origin is bound to the
/// package, reaching its apps and nothing else of the account.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn app_frontends_are_served_and_their_sessions_are_bound() {
    let registry = FakeRegistry::default();
    let url = registry.serve().await;
    let c = Cluster::start_with(3, |cfg| {
        cfg.apps_domain = Some("localhost".into());
        cfg.registry = Some(url.clone());
    })
    .await;
    let (alice, _apk) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[6; 32]);
    let html: &[u8] = b"<!doctype html><html><head><script type=\"module\" src=\"./assets/app.js\"></script></head><body></body></html>";
    // A public release (the registry serves it to anyone), so a stranger's session on
    // its frontend creates from it.
    registry.publish(
        "com.test.site",
        "0.1.0",
        mpk_full(
            "com.test.site",
            "0.1.0",
            &kv_wasm(),
            &publisher,
            &[],
            &[
                ("frontend/index.html", html),
                ("frontend/assets/app.js", b"console.log(1)"),
            ],
            None,
        ),
    );
    let _ = alice
        .packages()
        .install("com.test.site", "0.1.0", None)
        .await
        .unwrap();
    let _ = alice
        .packages()
        .upload(
            mpk(
                "com.test.other",
                "0.1.0",
                &variant(&kv_wasm(), "o"),
                &publisher,
            ),
            None,
        )
        .await
        .unwrap();
    let other = alice
        .apps()
        .create(typed(
            json!({ "name": "other", "package": "com.test.other", "grants": [{ "kind": "anyone" }] }),
        ))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();

    let label = calimero_node::app_host::label("com.test.site");
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let host = format!("{label}.localhost");
    let origin = format!("http://{host}:{port}");
    let web = reqwest::Client::builder()
        .resolve(&host, ([127, 0, 0, 1], port).into())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let get = |path: &str, accept: &str| {
        web.get(format!("{origin}{path}"))
            .header("accept", accept)
            .send()
    };

    let root = get("/", "text/html").await.unwrap();
    assert_eq!(root.status(), 302);
    assert_eq!(root.headers()["location"], "/0.1.0/");
    let page = get("/0.1.0/", "text/html").await.unwrap();
    assert_eq!(page.status(), 200);
    let csp = page.headers()["content-security-policy"]
        .to_str()
        .unwrap()
        .to_owned();
    assert!(csp.contains("default-src 'self'"), "{csp}");
    assert!(
        csp.contains(&c.urls[0].trim_end_matches('/').to_owned()),
        "the API is reachable: {csp}"
    );
    assert!(
        csp.contains("https://cloud.calimero.network"),
        "the attestation mirror is reachable, or no page verifies a TDX node: {csp}"
    );
    assert_eq!(page.headers()["content-type"], "text/html; charset=utf-8");
    assert_eq!(page.bytes().await.unwrap().as_ref(), html);
    let js = get("/0.1.0/assets/app.js", "*/*").await.unwrap();
    assert_eq!(js.status(), 200);
    assert!(js.headers()["cache-control"]
        .to_str()
        .unwrap()
        .contains("immutable"));
    // A client route reloaded, and a deep link's relative asset.
    let route = get("/0.1.0/docs/42", "text/html").await.unwrap();
    assert_eq!(route.status(), 200);
    assert_eq!(route.bytes().await.unwrap().as_ref(), html);
    let deep = get("/0.1.0/docs/42/assets/app.js", "*/*").await.unwrap();
    assert_eq!(deep.status(), 200);
    // Nothing but files: no node route, no other method, no other package.
    assert_eq!(get("/health", "*/*").await.unwrap().status(), 404);
    assert_eq!(
        get("/attestation?nonce=00", "*/*").await.unwrap().status(),
        404
    );
    let post = web.post(format!("{origin}/0.1.0/")).send().await.unwrap();
    assert_eq!(post.status(), 404);
    let known = get("/.well-known/calimero.json", "*/*").await.unwrap();
    let known: Value = known.json().await.unwrap();
    assert_eq!(known["package"], json!("com.test.site"));
    assert_eq!(known["versions"], json!(["0.1.0"]));
    let stranger = format!("{}.localhost", "a".repeat(52));
    let web2 = reqwest::Client::builder()
        .resolve(&stranger, ([127, 0, 0, 1], port).into())
        .build()
        .unwrap();
    let r = web2
        .get(format!("http://{stranger}:{port}/health"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "an unknown label never reaches the node");

    // Signing up on the app's origin opens a session bound to its package.
    let carol = c.client(1);
    let mut carol_key = SoftAuthenticator::new("localhost", &origin);
    let _s = carol.sign_up(&mut carol_key, "carol").await.unwrap();
    let mine = carol
        .apps()
        .create(typed(json!({ "name": "mine", "package": "com.test.site" })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let _ = carol
        .apps()
        .call(
            &mine,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    // Not another package's app, even a public one; not the account's keys.
    assert!(carol
        .apps()
        .call(
            &other,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None
        )
        .await
        .is_err());
    assert!(carol.apps().get(&other).await.is_err());
    assert!(carol
        .apps()
        .create(typed(json!({ "name": "x", "package": "com.test.other" })))
        .await
        .is_err());
    assert!(carol
        .auth()
        .apikey_create(typed(json!({ "label": "k" })), Some(&mut carol_key))
        .await
        .map(|k| (k.key_id, k.key))
        .is_err());
    let listed = carol
        .apps()
        .list(None, None, None, None)
        .await
        .map(wire)
        .unwrap();
    assert!(
        listed["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a["appId"] != json!(other)),
        "{listed}"
    );
    // The binding survives a refresh.
    let _ = carol.refresh().await.unwrap();
    assert!(carol
        .auth()
        .apikey_create(typed(json!({ "label": "k" })), Some(&mut carol_key))
        .await
        .map(|k| (k.key_id, k.key))
        .is_err());
    assert!(carol
        .apps()
        .call(
            &other,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None
        )
        .await
        .is_err());

    // The package's host on this cluster, `cluster_label`, is the same site
    // and the same origin of the package; one made for another cluster is not.
    let cluster_host = format!(
        "{}.localhost",
        calimero_node::app_host::cluster_label(&c.name, "com.test.site")
    );
    let cluster_origin = format!("http://{cluster_host}:{port}");
    let on_cluster = reqwest::Client::builder()
        .resolve(&cluster_host, ([127, 0, 0, 1], port).into())
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap();
    let root = on_cluster
        .get(format!("{cluster_origin}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(root.headers()["location"], "/0.1.0/");
    let page = on_cluster
        .get(format!("{cluster_origin}/0.1.0/"))
        .send()
        .await
        .unwrap();
    assert_eq!(page.bytes().await.unwrap().as_ref(), html);
    let known: Value = on_cluster
        .get(format!("{cluster_origin}/.well-known/calimero.json"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(known["package"], json!("com.test.site"));
    let elsewhere = format!(
        "{}.localhost",
        calimero_node::app_host::cluster_label("another", "com.test.site")
    );
    let r = reqwest::Client::builder()
        .resolve(&elsewhere, ([127, 0, 0, 1], port).into())
        .build()
        .unwrap()
        .get(format!("http://{elsewhere}:{port}/"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 404, "another cluster's host is not served here");
    let carol_there = c.client(0);
    let mut there_key = SoftAuthenticator::with_key(&carol_key, "localhost", &cluster_origin);
    let _s = carol_there.sign_in(&mut there_key).await.unwrap();
    let _ = carol_there
        .apps()
        .call(
            &mine,
            "set",
            Some(json!({ "key": "k", "value": "w" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();
    assert!(carol_there
        .apps()
        .call(
            &other,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None
        )
        .await
        .is_err());
    assert!(carol_there
        .auth()
        .apikey_create(typed(json!({ "label": "k" })), Some(&mut there_key))
        .await
        .map(|k| (k.key_id, k.key))
        .is_err());

    // A passkey made on the frontend is the frontend's: the cluster's own origin refuses it.
    let mut home_key = SoftAuthenticator::with_key(&there_key, "localhost", ORIGIN);
    let e = c.client(2).sign_in(&mut home_key).await.unwrap_err();
    assert_eq!(crate::package_origins::status(&e), 401, "{e}");
}

/// A session opened on a package's frontend manages nothing of the account:
/// no organization, org-wide team, member or invite, and not even its own
/// package's apps' lifetime or access outside its package's teams (those
/// are `a_frontend_session_manages_its_own_packages_channels` in
/// `tests/it/org_app_teams.rs`). The same person on the cluster's origin can.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_frontend_session_manages_no_organization_and_no_app() {
    let c = Cluster::start_with(3, |cfg| cfg.apps_domain = Some("localhost".into())).await;
    let (alice, mut home_key) = signed_up(&c, 0, "alice").await;
    let _org = alice.orgs().create("Alice org", None, None).await.unwrap();
    let publisher = ed25519_dalek::SigningKey::from_bytes(&[6; 32]);
    let html: &[u8] = b"<!doctype html><html><body></body></html>";
    let _ = alice
        .packages()
        .upload(
            mpk_full(
                "com.test.site",
                "0.1.0",
                &kv_wasm(),
                &publisher,
                &[],
                &[("frontend/index.html", html)],
                None,
            ),
            None,
        )
        .await
        .unwrap();
    let app = alice
        .apps()
        .create(typed(json!({ "name": "mine", "package": "com.test.site" })))
        .await
        .map(wire)
        .unwrap()["appId"]
        .as_str()
        .unwrap()
        .to_owned();
    let org = alice
        .orgs()
        .create("Acme", None, None)
        .await
        .map(wire)
        .unwrap()["orgId"]
        .as_str()
        .unwrap()
        .to_owned();
    let token = alice
        .orgs()
        .invite_create(
            &org,
            typed(json!({ "role": "member" })),
            Some(&mut home_key),
        )
        .await
        .map(wire)
        .unwrap()["token"]
        .as_str()
        .unwrap()
        .to_owned();
    let (bob, _b) = signed_up(&c, 1, "bob").await;
    let bob_id = bob.auth().me().await.map(wire).unwrap()["accountId"]
        .as_str()
        .unwrap()
        .to_owned();

    // Alice signed in on the package's frontend origin: a bound session.
    let label = calimero_node::app_host::label("com.test.site");
    let port = url::Url::parse(&c.urls[0]).unwrap().port().unwrap();
    let origin = format!("http://{label}.localhost:{port}");
    let site = c.client(0);
    let mut site_key = SoftAuthenticator::with_key(&home_key, "localhost", &origin);
    let _s = site.sign_in(&mut site_key).await.unwrap();
    let _ = site
        .apps()
        .call(
            &app,
            "set",
            Some(json!({ "key": "k", "value": "v" })),
            None,
            None,
            None,
        )
        .await
        .unwrap();

    let forbidden = |what: &str, r: Result<Value, Error>| {
        let e = r.expect_err(what);
        assert!(matches!(e, Error::Api { status: 403, .. }), "{what}: {e}");
    };
    forbidden(
        "create an organization",
        site.orgs().create("Evil", None, None).await.map(wire),
    );
    forbidden(
        "add a member",
        site.orgs()
            .set_member(&org, &bob_id, OrgRole::Admin, None)
            .await
            .map(wire),
    );
    forbidden(
        "remove a member",
        site.orgs()
            .remove_member(&org, &bob_id, None)
            .await
            .map(wire),
    );
    forbidden(
        "create a team",
        site.orgs()
            .team_create(&org, "t", TeamJoin::Invite, None)
            .await
            .map(wire),
    );
    forbidden(
        "set capabilities",
        site.orgs()
            .capabilities(&org, 0, None, None, None)
            .await
            .map(wire),
    );
    forbidden(
        "set a member's rows in several teams",
        site.orgs()
            .member_set_teams(&org, &bob_id, typed(json!([{ "team": "x" }])), None)
            .await
            .map(wire),
    );
    forbidden(
        "rename the organization",
        site.orgs().rename(&org, "Evil", None).await.map(wire),
    );
    forbidden(
        "give a member every app added later",
        site.orgs()
            .all_apps(&org, &bob_id, true, None)
            .await
            .map(wire),
    );
    forbidden(
        "mint an invite",
        site.orgs()
            .invite_create(&org, typed(json!({ "role": "member" })), None)
            .await
            .map(wire),
    );
    forbidden(
        "redeem an invite",
        site.orgs().invite_redeem(&token).await.map(wire),
    );
    forbidden(
        "change an app's access",
        site.apps()
            .access(&app, vec![typed(json!({ "kind": "anyone" }))])
            .await
            .map(wire),
    );
    forbidden("delete an app", site.apps().delete(&app).await.map(wire));
    for named in [None, Some(org.as_str())] {
        let proof = site.auth().account_proof_prove(
            "4f2b9c0d1e3a5b7c9d0e1f2a3b4c5d6e",
            "mdma",
            named,
            Some(&mut site_key),
        );
        forbidden("prove the account to another party", proof.await.map(wire));
    }
    let still = alice.apps().get(&app).await.map(wire).unwrap();
    assert_ne!(still["grants"], json!([{ "kind": "anyone" }]), "{still}");

    // On the cluster's own origin the same account still can.
    let _ = alice
        .apps()
        .access(&app, vec![typed(json!({ "kind": "anyone" }))])
        .await
        .map(wire)
        .unwrap();
    let _ = alice.apps().delete(&app).await.unwrap();
}
