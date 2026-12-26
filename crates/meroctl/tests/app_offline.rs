//! `meroctl app` without a node: `pack` (the cases `pack-component.py`'s test
//! held), `key`, `sign`, `inspect`. No network, no node.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::collections::BTreeMap;
use std::io::Read;
use std::path::Path;
use std::process::{Command, Output};

use serde_json::Value;

const COMPONENT: &[u8] = b"\0asm\x0d\0\x01\0";

fn meroctl(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_meroctl"))
        .current_dir(cwd)
        .env("CALIMERO_HOME", cwd.join("home"))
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

fn untar(mpk: &Path) -> BTreeMap<String, Vec<u8>> {
    let gz = flate2::read::GzDecoder::new(std::fs::File::open(mpk).unwrap());
    let mut tar = tar::Archive::new(gz);
    tar.entries()
        .unwrap()
        .map(|e| {
            let mut e = e.unwrap();
            let name = e.path().unwrap().to_string_lossy().into_owned();
            let mut data = Vec::new();
            let _ = e.read_to_end(&mut data).unwrap();
            (name, data)
        })
        .collect()
}

/// Packs `app.wasm` (unless `with_app` is false) with `extra`, answering the archive or the failure.
fn pack(dir: &Path, extra: &[&str], with_app: bool) -> Result<BTreeMap<String, Vec<u8>>, String> {
    std::fs::write(dir.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let mut args = vec![
        "app",
        "pack",
        "--package",
        "p",
        "--app-version",
        "1.0.0",
        "--out",
        "out.mpk",
    ];
    if with_app {
        args.extend(["--wasm", "app.wasm"]);
    }
    args.extend(extra);
    let out = meroctl(dir, &args);
    if out.status.success() {
        Ok(untar(&dir.join("out.mpk")))
    } else {
        Err(String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

fn manifest(files: &BTreeMap<String, Vec<u8>>) -> Value {
    serde_json::from_slice(&files["manifest.json"]).unwrap()
}

fn names(files: &BTreeMap<String, Vec<u8>>) -> Vec<&str> {
    files.keys().map(String::as_str).collect()
}

fn compute(dir: &Path) {
    std::fs::write(
        dir.join("compute.component.wasm"),
        [COMPONENT, b"compute"].concat(),
    )
    .unwrap();
}

#[test]
fn pack_ships_what_it_is_given_and_declares_it() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();

    // Without compute: no compute part. Signed, with the development key.
    let files = pack(d, &[], true).unwrap();
    assert_eq!(names(&files), ["app.wasm", "manifest.json"]);
    let m = manifest(&files);
    assert!(m.get("compute").is_none());
    assert_eq!(m["signature"]["algorithm"], "ed25519");
    assert_eq!(m["signerId"], calimero_dev_signer());

    // With compute: declared and carried.
    compute(d);
    let files = pack(d, &["--compute", "compute.component.wasm"], true).unwrap();
    assert_eq!(names(&files), ["app.wasm", "compute.wasm", "manifest.json"]);
    let m = manifest(&files);
    assert_eq!(m["compute"]["path"], "compute.wasm");
    assert_eq!(m["compute"]["size"], files["compute.wasm"].len());

    // Compute only.
    let files = pack(d, &["--compute", "compute.component.wasm"], false).unwrap();
    assert_eq!(names(&files), ["compute.wasm", "manifest.json"]);
    assert!(manifest(&files).get("wasm").is_none());

    std::fs::write(d.join("first.yaml"), "name: first\n").unwrap();

    // Recipes, each under recipes/.
    let files = pack(
        d,
        &[
            "--compute",
            "compute.component.wasm",
            "--recipe",
            "first.yaml",
        ],
        false,
    )
    .unwrap();
    assert_eq!(
        names(&files),
        ["compute.wasm", "manifest.json", "recipes/first.yaml"]
    );
    let m = manifest(&files);
    assert_eq!(m["recipes"][0]["path"], "recipes/first.yaml");
    std::fs::write(d.join("notes.txt"), "x").unwrap();
    assert!(pack(d, &["--recipe", "notes.txt"], true)
        .unwrap_err()
        .contains("recipe"));

    // A frontend build, under frontend/.
    std::fs::create_dir_all(d.join("dist/assets")).unwrap();
    std::fs::write(d.join("dist/index.html"), "<!doctype html><title>x</title>").unwrap();
    std::fs::write(d.join("dist/assets/app.js"), "export {}").unwrap();
    let files = pack(d, &["--frontend", "dist"], true).unwrap();
    assert_eq!(
        names(&files),
        [
            "app.wasm",
            "frontend/assets/app.js",
            "frontend/index.html",
            "manifest.json"
        ]
    );
    let f = &manifest(&files)["frontend"];
    assert_eq!(f["entry"], "frontend/index.html");
    assert_eq!(f["files"][1]["size"], files["frontend/index.html"].len());

    // Outbound prefixes and who upgrades.
    let files = pack(
        d,
        &[
            "--outbound",
            "https://api.example.com/v1/",
            "--outbound",
            "https://captcha.example/",
            "--upgrades",
            "publisher",
        ],
        true,
    )
    .unwrap();
    let m = manifest(&files);
    assert_eq!(m["outbound"][1], "https://captcha.example/");
    assert_eq!(m["upgrades"], "publisher");
}

fn calimero_dev_signer() -> &'static str {
    calimero_bundle::DEV_SIGNER_ID
}

#[test]
fn pack_refuses_what_the_node_would_refuse() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    // Neither an app nor a compute component.
    assert!(pack(d, &[], false)
        .unwrap_err()
        .contains("--wasm, --compute"));
    // Not a component.
    std::fs::write(d.join("bad.wasm"), "not wasm at all").unwrap();
    assert!(pack(d, &["--compute", "bad.wasm"], true)
        .unwrap_err()
        .contains("not a WASM component"));
    // Two recipes with one name.
    for sub in ["a", "b"] {
        std::fs::create_dir_all(d.join(sub)).unwrap();
        std::fs::write(d.join(sub).join("p.yaml"), "name: p\n").unwrap();
    }
    assert!(
        pack(d, &["--recipe", "a/p.yaml", "--recipe", "b/p.yaml"], true)
            .unwrap_err()
            .contains("same name")
    );
    // Frontend files the node refuses, and a build without its entry.
    for (name, code) in [
        ("bad name.html", "FRONTEND_UNSAFE_PATH"),
        ("tool.exe", "FRONTEND_UNSUPPORTED_TYPE"),
    ] {
        let dist = d.join(format!("dist-{code}"));
        std::fs::create_dir_all(&dist).unwrap();
        std::fs::write(dist.join("index.html"), "<p>").unwrap();
        std::fs::write(dist.join(name), "x").unwrap();
        let err = pack(d, &["--frontend", dist.to_str().unwrap()], true).unwrap_err();
        assert!(err.contains(code), "{name}: {err}");
    }
    std::fs::create_dir_all(d.join("noentry")).unwrap();
    std::fs::write(d.join("noentry/app.js"), "x").unwrap();
    assert!(pack(d, &["--frontend", "noentry"], true)
        .unwrap_err()
        .contains("FRONTEND_NO_ENTRY"));
    // A bad outbound prefix.
    assert!(pack(d, &["--outbound", "http://insecure.example/"], true)
        .unwrap_err()
        .contains("--outbound"));
}

#[test]
fn a_key_signs_and_inspect_verifies_what_pack_wrote() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let _ = ok(&meroctl(d, &["app", "signer", "new", "k.json"]));
    let id = meroctl(d, &["app", "signer", "id", "k.json"]);
    let signer = String::from_utf8(ok_raw(&id)).unwrap().trim().to_owned();
    assert!(signer.starts_with("did:key:z"), "{signer}");

    let _ = pack(d, &["--key", "k.json"], true).unwrap();
    let inspected = ok(&meroctl(d, &["app", "inspect", "out.mpk"]));
    assert_eq!(inspected["verified"], true);
    assert_eq!(inspected["signerId"], signer);
    assert_eq!(inspected["manifest"]["package"], "p");

    // A byte changed after signing is caught.
    let files = untar(&d.join("out.mpk"));
    let mut m = manifest(&files);
    m["appVersion"] = "9.9.9".into();
    let tampered = d.join("tampered.mpk");
    let gz = flate2::write::GzEncoder::new(
        std::fs::File::create(&tampered).unwrap(),
        flate2::Compression::default(),
    );
    let mut tar = tar::Builder::new(gz);
    for (name, data) in [
        ("manifest.json", serde_json::to_vec(&m).unwrap()),
        ("app.wasm", files["app.wasm"].clone()),
    ] {
        let mut h = tar::Header::new_gnu();
        h.set_size(data.len() as u64);
        h.set_mode(0o644);
        h.set_cksum();
        tar.append_data(&mut h, name, data.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap();
    assert!(!meroctl(d, &["app", "inspect", "tampered.mpk"])
        .status
        .success());

    // `sign` signs a manifest in place; without --key or --dev it refuses.
    std::fs::write(
        d.join("manifest.json"),
        r#"{"version":"1.0","package":"p","appVersion":"1.0.0","minRuntimeVersion":"0.1.0"}"#,
    )
    .unwrap();
    assert!(!meroctl(d, &["app", "sign", "manifest.json"])
        .status
        .success());
    let _ = ok(&meroctl(
        d,
        &["app", "sign", "manifest.json", "--key", "k.json"],
    ));
    let signed: Value =
        serde_json::from_slice(&std::fs::read(d.join("manifest.json")).unwrap()).unwrap();
    assert_eq!(signed["signerId"], signer);
}

fn ok_raw(out: &Output) -> Vec<u8> {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    out.stdout.clone()
}

#[test]
fn pack_reads_the_crate_metadata_of_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::create_dir_all(d.join("logic")).unwrap();
    std::fs::write(
        d.join("logic/Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.3.1\"\n\n[package.metadata.calimero]\npackage = \"com.example.x\"\nmin-runtime-version = \"1.0.0-rc.20\"\nfrontend-dir = \"../app/dist\"\n",
    )
    .unwrap();
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    // No frontend built yet: packed without one, with a note.
    let out = meroctl(d, &["app", "pack", "logic", "--wasm", "app.wasm"]);
    let answer = ok(&out);
    assert!(String::from_utf8_lossy(&out.stderr).contains("no frontend packed"));
    assert_eq!(answer["package"], "com.example.x");
    assert_eq!(answer["appVersion"], "0.3.1");
    let files = untar(&d.join("logic/dist/com.example.x-0.3.1.mpk"));
    assert_eq!(manifest(&files)["minRuntimeVersion"], "1.0.0-rc.20");
    // Built: packed from frontend-dir.
    std::fs::create_dir_all(d.join("app/dist")).unwrap();
    std::fs::write(
        d.join("app/dist/index.html"),
        "<!doctype html><title>x</title>",
    )
    .unwrap();
    let _ = ok(&meroctl(
        d,
        &[
            "app", "pack", "logic", "--wasm", "app.wasm", "--out", "with.mpk",
        ],
    ));
    assert!(untar(&d.join("with.mpk")).contains_key("frontend/index.html"));
}

/// `buildInfo` names the SDK the app was built with, from its `calimero-sdk`
/// git dependency, as `mero-component bundle` wrote it: the registry compares
/// whole manifests, so a bundle without it would read as a new release.
#[test]
fn pack_records_the_sdk_the_crate_builds_with() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\npackage = \"com.example.x\"\n\n[dependencies]\ncalimero-sdk = { git = \"https://github.com/calimero-network/core\", tag = \"1.0.0-rc.23\" }\n",
    )
    .unwrap();
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let _ = ok(&meroctl(
        d,
        &["app", "pack", ".", "--wasm", "app.wasm", "--out", "x.mpk"],
    ));
    assert_eq!(
        manifest(&untar(&d.join("x.mpk")))["buildInfo"],
        serde_json::json!({
            "sdkSource": "https://github.com/calimero-network/core",
            "sdkVersion": "1.0.0-rc.23"
        })
    );
    // A crate that inherits the SDK from its workspace names no source.
    std::fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\npackage = \"com.example.x\"\n\n[dependencies]\ncalimero-sdk = { workspace = true }\n",
    )
    .unwrap();
    let _ = ok(&meroctl(
        d,
        &["app", "pack", ".", "--wasm", "app.wasm", "--out", "y.mpk"],
    ));
    assert!(manifest(&untar(&d.join("y.mpk")))
        .get("buildInfo")
        .is_none());
}

