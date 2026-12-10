//! `meroctl cloud` against a stand-in for the Cloud's manager API: the session
//! is checked at `login`, kept owner-only, refreshed from the manager's
//! header, and `use` saves a cluster's node as the default node; an
//! organization's API key is made, listed and revoked with the session, and
//! then signs in on its own (saved, or `CALIMERO_CLOUD_API_KEY`) and is never
//! "refreshed".

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::path::Path;
use std::process::{Command, Output};
use std::sync::{Arc, Mutex};

use axum::extract::{Path as UrlPath, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use axum::routing::{delete, get};
use axum::Json;
use serde_json::{json, Value};

fn meroctl(home: &Path, args: &[String]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_meroctl"))
        .env("CALIMERO_HOME", home)
        .env_remove("CALIMERO_CLOUD_TOKEN")
        .env_remove("CALIMERO_CLOUD_API_KEY")
        .env_remove("CALIMERO_CLOUD_URL")
        .env_remove("CALIMERO_PROFILE")
        .args(args)
        .output()
        .unwrap()
}

fn ok(out: &Output) -> Value {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap_or(Value::Null)
}

type Tokens = Arc<Mutex<Vec<String>>>;

fn bearer(headers: &HeaderMap) -> String {
    headers["authorization"]
        .to_str()
        .unwrap()
        .trim_start_matches("Bearer ")
        .to_owned()
}

async fn orgs(State(seen): State<Tokens>, headers: HeaderMap) -> impl IntoResponse {
    let token = bearer(&headers);
    seen.lock().unwrap().push(token.clone());
    if token == "bad" {
        return (
            StatusCode::UNAUTHORIZED,
            HeaderMap::new(),
            Json(json!({"detail": "invalid session"})),
        );
    }
    // The manager rolls the session: the next request uses the new one.
    let mut h = HeaderMap::new();
    let _ = h.insert(
        "x-mdma-session-refresh",
        format!("{token}+").parse().unwrap(),
    );
    (
        StatusCode::OK,
        h,
        Json(json!([{ "id": "o1", "name": "Personal" }])),
    )
}

async fn clusters(State(seen): State<Tokens>, headers: HeaderMap) -> Json<Value> {
    seen.lock().unwrap().push(bearer(&headers));
    Json(json!([{
        "id": "c-1",
        "name": "prod eu",
        "nodes": [{ "node_id": "n1", "public_url": "https://n1.prod.example/" }],
    }]))
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_signs_in_lists_and_uses_a_cluster() {
    let seen: Tokens = Arc::default();
    let app = axum::Router::new()
        .route("/api/orgs", get(orgs))
        .route("/api/clusters", get(clusters))
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let _server = tokio::spawn(async move { axum::serve(listener, app).await });

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_owned();
    let run = |args: &[&str]| {
        let home = home.clone();
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        tokio::task::spawn_blocking(move || meroctl(&home, &args))
    };

    // Before login: a hint, not a request.
    let out = run(&["cloud", "orgs"]).await.unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("meroctl cloud login"));

    // A refused session is not saved.
    let out = run(&["cloud", "login", "--token", "bad", "--url", &url])
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(!home.join("meroctl/cloud.json").exists());

    let login = ok(&run(&["cloud", "login", "--token", "t", "--url", &url])
        .await
        .unwrap());
    assert_eq!(login["orgs"][0]["name"], "Personal");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(home.join("meroctl/cloud.json"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o077, 0, "the session is the owner's only");
    }

    // The refreshed session from login is the one sent next.
    let _ = ok(&run(&["cloud", "orgs"]).await.unwrap());
    let used = ok(&run(&["cloud", "use", "prod eu"]).await.unwrap());
    assert_eq!(used["node"], "prod-eu");
    assert_eq!(used["url"], "https://n1.prod.example/");
    assert_eq!(*seen.lock().unwrap(), ["bad", "t", "t+", "t++"]);

    // `use` saved it as the default node, attested (no mock).
    let nodes = ok(&run(&["node", "list"]).await.unwrap());
    assert_eq!(nodes["default"], "prod-eu");
    assert_eq!(nodes["nodes"]["prod-eu"]["allowMock"], false);

    let out = run(&["cloud", "use", "missing"]).await.unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("no cluster missing"));

    let _ = run(&["cloud", "logout"]).await.unwrap();
    assert!(!home.join("meroctl/cloud.json").exists());
}