/// `publish` sends the signed manifest's own fields and the whole `.mpk` as hex,
/// with the key as a bearer token; a refusal names the registry's code.
#[tokio::test(flavor = "multi_thread")]
async fn publish_pushes_the_bundle_to_the_registry() {
    use std::sync::{Arc, Mutex};

    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use axum::Json;

    type Seen = Arc<Mutex<Option<(String, Value)>>>;
    async fn push(
        State(seen): State<Seen>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> (StatusCode, Json<Value>) {
        let auth = headers["authorization"].to_str().unwrap().to_owned();
        let refused = body["appVersion"] == "0.0.1";
        *seen.lock().unwrap() = Some((auth, body));
        if refused {
            return (
                StatusCode::BAD_REQUEST,
                Json(
                    serde_json::json!({"error": "version_not_allowed", "message": "New version (0.0.1) must be greater than latest (1.0.0)."}),
                ),
            );
        }
        (
            StatusCode::CREATED,
            Json(serde_json::json!({"package": "p", "version": "1.0.0"})),
        )
    }
    let seen: Seen = Arc::default();
    let app = axum::Router::new()
        .route("/api/bundles/push", post(push))
        .with_state(Arc::clone(&seen));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let _server = tokio::spawn(async move { axum::serve(listener, app).await });

    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().to_owned();
    let run = |args: Vec<String>| {
        let d = d.clone();
        tokio::task::spawn_blocking(move || {
            meroctl(&d, &args.iter().map(String::as_str).collect::<Vec<_>>())
        })
    };
    let _ = pack(&d, &[], true).unwrap();
    let out = run(vec![
        "app".into(),
        "publish".into(),
        "out.mpk".into(),
        "--registry".into(),
        url.clone(),
        "--api-key".into(),
        "secret".into(),
        "--public".into(),
    ])
    .await
    .unwrap();
    assert_eq!(ok(&out)["version"], "1.0.0");
    let (auth, body) = seen.lock().unwrap().clone().unwrap();
    assert_eq!(auth, "Bearer secret");
    assert_eq!(body["package"], "p");
    assert_eq!(body["signature"]["algorithm"], "ed25519");
    assert_eq!(body["_visibility"], "public");
    assert!(body.get("migrations").is_none());
    assert_eq!(
        hex::decode(body["_binary"].as_str().unwrap()).unwrap(),
        std::fs::read(d.join("out.mpk")).unwrap()
    );

    // Only `/api/...` is called: a registry and a Cloud manager that serve
    // nothing but `/api/v2/...` are refused with their `404`, not tried there.
    async fn token(Json(body): Json<Value>) -> Json<Value> {
        assert_eq!(body["org"], "o");
        Json(serde_json::json!({"token": "publish-token"}))
    }
    let older: Seen = Arc::default();
    let app = axum::Router::new()
        .route("/api/v2/bundles/push", post(push))
        .route("/api/v2/registry/token", post(token))
        .with_state(Arc::clone(&older));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let older_url = format!("http://{}", listener.local_addr().unwrap());
    let _older = tokio::spawn(async move { axum::serve(listener, app).await });
    let out = run(vec![
        "app".into(),
        "publish".into(),
        "out.mpk".into(),
        "--registry".into(),
        older_url.clone(),
        "--api-key".into(),
        "ck_live_x".into(),
        "--org".into(),
        "o".into(),
        "--cloud".into(),
        older_url,
    ])
    .await
    .unwrap();
    assert!(!out.status.success());
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("404"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(older.lock().unwrap().is_none(), "nothing reached /api/v2");

    // A refusal comes back with the registry's code.
    let out = run(vec![
        "app".into(),
        "pack".into(),
        "--wasm".into(),
        "app.wasm".into(),
        "--package".into(),
        "p".into(),
        "--app-version".into(),
        "0.0.1".into(),
        "--out".into(),
        "old.mpk".into(),
    ])
    .await
    .unwrap();
    let _ = ok(&out);
    let out = run(vec![
        "app".into(),
        "publish".into(),
        "old.mpk".into(),
        "--registry".into(),
        url.clone(),
        "--api-key".into(),
        "secret".into(),
    ])
    .await
    .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("version_not_allowed"));

    // Never an API key over plain http to anything but loopback.
    let out = run(vec![
        "app".into(),
        "publish".into(),
        "out.mpk".into(),
        "--registry".into(),
        "http://registry.example".into(),
        "--api-key".into(),
        "secret".into(),
    ])
    .await
    .unwrap();
    assert!(String::from_utf8_lossy(&out.stderr).contains("https://"));
}

/// A bundle whose hex body would pass the registry's 4.5 MB request cap (Vercel's)
/// goes to storage first: `POST /api/bundles/upload-url`, the raw `.mpk` PUT to
/// the URL it returns with its headers replayed, then the push with
/// `_upload: { object }` and no `_binary`. A registry without the route gets the
/// inline push, and its refusal says the bundle is too large for it.
#[tokio::test(flavor = "multi_thread")]
async fn a_bundle_over_the_inline_limit_is_uploaded_to_storage_first() {
    use std::sync::{Arc, Mutex};

    use axum::extract::{DefaultBodyLimit, Path as UrlPath, State};
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::{post, put};
    use axum::Json;
    use rand_chacha::rand_core::{Rng, SeedableRng};

    #[derive(Default)]
    struct Registry {
        url: String,
        stored: Option<(String, Vec<u8>)>,
        pushed: Option<(String, Value)>,
        upload_auth: Option<String>,
    }
    type Shared = Arc<Mutex<Registry>>;
    async fn upload_url(State(r): State<Shared>, headers: HeaderMap) -> Json<Value> {
        let mut r = r.lock().unwrap();
        r.upload_auth = Some(headers["authorization"].to_str().unwrap().to_owned());
        let object = "uploads/owner/0b8a7e2c-5d1f-4c3a-9e6b-2f4d8c1a7b90.mpk";
        Json(serde_json::json!({
            "object": object,
            "url": format!("{}/storage/{object}", r.url),
            "method": "PUT",
            "headers": {
                "Content-Type": "application/octet-stream",
                "x-goog-content-length-range": "0,52428800"
            },
            "expiresAt": "2099-01-01T00:00:00Z"
        }))
    }
    async fn storage(
        State(r): State<Shared>,
        UrlPath(object): UrlPath<String>,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> StatusCode {
        // A signed URL takes exactly the signed headers, and never the API key.
        if headers.contains_key("authorization")
            || headers["x-goog-content-length-range"] != "0,52428800"
            || headers["content-type"] != "application/octet-stream"
        {
            return StatusCode::FORBIDDEN;
        }
        r.lock().unwrap().stored = Some((object, body.to_vec()));
        StatusCode::OK
    }
    // Vercel refuses a function body over 4.5 MB before the function runs.
    const VERCEL_BODY_LIMIT: usize = 4_500_000;
    // Vercel's edge proxy takes the request before it refuses it, so the
    // client reads a `413`. This registry reads the whole body too, then
    // refuses: axum's `DefaultBodyLimit` would answer from `Content-Length`
    // before reading any of it and close the connection while meroctl was
    // still writing, which meroctl reports as a broken pipe, not the refusal.
    async fn push(
        State(r): State<Shared>,
        headers: HeaderMap,
        body: axum::body::Bytes,
    ) -> (StatusCode, Json<Value>) {
        if body.len() > VERCEL_BODY_LIMIT {
            return (
                StatusCode::PAYLOAD_TOO_LARGE,
                Json(serde_json::json!({
                    "error": "FUNCTION_PAYLOAD_TOO_LARGE",
                    "message": "Request Entity Too Large"
                })),
            );
        }
        let body: Value = serde_json::from_slice(&body).unwrap();
        let auth = headers["authorization"].to_str().unwrap().to_owned();
        r.lock().unwrap().pushed = Some((auth, body));
        (
            StatusCode::CREATED,
            Json(serde_json::json!({"package": "p", "version": "1.0.0"})),
        )
    }
    let serve = |with_upload_url: bool| async move {
        let shared: Shared = Arc::default();
        let mut app = axum::Router::new().route(
            "/api/bundles/push",
            post(push).layer(DefaultBodyLimit::disable()),
        );
        if with_upload_url {
            app = app
                .route("/api/bundles/upload-url", post(upload_url))
                .route(
                    "/storage/{*object}",
                    put(storage).layer(DefaultBodyLimit::disable()),
                );
        }
        let app = app.with_state(Arc::clone(&shared));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        shared.lock().unwrap().url = url.clone();
        let _server = tokio::spawn(async move { axum::serve(listener, app).await });
        (url, shared)
    };

    // A frontend asset that does not compress: a 3 MB `.mpk`, 6 MB as hex.
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path().to_owned();
    std::fs::create_dir_all(d.join("dist/assets")).unwrap();
    std::fs::write(d.join("dist/index.html"), "<!doctype html><title>x</title>").unwrap();
    let mut asset = vec![0; 3 * 1024 * 1024];
    rand_chacha::ChaCha8Rng::seed_from_u64(7).fill_bytes(&mut asset);
    std::fs::write(d.join("dist/assets/photo.png"), asset).unwrap();
    let _ = pack(&d, &["--frontend", "dist"], true).unwrap();
    let mpk = std::fs::read(d.join("out.mpk")).unwrap();
    assert!(mpk.len() * 2 > VERCEL_BODY_LIMIT);

    let publish = |url: String| {
        let d = d.clone();
        tokio::task::spawn_blocking(move || {
            meroctl(
                &d,
                &[
                    "app",
                    "publish",
                    "out.mpk",
                    "--registry",
                    &url,
                    "--api-key",
                    "secret",
                ],
            )
        })
    };
    let (url, registry) = serve(true).await;
    let out = publish(url).await.unwrap();
    assert_eq!(ok(&out)["version"], "1.0.0");
    let (upload_auth, stored, pushed) = {
        let r = registry.lock().unwrap();
        (r.upload_auth.clone(), r.stored.clone(), r.pushed.clone())
    };
    assert_eq!(upload_auth.as_deref(), Some("Bearer secret"));
    let (object, stored) = stored.expect("the .mpk was PUT to storage");
    assert_eq!(stored, mpk);
    let (auth, body) = pushed.expect("pushed");
    assert_eq!(auth, "Bearer secret");
    assert_eq!(body["package"], "p");
    assert_eq!(body["_upload"], serde_json::json!({ "object": object }));
    assert!(body.get("_binary").is_none());

    // A registry without upload-url: the inline push, refused for its size.
    let (url, registry) = serve(false).await;
    let out = publish(url).await.unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(!out.status.success());
    assert!(stderr.contains("413"), "{stderr}");
    assert!(stderr.contains("upload-url"), "{stderr}");
    assert!(registry.lock().unwrap().pushed.is_none());
}

/// What a registry needs to list a new package: `metadata` (name, description,
/// icon, category), plus the slug, links, outbound and upgrades, from the crate's
/// `[package.metadata.calimero]` as `mero-component bundle` read them; flags win.
#[test]
fn pack_carries_the_display_metadata_a_registry_lists() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::create_dir_all(d.join("logic")).unwrap();
    std::fs::write(d.join("logic/icon.png"), b"\x89PNG\r\n\x1a\nrest").unwrap();
    std::fs::write(d.join("logic/GUIDE.md"), "# Guide\n").unwrap();
    std::fs::write(
        d.join("logic/Cargo.toml"),
        r#"[package]
name = "x"
version = "0.3.1"

[package.metadata.calimero]
package = "com.example.x"
name = "X Store"
description = "Keys and values"
author = "Example"
icon = "icon.png"
guide = "GUIDE.md"
category = "developer-tools"
tags = ["kv", "example"]
license = "MIT"
github = "https://github.com/example/x"
frontend = "https://x.example"
frontend-aliases = ["https://old.x.example"]
outbound = ["https://api.example.com/v1/"]
upgrades = "publisher"
"#,
    )
    .unwrap();
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let _ = ok(&meroctl(
        d,
        &[
            "app",
            "pack",
            "logic",
            "--wasm",
            "app.wasm",
            "--out",
            "x.mpk",
            "--outbound",
            "https://more.example/",
        ],
    ));
    let m = manifest(&untar(&d.join("x.mpk")));
    assert_eq!(m["metadata"]["name"], "X Store");
    assert_eq!(m["metadata"]["description"], "Keys and values");
    assert_eq!(m["metadata"]["author"], "Example");
    assert_eq!(m["metadata"]["category"], "developer-tools");
    assert_eq!(m["metadata"]["tags"], serde_json::json!(["kv", "example"]));
    assert_eq!(m["metadata"]["license"], "MIT");
    assert_eq!(m["metadata"]["guide"], "# Guide\n");
    assert!(m["metadata"]["icon"]
        .as_str()
        .unwrap()
        .starts_with("data:image/png;base64,"));
    assert_eq!(m["handlers"]["slug"], "com.example.x");
    assert_eq!(m["links"]["github"], "https://github.com/example/x");
    assert_eq!(m["links"]["frontend"], "https://x.example");
    assert_eq!(m["frontendAliases"][0], "https://old.x.example");
    assert_eq!(
        m["outbound"],
        serde_json::json!(["https://api.example.com/v1/", "https://more.example/"])
    );
    assert_eq!(m["upgrades"], "publisher");
    // Signed over all of it.
    assert_eq!(
        ok(&meroctl(d, &["app", "inspect", "x.mpk"]))["verified"],
        true
    );

    // Without a crate: the flags, and --name is what the rest describes.
    let _ = ok(&meroctl(
        d,
        &[
            "app",
            "pack",
            "--wasm",
            "app.wasm",
            "--package",
            "p",
            "--app-version",
            "1.0.0",
            "--out",
            "f.mpk",
            "--name",
            "P",
            "--description",
            "d",
            "--category",
            "games",
            "--icon",
            "logic/icon.png",
        ],
    ));
    let m = manifest(&untar(&d.join("f.mpk")));
    assert_eq!(m["metadata"]["name"], "P");
    assert_eq!(m["metadata"]["category"], "games");
    assert_eq!(m["handlers"]["slug"], "p");
    let out = meroctl(
        d,
        &[
            "app",
            "pack",
            "--wasm",
            "app.wasm",
            "--package",
            "p",
            "--app-version",
            "1.0.0",
            "--out",
            "g.mpk",
            "--description",
            "d",
        ],
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("give --name too"));
    // A file that is not a PNG is refused.
    let out = meroctl(
        d,
        &[
            "app",
            "pack",
            "--wasm",
            "app.wasm",
            "--package",
            "p",
            "--app-version",
            "1.0.0",
            "--out",
            "h.mpk",
            "--name",
            "P",
            "--icon",
            "app.wasm",
        ],
    );
    assert!(String::from_utf8_lossy(&out.stderr).contains("is not a PNG"));
}

fn sha256_hex(data: &[u8]) -> String {
    use sha2::Digest as _;
    hex::encode(sha2::Sha256::digest(data))
}

/// `--service NAME=PATH` packs a multi-service package: each service's
/// component (and compute component) under `services/`, declared
/// in the manifest's `services` as the node reads it, signed over all of it.
#[test]
fn pack_writes_a_package_of_several_services() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::write(d.join("directory.wasm"), [COMPONENT, b"directory"].concat()).unwrap();
    std::fs::write(d.join("room.wasm"), [COMPONENT, b"room"].concat()).unwrap();
    std::fs::write(
        d.join("room-compute.wasm"),
        [COMPONENT, b"compute"].concat(),
    )
    .unwrap();
    let _ = ok(&meroctl(d, &["app", "signer", "new", "k.json"]));
    let answer = ok(&meroctl(
        d,
        &[
            "app",
            "pack",
            "--package",
            "com.example.rooms",
            "--app-version",
            "1.0.0",
            "--service",
            "directory=directory.wasm",
            "--service",
            "room=room.wasm",
            "--service-compute",
            "room=room-compute.wasm",
            "--key",
            "k.json",
            "--out",
            "rooms.mpk",
        ],
    ));
    assert_eq!(answer["services"], serde_json::json!(["directory", "room"]));
    let files = untar(&d.join("rooms.mpk"));
    assert_eq!(
        names(&files),
        [
            "manifest.json",
            "services/directory.wasm",
            "services/room.compute.wasm",
            "services/room.wasm",
        ]
    );
    let m = manifest(&files);
    assert!(m.get("wasm").is_none() && m.get("compute").is_none());
    let services = m["services"].as_array().unwrap();
    assert_eq!(services.len(), 2);
    assert_eq!(services[0]["name"], "directory");
    assert!(services[0].get("compute").is_none());
    assert_eq!(services[1]["name"], "room");
    for (artifact, path) in [
        (&services[0]["wasm"], "services/directory.wasm"),
        (&services[1]["wasm"], "services/room.wasm"),
        (&services[1]["compute"], "services/room.compute.wasm"),
    ] {
        assert_eq!(artifact["path"], path);
        assert_eq!(artifact["hash"], sha256_hex(&files[path]));
        assert_eq!(artifact["size"], files[path].len());
    }
    // The bundle crate reads it as a multi-service manifest.
    let typed: calimero_bundle::BundleManifest = serde_json::from_value(m.clone()).unwrap();
    assert!(typed.is_multi_service());
    assert_eq!(typed.service_names(), ["directory", "room"]);

    // `inspect` opens it as a node does: signature and every artifact's hash.
    let inspected = ok(&meroctl(d, &["app", "inspect", "rooms.mpk"]));
    assert_eq!(inspected["verified"], true);
    assert_eq!(inspected["manifest"]["services"], m["services"]);
}

/// A crate layout of several services packs with no flags but the release's:
/// `services = [{ name, path }]` in DIR's `[package.metadata.calimero]`, or in
/// `[workspace.metadata.calimero]` of a virtual workspace (Studio's `logic/`).
#[test]
fn pack_reads_the_services_of_a_workspace_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::create_dir_all(d.join("logic/res")).unwrap();
    std::fs::write(
        d.join("logic/Cargo.toml"),
        r#"[workspace]
members = ["crates/directory", "crates/room"]

[workspace.package]
version = "0.2.0"

[workspace.dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "1.0.0-rc.23" }

[workspace.metadata.calimero]
package = "com.example.rooms"
name = "Rooms"
services = [
  { name = "directory", path = "res/directory.wasm" },
  { name = "room", path = "res/room.wasm" },
]
"#,
    )
    .unwrap();
    for s in ["directory", "room"] {
        std::fs::write(
            d.join(format!("logic/res/{s}.wasm")),
            [COMPONENT, s.as_bytes()].concat(),
        )
        .unwrap();
    }
    let answer = ok(&meroctl(d, &["app", "pack", "logic"]));
    assert_eq!(answer["package"], "com.example.rooms");
    assert_eq!(answer["appVersion"], "0.2.0");
    let files = untar(&d.join("logic/dist/com.example.rooms-0.2.0.mpk"));
    let m = manifest(&files);
    assert_eq!(m["services"][0]["name"], "directory");
    assert_eq!(m["services"][1]["wasm"]["path"], "services/room.wasm");
    assert_eq!(files["services/room.wasm"], [COMPONENT, b"room"].concat());
    assert_eq!(m["metadata"]["name"], "Rooms");
    assert_eq!(m["buildInfo"]["sdkVersion"], "1.0.0-rc.23");

    // A --service flag replaces the table's list.
    let _ = ok(&meroctl(
        d,
        &[
            "app",
            "pack",
            "logic",
            "--service",
            "solo=logic/res/room.wasm",
            "--out",
            "solo.mpk",
        ],
    ));
    let m = manifest(&untar(&d.join("solo.mpk")));
    assert_eq!(m["services"].as_array().unwrap().len(), 1);
    assert_eq!(m["services"][0]["name"], "solo");

    // --wasm packs one service: refused beside the table's services.
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let out = meroctl(d, &["app", "pack", "logic", "--wasm", "app.wasm"]);
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("--wasm"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn pack_refuses_services_it_cannot_pack() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::write(d.join("a.wasm"), [COMPONENT, b"a"].concat()).unwrap();
    std::fs::write(d.join("p.yaml"), "name: p\n").unwrap();
    let refused = |extra: &[&str]| -> String {
        let mut args = vec![
            "app",
            "pack",
            "--package",
            "p",
            "--app-version",
            "1.0.0",
            "--out",
            "out.mpk",
        ];
        args.extend(extra);
        let out = meroctl(d, &args);
        assert!(!out.status.success(), "{extra:?} was packed");
        String::from_utf8_lossy(&out.stderr).into_owned()
    };
    // The single-service flags beside --service.
    for flag in [&["--wasm", "a.wasm"][..], &["--compute", "a.wasm"]] {
        let mut extra = vec!["--service", "a=a.wasm"];
        extra.extend(flag);
        let err = refused(&extra);
        assert!(err.contains(flag[0]) && err.contains("--service"), "{err}");
    }
    // A service with no name, a name that is not a file name, one named twice.
    assert!(refused(&["--service", "a.wasm"]).contains("NAME=PATH"));
    assert!(refused(&["--service", "a/b=a.wasm"]).contains("service name"));
    assert!(refused(&["--service", "a.b=a.wasm"]).contains("service name"));
    assert!(refused(&["--service", "a=a.wasm", "--service", "a=a.wasm"]).contains("twice"));
    // A compute component for a service the package does not have.
    assert!(
        refused(&["--service", "a=a.wasm", "--service-compute", "b=a.wasm"])
            .contains("no service b")
    );
    // ... or with no --service at all.
    assert!(refused(&["--wasm", "a.wasm", "--service-compute", "a=a.wasm"]).contains("--service"));
    // Not a component.
    std::fs::write(d.join("bad.wasm"), "not wasm").unwrap();
    assert!(refused(&["--service", "a=bad.wasm"]).contains("not a WASM component"));
}