/// A stand-in manager for one Cloud: its orgs and clusters, and the bearers
/// it was sent.
async fn manager(seen: Tokens) -> String {
    let app = axum::Router::new()
        .route("/api/orgs", get(orgs))
        .route("/api/clusters", get(clusters))
        .with_state(seen);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let _server = tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

/// `--profile staging` (or `CALIMERO_PROFILE=staging`) keeps its own Cloud
/// credential and saved nodes: a login to one Cloud is never sent to the
/// other, and `cloud use` on staging leaves production's default node alone.
#[tokio::test(flavor = "multi_thread")]
async fn each_profile_keeps_its_own_cloud_credential_and_nodes() {
    let (prod_seen, staging_seen): (Tokens, Tokens) = (Arc::default(), Arc::default());
    let prod = manager(Arc::clone(&prod_seen)).await;
    let staging = manager(Arc::clone(&staging_seen)).await;

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_owned();
    let run = |env: Vec<(&'static str, String)>, args: Vec<String>| {
        let home = home.clone();
        tokio::task::spawn_blocking(move || {
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            env_run(&home, &env, &args)
        })
    };
    let argv = |args: &[&str]| args.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();

    let _ = ok(&run(
        vec![],
        argv(&["cloud", "login", "--token", "p", "--url", &prod]),
    )
    .await
    .unwrap());
    assert!(home.join("meroctl/cloud.json").exists());

    // Staging has no credential yet: production's is not offered to it.
    let out = run(vec![], argv(&["--profile", "staging", "cloud", "orgs"]))
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("meroctl cloud login"));

    let _ = ok(&run(
        vec![],
        argv(&[
            "--profile",
            "staging",
            "cloud",
            "login",
            "--token",
            "s",
            "--url",
            &staging,
        ]),
    )
    .await
    .unwrap());
    assert!(home.join("meroctl/profiles/staging/cloud.json").exists());

    // The variable selects the profile as the flag does.
    let used = ok(&run(
        vec![("CALIMERO_PROFILE", "staging".to_owned())],
        argv(&["cloud", "use", "prod eu", "--as", "stg"]),
    )
    .await
    .unwrap());
    assert_eq!(used["node"], "stg");
    let _ = ok(&run(vec![], argv(&["cloud", "orgs"])).await.unwrap());

    // Each Cloud saw only its own login, rolled.
    assert_eq!(*prod_seen.lock().unwrap(), ["p", "p+"]);
    assert_eq!(*staging_seen.lock().unwrap(), ["s", "s+"]);

    // Staging's `use` set staging's default node, not production's.
    let staging_nodes = ok(
        &run(vec![], argv(&["--profile", "staging", "node", "list"]))
            .await
            .unwrap(),
    );
    assert_eq!(staging_nodes["default"], "stg");
    let prod_nodes = ok(&run(vec![], argv(&["node", "list"])).await.unwrap());
    assert!(prod_nodes["default"].is_null(), "{prod_nodes}");

    // Logging out of staging leaves production signed in.
    let _ = run(vec![], argv(&["--profile", "staging", "cloud", "logout"]))
        .await
        .unwrap();
    assert!(!home.join("meroctl/profiles/staging/cloud.json").exists());
    assert!(home.join("meroctl/cloud.json").exists());
}

/// What the stand-in saw: each request's method, path and bearer.
type Seen = Arc<Mutex<Vec<(String, String, String)>>>;

fn saw(seen: &Seen, method: &str, path: String, headers: &HeaderMap) {
    seen.lock()
        .unwrap()
        .push((method.to_owned(), path, bearer(headers)));
}

async fn key_orgs(State(seen): State<Seen>, headers: HeaderMap) -> impl IntoResponse {
    saw(&seen, "GET", "/api/orgs".into(), &headers);
    // Rolled like a session: a key must not take this as its new self.
    let mut h = HeaderMap::new();
    let _ = h.insert("x-mdma-session-refresh", "rolled".parse().unwrap());
    (
        h,
        Json(json!([
            { "id": "acme", "name": "Acme", "personal": false },
            { "id": "me-1a2b", "name": "Personal", "personal": true },
        ])),
    )
}

async fn key_list(
    State(seen): State<Seen>,
    UrlPath(org): UrlPath<String>,
    headers: HeaderMap,
) -> Json<Value> {
    saw(&seen, "GET", format!("/api/orgs/{org}/api-keys"), &headers);
    Json(json!([{ "id": 7, "name": "agent", "prefix": "ck_live_ab12" }]))
}

async fn key_create(
    State(seen): State<Seen>,
    UrlPath(org): UrlPath<String>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    saw(&seen, "POST", format!("/api/orgs/{org}/api-keys"), &headers);
    (
        StatusCode::CREATED,
        Json(
            json!({ "id": 7, "name": body["name"], "scopes": body["scopes"],
                "expires_in_days": body["expires_in_days"], "key": "ck_live_secret" }),
        ),
    )
}

async fn key_revoke(
    State(seen): State<Seen>,
    UrlPath((org, id)): UrlPath<(String, u64)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    saw(
        &seen,
        "DELETE",
        format!("/api/orgs/{org}/api-keys/{id}"),
        &headers,
    );
    (
        StatusCode::ACCEPTED,
        Json(json!({ "status": "revoked", "id": id })),
    )
}