/// `[package.metadata.calimero.secrets]` is signed into the manifest as `secrets`, each a
/// credential bound to one host and one header or body field, so whoever deploys the app
/// sees what to supply and where it goes; a secret naming a host no outbound prefix covers,
/// or the earlier `hosts` shape, is refused as a node would refuse it.
#[test]
fn pack_declares_the_secrets_the_crate_names() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let crate_with = |secret_host: &str| {
        format!(
            "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\n\
             package = \"com.example.x\"\noutbound = [\"https://cloud-api.near.ai/v1/\"]\n\n\
             [package.metadata.calimero.secrets.NEAR_AI_API_KEY]\nhost = \"{secret_host}\"\n\
             paths = [\"/v1/\"]\nheader = \"authorization\"\nformat = \"Bearer {{}}\"\n\
             description = \"NEAR AI Cloud API key\"\nrequired = true\n"
        )
    };
    std::fs::write(d.join("Cargo.toml"), crate_with("cloud-api.near.ai")).unwrap();
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let _ = ok(&meroctl(
        d,
        &["app", "pack", ".", "--wasm", "app.wasm", "--out", "x.mpk"],
    ));
    assert_eq!(
        manifest(&untar(&d.join("x.mpk")))["secrets"],
        serde_json::json!({ "NEAR_AI_API_KEY": {
            "host": "cloud-api.near.ai",
            "paths": ["/v1/"],
            "header": "authorization",
            "format": "Bearer {}",
            "description": "NEAR AI Cloud API key",
            "required": true,
        } })
    );

    std::fs::write(d.join("Cargo.toml"), crate_with("evil.example")).unwrap();
    let out = meroctl(
        d,
        &["app", "pack", ".", "--wasm", "app.wasm", "--out", "y.mpk"],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("evil.example") && err.contains("outbound"),
        "{err}"
    );

    // The earlier shape names hosts and no place: refused, saying what a binding takes.
    std::fs::write(
        d.join("Cargo.toml"),
        crate_with("cloud-api.near.ai").replace(
            "host = \"cloud-api.near.ai\"",
            "hosts = [\"cloud-api.near.ai\"]",
        ),
    )
    .unwrap();
    let out = meroctl(
        d,
        &["app", "pack", ".", "--wasm", "app.wasm", "--out", "z.mpk"],
    );
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("bodyField"), "{err}");
}

/// `[package.metadata.calimero.uses]` is signed into the manifest as `uses`, each pinned to
/// the release and ABI digest `calimero.lock` records, the vendored ABI checked against
/// it; a lock that disagrees with Cargo.toml, or a vendored ABI that is not the pinned
/// one, is refused. Without a lock the references are packed unpinned, with a note.
#[test]
fn pack_declares_the_apps_the_crate_uses() {
    use sha2::Digest;
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"notes\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\n\
         package = \"com.example.notes\"\n\n[package.metadata.calimero.uses]\n\
         kv = { package = \"com.calimero.confidential-kv\", range = \"^0.1\", mode = \"create\" }\n",
    )
    .unwrap();
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let pack_to = |out: &str| meroctl(d, &["app", "pack", ".", "--wasm", "app.wasm", "--out", out]);

    // No lock: unpinned, with a note.
    let out = pack_to("a.mpk");
    let _ = ok(&out);
    assert!(String::from_utf8_lossy(&out.stderr).contains("no calimero.lock"));
    assert_eq!(
        manifest(&untar(&d.join("a.mpk")))["uses"],
        serde_json::json!({ "kv": { "package": "com.calimero.confidential-kv", "range": "^0.1", "mode": "create" } })
    );

    // Locked, with the vendored ABI it names.
    std::fs::create_dir_all(d.join("calimero/abi")).unwrap();
    let abi = br#"{"abiVersion":1}"#;
    std::fs::write(d.join("calimero/abi/kv.json"), abi).unwrap();
    let digest = format!("sha256:{}", hex::encode(sha2::Sha256::digest(abi)));
    let lock = |range: &str, abi: &str| {
        format!(
            "[[uses]]\nname = \"kv\"\npackage = \"com.calimero.confidential-kv\"\nversion = \"0.1.2\"\n\
             range = \"{range}\"\nmode = \"create\"\nabi = \"{abi}\"\n"
        )
    };
    std::fs::write(d.join("calimero.lock"), lock("^0.1", &digest)).unwrap();
    let _ = ok(&pack_to("b.mpk"));
    let uses = &manifest(&untar(&d.join("b.mpk")))["uses"]["kv"];
    assert_eq!(uses["version"], "0.1.2");
    assert_eq!(uses["abi"], serde_json::json!(digest));

    // The lock disagrees with Cargo.toml, or the vendored ABI is not the pinned one.
    std::fs::write(d.join("calimero.lock"), lock("^0.2", &digest)).unwrap();
    let out = pack_to("c.mpk");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("update the lock"));
    let other = format!("sha256:{}", "0".repeat(64));
    std::fs::write(d.join("calimero.lock"), lock("^0.1", &other)).unwrap();
    let out = pack_to("d.mpk");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("is not the ABI"));
}