async fn key_clusters(State(seen): State<Seen>, headers: HeaderMap) -> impl IntoResponse {
    saw(&seen, "GET", "/api/clusters".into(), &headers);
    if bearer(&headers) == "ck_live_revoked" {
        return (
            StatusCode::UNAUTHORIZED,
            Json(json!({ "detail": "revoked" })),
        );
    }
    (
        StatusCode::OK,
        Json(json!([{ "id": 12, "name": "prod", "nodes": [] }])),
    )
}

fn env_run(home: &Path, env: &[(&str, &str)], args: &[&str]) -> Output {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_meroctl"));
    let _ = cmd
        .env("CALIMERO_HOME", home)
        .env_remove("CALIMERO_CLOUD_TOKEN")
        .env_remove("CALIMERO_CLOUD_API_KEY")
        .env_remove("CALIMERO_CLOUD_URL")
        .env_remove("CALIMERO_PROFILE");
    for (k, v) in env {
        let _ = cmd.env(k, v);
    }
    cmd.args(args).output().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_makes_an_org_key_and_signs_in_with_it() {
    let seen: Seen = Arc::default();
    let app = axum::Router::new()
        .route("/api/orgs", get(key_orgs))
        .route("/api/orgs/{org}/api-keys", get(key_list).post(key_create))
        .route("/api/orgs/{org}/api-keys/{id}", delete(key_revoke))
        .route("/api/clusters", get(key_clusters))
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let _server = tokio::spawn(async move { axum::serve(listener, app).await });

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_owned();
    let run = |env: Vec<(&'static str, String)>, args: &[&str]| {
        let home = home.clone();
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        tokio::task::spawn_blocking(move || {
            let env: Vec<(&str, &str)> = env.iter().map(|(k, v)| (*k, v.as_str())).collect();
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            env_run(&home, &env, &args)
        })
    };
    let take = |seen: &Seen| std::mem::take(&mut *seen.lock().unwrap());
    let req = |m: &str, p: &str, b: &str| (m.to_owned(), p.to_owned(), b.to_owned());

    // A person signs in, then makes a key for the agent: the personal org by
    // default, scopes comma-separated or repeated.
    let _ = ok(
        &run(vec![], &["cloud", "login", "--token", "s", "--url", &url])
            .await
            .unwrap(),
    );
    let made = ok(&run(
        vec![],
        &[
            "cloud",
            "keys",
            "create",
            "agent",
            "--scope",
            "clusters:read,clusters:create",
            "--scope",
            "usage:read",
            "--expires-in-days",
            "30",
        ],
    )
    .await
    .unwrap());
    assert_eq!(made["key"], "ck_live_secret");
    assert_eq!(
        made["scopes"],
        json!(["clusters:read", "clusters:create", "usage:read"])
    );
    assert_eq!(made["expires_in_days"], 30);
    let listed = ok(&run(vec![], &["cloud", "keys", "ls", "--org", "acme"])
        .await
        .unwrap());
    assert_eq!(listed[0]["prefix"], "ck_live_ab12");
    let revoked = ok(
        &run(vec![], &["cloud", "keys", "revoke", "7", "--org", "acme"])
            .await
            .unwrap(),
    );
    assert_eq!(revoked["status"], "revoked");
    assert_eq!(
        take(&seen),
        [
            req("GET", "/api/orgs", "s"),
            req("GET", "/api/orgs", "rolled"),
            req("POST", "/api/orgs/me-1a2b/api-keys", "rolled"),
            req("GET", "/api/orgs/acme/api-keys", "rolled"),
            req("DELETE", "/api/orgs/acme/api-keys/7", "rolled"),
        ]
    );

    // An org path segment is a slug, never a path.
    let out = run(vec![], &["cloud", "keys", "ls", "--org", "../clusters"])
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("not an organization"));
    assert!(take(&seen).is_empty());

    // The key in the environment wins over the saved session, and nothing is saved.
    let saved = std::fs::read_to_string(home.join("meroctl/cloud.json")).unwrap();
    let env = vec![
        ("CALIMERO_CLOUD_API_KEY", "ck_live_secret".to_owned()),
        ("CALIMERO_CLOUD_URL", url.clone()),
    ];
    let _ = ok(&run(env.clone(), &["cloud", "clusters", "ls"])
        .await
        .unwrap());
    assert_eq!(take(&seen), [req("GET", "/api/clusters", "ck_live_secret")]);
    assert_eq!(
        std::fs::read_to_string(home.join("meroctl/cloud.json")).unwrap(),
        saved
    );

    // `login --api-key` checks it on a key's route and saves it; a rolled
    // header never replaces a key.
    let login = ok(&run(
        vec![],
        &[
            "cloud",
            "login",
            "--api-key",
            "ck_live_secret",
            "--url",
            &url,
        ],
    )
    .await
    .unwrap());
    assert_eq!(login["credential"], "api_key");
    let _ = ok(&run(vec![], &["cloud", "orgs"]).await.unwrap());
    let _ = ok(&run(vec![], &["cloud", "clusters", "ls"]).await.unwrap());
    assert_eq!(
        take(&seen),
        [
            req("GET", "/api/clusters", "ck_live_secret"),
            req("GET", "/api/orgs", "ck_live_secret"),
            req("GET", "/api/clusters", "ck_live_secret"),
        ]
    );

    // A refused key says so, and is not saved over the good one.
    let out = run(
        vec![],
        &[
            "cloud",
            "login",
            "--api-key",
            "ck_live_revoked",
            "--url",
            &url,
        ],
    )
    .await
    .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("refused the API key"));
    assert!(std::fs::read_to_string(home.join("meroctl/cloud.json"))
        .unwrap()
        .contains("ck_live_secret"));

    // One credential at a time.
    let out = run(
        vec![],
        &[
            "cloud",
            "login",
            "--token",
            "s",
            "--api-key",
            "k",
            "--url",
            &url,
        ],
    )
    .await
    .unwrap();
    assert!(!out.status.success());
}