/// `app uses update` pins a reference to a release inside its range and vendors its ABI,
/// which `app uses check` and `app pack` then read; a release outside the range, of another
/// package, or without a method the reference lists is refused before anything is written.
#[test]
fn uses_update_pins_and_vendors_what_pack_signs() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::write(
        d.join("Cargo.toml"),
        "[package]\nname = \"notes\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\n\
         package = \"com.example.notes\"\n\n[package.metadata.calimero.uses]\n\
         kv = { package = \"com.calimero.confidential-kv\", range = \"^0.1\", mode = \"attach\", methods = [\"get\"] }\n",
    )
    .unwrap();
    let abi = serde_json::json!({
        "abiVersion": 1,
        "methods": { "get": { "kind": "view", "params": [["key", "string"]], "returns": "option<string>", "allowApps": ["*"] } },
    });
    std::fs::write(d.join("kv-abi.json"), abi.to_string()).unwrap();
    let update = |version: &str| {
        meroctl(
            d,
            &[
                "app",
                "uses",
                "update",
                "kv",
                "--from",
                "kv-abi.json",
                "--version",
                version,
            ],
        )
    };

    let out = update("0.2.0");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("outside the declared range"));
    assert!(!d.join("calimero.lock").exists());
    // An ABI JSON names no version of its own.
    let out = meroctl(d, &["app", "uses", "update", "kv", "--from", "kv-abi.json"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--version"));

    let locked = ok(&update("0.1.3"));
    assert_eq!(locked["version"], "0.1.3");
    assert_eq!(locked["mode"], "attach");
    assert!(d.join("calimero/abi/kv.json").exists());
    let checked = ok(&meroctl(d, &["app", "uses", "check"]));
    assert_eq!(checked["uses"][0]["abi"], locked["abi"]);

    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let _ = ok(&meroctl(
        d,
        &["app", "pack", ".", "--wasm", "app.wasm", "--out", "a.mpk"],
    ));
    let uses = &manifest(&untar(&d.join("a.mpk")))["uses"]["kv"];
    assert_eq!(uses["version"], "0.1.3");
    assert_eq!(uses["abi"], locked["abi"]);
    assert_eq!(uses["methods"], serde_json::json!(["get"]));

    // A release without a listed method.
    let mut without = abi.clone();
    without["methods"] = serde_json::json!({});
    std::fs::write(d.join("kv-abi.json"), without.to_string()).unwrap();
    let out = update("0.1.4");
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("does not have"));
    assert_eq!(
        ok(&meroctl(d, &["app", "uses", "check"]))["uses"][0]["version"],
        "0.1.3"
    );
}

/// Writes a crate `name` under `root` (an empty library) with `tail` after its `[package]`.
fn fixture_crate(root: &Path, name: &str, tail: &str) {
    let dir = root.join(name);
    std::fs::create_dir_all(dir.join("src")).unwrap();
    std::fs::write(dir.join("src/lib.rs"), "").unwrap();
    std::fs::write(
        dir.join("Cargo.toml"),
        format!("[package]\nname = \"{name}\"\nversion = \"0.1.0\"\nedition = \"2021\"\n\n{tail}"),
    )
    .unwrap();
}

/// Packs the fixture crate `root/app` with a stand-in component, answering the manifest and
/// pack's stderr, or the failure.
fn pack_app(root: &Path) -> Result<(Value, String), String> {
    let app = root.join("app");
    std::fs::write(app.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let out = meroctl(
        &app,
        &["app", "pack", ".", "--wasm", "app.wasm", "--out", "a.mpk"],
    );
    let stderr = String::from_utf8_lossy(&out.stderr).into_owned();
    if !out.status.success() {
        return Err(stderr);
    }
    Ok((manifest(&untar(&app.join("a.mpk"))), stderr))
}

/// A connector declaring one prefix and the key `KEY` bound to it, as `format`.
fn connector_with(format: &str) -> String {
    format!(
        "[package.metadata.calimero.connector]\noutbound = [\"https://api.example.com/v1/\"]\n\n\
         [package.metadata.calimero.connector.secrets.KEY]\nhost = \"api.example.com\"\n\
         paths = [\"/v1/\"]\nheader = \"authorization\"\nformat = \"{format}\"\n\
         description = \"Example key\"\nrequired = true\n"
    )
}

/// An app listing `connectors`, depending on each of `deps` by path, with `extra` in its table.
fn app_with(connectors: &[&str], deps: &[&str], extra: &str) -> String {
    let deps: String = deps
        .iter()
        .map(|d| format!("{d} = {{ path = \"../{d}\" }}\n"))
        .collect();
    format!(
        "[dependencies]\n{deps}\n[package.metadata.calimero]\npackage = \"com.example.app\"\n\
         connectors = {connectors:?}\n{extra}"
    )
}

/// `connectors = [NAME]` signs the listed dependency's `[package.metadata.calimero.connector]`
/// into the manifest as if the app had written it, and pack says what it added and from where;
/// here from the NEAR AI connector itself.
#[test]
fn pack_merges_what_a_listed_connector_declares() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    let nearai = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../sdks/plugins/connectors/nearai");
    let declared: toml::Table = std::fs::read_to_string(nearai.join("Cargo.toml"))
        .unwrap()
        .parse()
        .unwrap();
    let declared =
        serde_json::to_value(&declared["package"]["metadata"]["calimero"]["connector"]).unwrap();
    fixture_crate(
        d,
        "app",
        &format!(
            "[dependencies]\ncalimero-connector-nearai = {{ path = {:?} }}\n\n\
             [package.metadata.calimero]\npackage = \"com.example.app\"\n\
             connectors = [\"calimero-connector-nearai\"]\n\
             outbound = [\"https://own.example.com/\"]\n",
            nearai.display().to_string()
        ),
    );

    let (m, stderr) = pack_app(d).unwrap();
    let mut outbound = vec![serde_json::json!("https://own.example.com/")];
    outbound.extend(declared["outbound"].as_array().unwrap().iter().cloned());
    assert_eq!(m["outbound"], Value::Array(outbound));
    assert_eq!(m["secrets"], declared["secrets"]);
    assert!(m.get("connectors").is_none(), "{m}");
    for (name, _) in declared["secrets"].as_object().unwrap() {
        assert!(
            stderr.contains(&format!("calimero-connector-nearai: secret {name}")),
            "{stderr}"
        );
    }
    for prefix in declared["outbound"].as_array().unwrap() {
        assert!(
            stderr.contains(&format!(
                "calimero-connector-nearai: outbound {}",
                prefix.as_str().unwrap()
            )),
            "{stderr}"
        );
    }
}