async fn add_nodes(
    State(seen): State<Seen>,
    UrlPath(id): UrlPath<u64>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> (StatusCode, Json<Value>) {
    saw(
        &seen,
        "POST",
        format!("/api/dedicated/{id}/nodes {body}"),
        &headers,
    );
    if body["count"].as_u64() > Some(2) {
        return (
            StatusCode::CONFLICT,
            Json(
                json!({ "detail": "acme is approved for up to 5 nodes per cluster and this one has 5; more nodes need Calimero's approval" }),
            ),
        );
    }
    (
        StatusCode::CREATED,
        Json(json!({ "cluster_id": id, "added": [{ "node_id": 4 }] })),
    )
}

async fn remove_node(
    State(seen): State<Seen>,
    UrlPath((id, node)): UrlPath<(u64, u64)>,
    headers: HeaderMap,
) -> (StatusCode, Json<Value>) {
    saw(
        &seen,
        "DELETE",
        format!("/api/dedicated/{id}/nodes/{node}"),
        &headers,
    );
    (StatusCode::ACCEPTED, Json(json!({ "status": "deleting" })))
}

#[tokio::test(flavor = "multi_thread")]
async fn cloud_adds_and_removes_a_clusters_nodes() {
    let seen: Seen = Arc::default();
    let app = axum::Router::new()
        .route("/api/clusters", get(key_clusters))
        .route("/api/dedicated/{id}/nodes", axum::routing::post(add_nodes))
        .route("/api/dedicated/{id}/nodes/{node}", delete(remove_node))
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let _server = tokio::spawn(async move { axum::serve(listener, app).await });

    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path().to_owned();
    let run = |args: &[&str]| {
        let (home, url) = (home.clone(), url.clone());
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        tokio::task::spawn_blocking(move || {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            env_run(
                &home,
                &[
                    ("CALIMERO_CLOUD_API_KEY", "ck_live_k"),
                    ("CALIMERO_CLOUD_URL", &url),
                ],
                &args,
            )
        })
    };
    let req = |m: &str, p: &str| (m.to_owned(), p.to_owned(), "ck_live_k".to_owned());

    // By name: looked up first; by id: sent as is.
    let added = ok(&run(&[
        "cloud",
        "clusters",
        "add-nodes",
        "prod",
        "--role",
        "job",
        "--zone",
        "europe-west4-b",
    ])
    .await
    .unwrap());
    assert_eq!(added["added"][0]["node_id"], 4);
    let _ = ok(&run(&["cloud", "clusters", "remove-node", "12", "4"])
        .await
        .unwrap());
    assert_eq!(
        std::mem::take(&mut *seen.lock().unwrap()),
        [
            req("GET", "/api/clusters"),
            req(
                "POST",
                r#"/api/dedicated/12/nodes {"count":1,"role":"job","zone":"europe-west4-b"}"#
            ),
            req("DELETE", "/api/dedicated/12/nodes/4"),
        ]
    );

    // Past the quota: the Cloud's refusal, as it said it.
    let out = run(&["cloud", "clusters", "add-nodes", "12", "--count", "3"])
        .await
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("more nodes need Calimero's approval"));
    // A role the Cloud does not take is refused here, before any request.
    let out = run(&["cloud", "clusters", "add-nodes", "12", "--role", "worker"])
        .await
        .unwrap();
    assert!(!out.status.success());
    assert_eq!(seen.lock().unwrap().len(), 1);
    let out = run(&["cloud", "clusters", "add-nodes", "missing"])
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("no cluster missing"));
}