/// Only a listed dependency contributes: one with a `connector` table the app does not list
/// adds nothing.
#[test]
fn pack_ignores_a_connector_the_app_does_not_list() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    fixture_crate(d, "conn", &connector_with("Bearer {}"));
    fixture_crate(d, "app", &app_with(&[], &["conn"], ""));

    let (m, stderr) = pack_app(d).unwrap();
    assert!(m.get("outbound").is_none(), "{m}");
    assert!(m.get("secrets").is_none(), "{m}");
    assert!(!stderr.contains("conn:"), "{stderr}");
}

/// A listed name that is not a normal dependency of the app, or a dependency that declares no
/// connector, is refused, naming it.
#[test]
fn pack_refuses_a_listed_connector_it_cannot_find() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    fixture_crate(d, "conn", &connector_with("Bearer {}"));
    fixture_crate(d, "plain", "");

    fixture_crate(d, "app", &app_with(&["conn"], &[], ""));
    let err = pack_app(d).unwrap_err();
    assert!(
        err.contains("conn") && err.contains("not a dependency"),
        "{err}"
    );

    fixture_crate(
        d,
        "app",
        &format!(
            "[dev-dependencies]\nconn = {{ path = \"../conn\" }}\n\n{}",
            app_with(&["conn"], &[], "")
        ),
    );
    let err = pack_app(d).unwrap_err();
    assert!(
        err.contains("conn") && err.contains("not a dependency"),
        "{err}"
    );

    fixture_crate(d, "app", &app_with(&["plain"], &["plain"], ""));
    let err = pack_app(d).unwrap_err();
    assert!(
        err.contains("plain") && err.contains("[package.metadata.calimero.connector]"),
        "{err}"
    );
}

/// A secret declared twice, by the app and a connector or by two connectors, is refused unless
/// both bindings are the same.
#[test]
fn pack_refuses_a_secret_two_declarations_bind_differently() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    fixture_crate(d, "conn", &connector_with("Bearer {}"));
    fixture_crate(d, "same", &connector_with("Bearer {}"));
    fixture_crate(d, "other", &connector_with("Token {}"));

    fixture_crate(
        d,
        "app",
        &app_with(&["conn", "same"], &["conn", "same"], ""),
    );
    let (m, _) = pack_app(d).unwrap();
    assert_eq!(m["secrets"]["KEY"]["format"], "Bearer {}");
    assert_eq!(
        m["outbound"],
        serde_json::json!(["https://api.example.com/v1/"])
    );

    fixture_crate(
        d,
        "app",
        &app_with(&["conn", "other"], &["conn", "other"], ""),
    );
    let err = pack_app(d).unwrap_err();
    assert!(err.contains("KEY") && err.contains("other"), "{err}");

    // The app's own binding of the same name, differently.
    let own = connector_with("Token {}")
        .replace("[package.metadata.calimero.connector]\n", "")
        .replace(".connector.secrets", ".secrets");
    fixture_crate(d, "app", &app_with(&["conn"], &["conn"], &own));
    let err = pack_app(d).unwrap_err();
    assert!(err.contains("KEY") && err.contains("conn"), "{err}");
}

/// `frontend-connect` lands on the packed frontend (`frontend.connect`), signed with
/// it; a list that is not origins, or one with no frontend to apply to, is refused
/// before anything is written.
#[test]
fn pack_puts_frontend_connect_on_the_frontend() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::create_dir_all(d.join("logic")).unwrap();
    std::fs::create_dir_all(d.join("dist")).unwrap();
    std::fs::write(d.join("dist/index.html"), "<!doctype html><title>x</title>").unwrap();
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let cargo = |connect: &str| {
        std::fs::write(
            d.join("logic/Cargo.toml"),
            format!(
                "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\npackage = \"com.example.x\"\nfrontend-connect = {connect}\n"
            ),
        )
        .unwrap();
    };
    let pack = |extra: &[&str]| {
        let mut args = vec![
            "app", "pack", "logic", "--wasm", "app.wasm", "--out", "x.mpk",
        ];
        args.extend_from_slice(extra);
        meroctl(d, &args)
    };

    cargo(r#"["https://models.example.com", "https://*.cdn.example.net"]"#);
    let _ = ok(&pack(&["--frontend", "dist"]));
    let m = manifest(&untar(&d.join("x.mpk")));
    assert_eq!(
        m["frontend"]["connect"],
        serde_json::json!(["https://models.example.com", "https://*.cdn.example.net"])
    );

    cargo(r#"["https://a.example/path"]"#);
    let out = pack(&["--frontend", "dist"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("FRONTEND_BAD_CONNECT"));

    cargo(r#"["https://models.example.com"]"#);
    let out = pack(&["--no-frontend"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no frontend is packed"));
}

/// `frontend-embed` lands on the packed frontend (`frontend.embed`), signed with it; a
/// pattern that matches no packed file, or a list with no frontend to apply to, is refused
/// before anything is written.
#[test]
fn pack_puts_frontend_embed_on_the_frontend() {
    let tmp = tempfile::tempdir().unwrap();
    let d = tmp.path();
    std::fs::create_dir_all(d.join("logic")).unwrap();
    std::fs::create_dir_all(d.join("dist/widget")).unwrap();
    std::fs::write(d.join("dist/index.html"), "<!doctype html><title>x</title>").unwrap();
    std::fs::write(
        d.join("dist/widget/index.html"),
        "<!doctype html><title>w</title>",
    )
    .unwrap();
    std::fs::write(d.join("app.wasm"), [COMPONENT, b"app"].concat()).unwrap();
    let cargo = |embed: &str| {
        std::fs::write(
            d.join("logic/Cargo.toml"),
            format!(
                "[package]\nname = \"x\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\npackage = \"com.example.x\"\nfrontend-embed = {embed}\n"
            ),
        )
        .unwrap();
    };
    let pack = |extra: &[&str]| {
        let mut args = vec![
            "app", "pack", "logic", "--wasm", "app.wasm", "--out", "x.mpk",
        ];
        args.extend_from_slice(extra);
        meroctl(d, &args)
    };

    cargo(r#"["widget/*"]"#);
    let _ = ok(&pack(&["--frontend", "dist"]));
    let m = manifest(&untar(&d.join("x.mpk")));
    assert_eq!(m["frontend"]["embed"], serde_json::json!(["widget/*"]));

    cargo(r#"["book.html"]"#);
    let out = pack(&["--frontend", "dist"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("FRONTEND_EMBED_MATCHES_NOTHING"));

    cargo(r#"["widget/*"]"#);
    let out = pack(&["--no-frontend"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("no frontend is packed"));
}
