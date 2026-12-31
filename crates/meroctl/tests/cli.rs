//! `meroctl` against a local cluster (`merod local`'s launcher, in process):
//! every command group, through the binary, as a user and as the operator.
//!
//! Builds the kv component `apps/fixture-kv` from this checkout (cached under
//! `$CARGO_TARGET_DIR/app-components`), or reads `KV_STORE_WASM`.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use serde_json::{json, Value};

fn kv_wasm() -> Vec<u8> {
    if let Some(path) = std::env::var_os("KV_STORE_WASM") {
        return std::fs::read(&path).unwrap();
    }
    calimero_app_build::build_bytes_in_repo_cache(Path::new("apps/fixture-kv"))
        .unwrap_or_else(|e| panic!("build apps/fixture-kv: {e}"))
        .app
}

/// `apps/fixture-files` with its `publicView` marks cleared: it declares no `bytes.egress`,
/// so the node refuses it while any view is marked public.
fn files_wasm() -> Vec<u8> {
    let wasm = calimero_app_build::build_bytes_in_repo_cache(Path::new("apps/fixture-files"))
        .unwrap_or_else(|e| panic!("build apps/fixture-files: {e}"))
        .app;
    let mut abi = calimero_app_build::abi_of(&wasm).unwrap().unwrap();
    for m in abi["methods"].as_object_mut().unwrap().values_mut() {
        m["publicView"] = json!(false);
    }
    calimero_app_build::with_abi(&wasm, &abi).unwrap()
}

/// How many nodes the test cluster runs, on `base + 1 ..= base + NODES`.
const NODES: u16 = 3;

/// A base port whose next [`NODES`] ports are free now. Drawn below the
/// kernel's ephemeral range (Linux: 32768-60999): a port the kernel handed
/// out, as `bind(0)` does, may next go to any test's outgoing connection, and
/// its neighbours were never checked at all (CI: `Address already in use`).
fn free_base_port() -> u16 {
    use std::hash::{BuildHasher, RandomState};
    loop {
        let draw = RandomState::new().hash_one(std::time::SystemTime::now());
        let base = 20_000 + u16::try_from(draw % 12_000).unwrap_or(0);
        let held: Vec<_> = (1..=NODES)
            .filter_map(|i| std::net::TcpListener::bind(("127.0.0.1", base + i)).ok())
            .collect();
        if held.len() == usize::from(NODES) {
            return base;
        }
    }
}

/// Whether starting the cluster failed only because a port was taken
/// between [`free_base_port`] and the nodes binding: worth another base.
fn port_taken(e: &eyre::Report) -> bool {
    e.downcast_ref::<std::io::Error>()
        .is_some_and(|io| io.kind() == std::io::ErrorKind::AddrInUse)
}

/// A signed `.mpk` of `wasm`.
fn mpk(package: &str, version: &str, wasm: &[u8], key: &ed25519_dalek::SigningKey) -> Vec<u8> {
    use sha2::Digest;
    let manifest = calimero_bundle::BundleManifest {
        version: "1.0".to_owned(),
        package: package.to_owned(),
        app_version: version.to_owned(),
        signer_id: Some(calimero_bundle::derive_signer_id_did_key(
            key.verifying_key().as_bytes(),
        )),
        min_runtime_version: "0.1.0".to_owned(),
        metadata: None,
        handlers: None,
        build_info: None,
        interfaces: None,
        wasm: Some(calimero_bundle::BundleArtifact {
            path: "app.wasm".to_owned(),
            hash: hex::encode(sha2::Sha256::digest(wasm)),
            size: wasm.len() as u64,
        }),
        abi: None,
        compute: None,
        links: None,
        frontend: None,
        frontend_aliases: Vec::new(),
        upgrades: None,
        instance_org: None,
        guests: None,
        lineage: None,
        outbound: Vec::new(),
        secrets: None,
        uses: None,
        services: None,
        files: None,
        bytes: None,
        visitors: None,
        recipes: Vec::new(),
        signature: None,
    };
    let mut manifest = serde_json::to_value(&manifest).unwrap();
    calimero_bundle::sign_manifest_json(&mut manifest, key).unwrap();
    let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
        Vec::new(),
        flate2::Compression::default(),
    ));
    for (name, bytes) in [
        ("manifest.json", serde_json::to_vec(&manifest).unwrap()),
        ("app.wasm", wasm.to_vec()),
    ] {
        let mut header = tar::Header::new_gnu();
        header.set_path(name).unwrap();
        header.set_size(bytes.len() as u64);
        header.set_cksum();
        tar.append(&header, bytes.as_slice()).unwrap();
    }
    tar.into_inner().unwrap().finish().unwrap()
}

/// `wasm` with a custom section, so it hashes differently and still runs.
fn variant(wasm: &[u8], tag: &str) -> Vec<u8> {
    let mut out = wasm.to_vec();
    out.push(0);
    out.push(u8::try_from(1 + tag.len()).unwrap());
    out.push(u8::try_from(tag.len()).unwrap());
    out.extend_from_slice(tag.as_bytes());
    out
}

/// One person's meroctl: their own home (saved nodes, session).
struct Meroctl {
    home: PathBuf,
}

impl Meroctl {
    fn cmd(&self) -> Command {
        let mut c = Command::new(env!("CARGO_BIN_EXE_meroctl"));
        let _ = c
            .env("CALIMERO_HOME", &self.home)
            .env_remove("CALIMERO_API")
            .env_remove("CALIMERO_API_KEY")
            .env_remove("CALIMERO_OPS_TOKEN");
        c
    }

    fn try_run(&self, args: &[&str]) -> Result<Value, String> {
        let out = self.cmd().args(args).output().unwrap();
        if !out.status.success() {
            return Err(String::from_utf8_lossy(&out.stderr).into_owned());
        }
        let text = String::from_utf8_lossy(&out.stdout);
        Ok(serde_json::from_str(&text).unwrap_or(Value::String(text.into_owned())))
    }

    fn run(&self, args: &[&str]) -> Value {
        self.try_run(args)
            .unwrap_or_else(|e| panic!("meroctl {}: {e}", args.join(" ")))
    }
}

fn s(v: &Value) -> String {
    v.as_str()
        .unwrap_or_else(|| panic!("not a string: {v}"))
        .to_owned()
}

fn path(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// `merod local --bind 0.0.0.0` (what the Docker image runs for a developer): the nodes listen
/// on every interface, so a container's published ports reach them, and still call each other
/// on 127.0.0.1, which a node in the same container answers.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_local_cluster_bound_to_every_interface_listens_on_them() {
    let dir = tempfile::tempdir().unwrap();
    let mut attempt = 0;
    let cluster = loop {
        attempt += 1;
        let started = calimero_node::local::start_on(
            &dir.path().join(format!("cluster{attempt}")),
            "ops-token",
            calimero_node::local::Options {
                bind: [0, 0, 0, 0].into(),
                ..calimero_node::local::Options::new(
                    1,
                    free_base_port(),
                    vec!["http://localhost:3000".into()],
                    None,
                )
            },
        )
        .await;
        match started {
            Ok(c) => break c,
            Err(e) if attempt < 5 && port_taken(&e) => continue,
            Err(e) => panic!("the local cluster did not start: {e:?}"),
        }
    };
    let addr = cluster.nodes[0].addr;
    assert!(addr.ip().is_unspecified(), "listening on {addr}");
    assert!(
        cluster.urls[0].starts_with("http://localhost:"),
        "{}",
        cluster.urls[0]
    );
    let health = format!("http://127.0.0.1:{}/health", addr.port());
    let answer = tokio::task::spawn_blocking(move || {
        std::net::TcpStream::connect(("127.0.0.1", addr.port()))
    })
    .await
    .unwrap();
    assert!(answer.is_ok(), "{health} refused: {answer:?}");
    cluster.stop().await;
}

/// `merod local --job-nodes 1`: the cluster is founded with the operator key, registers its job
/// node with it and holds the job node's slots before it answers, so a compute run is placed at
/// once; started again from its directory, it finds its job node registered.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_local_cluster_with_a_job_node_registers_it_and_holds_its_slots() {
    let dir = tempfile::tempdir().unwrap();
    let seed = [7_u8; 32];
    let options = |base| calimero_node::local::Options {
        operator_seed: Some(seed),
        job_nodes: 1,
        ..calimero_node::local::Options::new(1, base, vec!["http://localhost:3000".into()], None)
    };
    let mut attempt = 0;
    let (cluster, base, state) = loop {
        attempt += 1;
        let base = free_base_port();
        let state = dir.path().join(format!("cluster{attempt}"));
        match calimero_node::local::start_on(&state, "ops-token", options(base)).await {
            Ok(c) => break (c, base, state),
            Err(e) if attempt < 5 && port_taken(&e) => continue,
            Err(e) => panic!("the local cluster did not start: {e:?}"),
        }
    };
    let holds_slots = |c: &calimero_node::local::LocalCluster| {
        c.nodes[0]
            .node
            .sys(|s| s.job_nodes().any(|n| n.id == 2 && n.slots > 0))
    };
    assert_eq!(cluster.job_nodes.len(), 1);
    assert!(holds_slots(&cluster), "job node 2 holds no slots");
    let recorded = cluster.nodes[0]
        .node
        .sys(|s| s.fleet.operator_key.clone())
        .map(|k| k.key);
    assert_eq!(recorded, Some(calimero_node::local::operator_public(&seed)));
    cluster.stop().await;

    let again = calimero_node::local::start_on(&state, "ops-token", options(base))
        .await
        .unwrap();
    assert!(
        holds_slots(&again),
        "the restarted cluster lost its job node"
    );
    again.stop().await;

    let refused = calimero_node::local::start_on(
        &dir.path().join("no-key"),
        "ops-token",
        calimero_node::local::Options {
            operator_seed: None,
            ..options(base)
        },
    )
    .await;
    assert!(refused.is_err(), "job nodes without an operator key");
}

/// Start a cluster of [`NODES`] nodes and run `scenario` against its first.
async fn on_a_cluster(scenario: fn(&Scene)) {
    let dir = tempfile::tempdir().unwrap();
    let mut attempt = 0;
    let cluster = loop {
        attempt += 1;
        let started = calimero_node::local::start(
            u64::from(NODES),
            free_base_port(),
            &dir.path().join(format!("cluster{attempt}")),
            "ops-token",
            vec!["http://localhost:3000".into()],
            None,
        )
        .await;
        match started {
            Ok(c) => break c,
            Err(e) if attempt < 5 && port_taken(&e) => continue,
            Err(e) => panic!("the local cluster did not start: {e:?}"),
        }
    };
    let url = cluster.urls[0].clone();
    let root = dir.path().to_path_buf();

    // meroctl blocks, so it runs off the runtime the cluster serves on.
    tokio::task::spawn_blocking(move || scenario(&Scene::new(root, url)))
        .await
        .unwrap();
    cluster.stop().await;
}

/// What a scenario works with: alice's meroctl and passkey file, and the kv app's releases.
struct Scene {
    root: PathBuf,
    url: String,
    alice: Meroctl,
    pk: String,
    kv: Vec<u8>,
    publisher: ed25519_dalek::SigningKey,
}

impl Scene {
    fn new(root: PathBuf, url: String) -> Self {
        Self {
            alice: Meroctl {
                home: root.join("alice"),
            },
            pk: path(&root.join("alice-passkey.json")).to_owned(),
            kv: kv_wasm(),
            publisher: ed25519_dalek::SigningKey::from_bytes(&[9; 32]),
            root,
            url,
        }
    }

    fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.root.join(name);
        std::fs::write(&p, bytes).unwrap();
        p
    }

    /// `com.test.kv` at `version`, with a WASM of its own.
    fn release(&self, version: &str) -> PathBuf {
        let wasm = variant(&self.kv, version);
        self.write(
            &format!("kv-{version}.mpk"),
            &mpk("com.test.kv", version, &wasm, &self.publisher),
        )
    }

    /// Alice signs up and installs `com.test.kv` 1.0.0 and 1.1.0.
    fn signs_up_with_kv(&self) {
        let alice = &self.alice;
        let _ = alice.run(&["node", "add", "local", &self.url, "--allow-mock"]);
        let _ = alice.run(&["login", "--dev-passkey", &self.pk, "--name", "alice"]);
        for version in ["1.0.0", "1.1.0"] {
            let _ = alice.run(&["package", "install", "--path", path(&self.release(version))]);
        }
    }

    /// Alice's instance `name` of `com.test.kv` 1.0.0, by that alias too.
    fn creates(&self, name: &str) -> String {
        let created = self.alice.run(&[
            "instance",
            "create",
            "--package",
            "com.test.kv",
            "--version",
            "1.0.0",
            "--name",
            name,
            "--alias",
            name,
        ]);
        s(&created["appId"])
    }
}

/// `node`, `login`, `whoami`, `account`, `package` and `logout`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_account_and_package_commands_work_against_a_cluster() {
    on_a_cluster(account_and_packages).await;
}

/// `instance` and `call`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_instance_commands_work_against_a_cluster() {
    on_a_cluster(instances).await;
}

/// `call --view --watch`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_watched_view_is_printed_again_once_it_changed() {
    on_a_cluster(watched_view).await;
}

/// `app export`, `app egress`, and calls that take and answer bytes.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_file_commands_work_against_a_cluster() {
    on_a_cluster(files).await;
}

/// `instance update`, `dev watch` and `account api-key`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_update_and_api_key_commands_work_against_a_cluster() {
    on_a_cluster(updates_and_api_keys).await;
}

/// `org`, `team`, and an instance that moves into an organization, with its public links.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_organization_commands_work_against_a_cluster() {
    on_a_cluster(organizations).await;
}

/// `ops`, `network`, `attest`, `app release` and `deployment`.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn the_operator_and_deployment_commands_work_against_a_cluster() {
    on_a_cluster(operator_and_deployments).await;
}

fn account_and_packages(scene: &Scene) {
    let (alice, url, pk) = (&scene.alice, scene.url.as_str(), scene.pk.as_str());

    // Saved nodes. A client that trusts only real quotes refuses the dev cluster.
    let refused = alice.try_run(&["--api", url, "whoami"]).unwrap_err();
    assert!(refused.contains("mock quote refused"), "{refused}");
    let nodes = alice.run(&["node", "add", "local", url, "--allow-mock"]);
    assert_eq!(nodes["default"], "local");
    assert_eq!(alice.run(&["node", "list"])["nodes"]["local"]["url"], url);

    // Sign up with a new file passkey, then sign in with it again.
    let first = alice.run(&["login", "--dev-passkey", pk, "--name", "alice"]);
    let again = alice.run(&["login", "--dev-passkey", pk]);
    assert_eq!(first["accountId"], again["accountId"]);
    let me = alice.run(&["whoami"]);
    assert_eq!(me["accountId"], first["accountId"]);

    // account: devices, labels, usage.
    let devices = alice.run(&["account", "device", "list"]);
    let device = s(&devices["devices"][0]["id"]);
    let _ = alice.run(&["account", "device", "label", &device, "laptop"]);
    assert_eq!(
        alice.run(&["account", "device", "list"])["devices"][0]["label"],
        "laptop"
    );
    assert!(alice.run(&["account", "usage"]).is_object());

    // account session: the account's own sessions, the current one marked;
    // the others end one at a time.
    let sessions = alice.run(&["account", "session", "list"]);
    let listed = sessions["items"].as_array().unwrap().clone();
    let current: Vec<&Value> = listed.iter().filter(|x| x["current"] == true).collect();
    assert_eq!(current.len(), 1, "{sessions}");
    assert_eq!(s(&current[0]["passkey"]), device);
    assert!(current[0]["openedAt"].is_u64(), "{sessions}");
    for other in listed.iter().filter(|x| x["current"] != true) {
        let _ = alice.run(&["account", "session", "revoke", &s(&other["session"])]);
    }
    assert_eq!(
        alice.run(&["account", "session", "list"])["items"]
            .as_array()
            .unwrap()
            .len(),
        1
    );

    // account activity: the account's own sign-ins, newest first.
    let activity = alice.run(&["account", "activity"]);
    let entries = activity["items"].as_array().unwrap();
    assert!(
        entries
            .iter()
            .any(|e| e["kind"] == "signIn" && s(&e["passkey"]) == device),
        "{activity}"
    );

    // package: v1's applications are signed packages, installed on the cluster.
    let installed = alice.run(&[
        "package",
        "install",
        "--path",
        path(&scene.release("1.0.0")),
    ]);
    assert_eq!(installed["package"], "com.test.kv");
    assert!(alice
        .run(&["package", "list"])
        .to_string()
        .contains("com.test.kv"));
    // `app install`, from before `package`, still installs.
    let _ = alice.run(&["app", "install", "--path", path(&scene.release("1.1.0"))]);
    let versions = alice.run(&["package", "versions", "com.test.kv"]);
    assert_eq!(versions["versions"].as_array().unwrap().len(), 2);
    // Each release says its kind: an upload is private, here to its installer alone.
    for listed in [
        &versions["versions"][0],
        &alice.run(&["package", "list"])["items"][0]["latestRelease"],
    ] {
        assert_eq!(listed["visibility"], "private", "{listed}");
        assert_eq!(listed["orgs"], json!([]), "{listed}");
    }
    assert_eq!(
        alice.run(&["package", "get-latest-version", "com.test.kv"])["latest"],
        "1.1.0"
    );

    // Web origins: the first installer manages them, with a passkey per change.
    let site = "https://kv.example.com";
    let asked = alice
        .try_run(&["package", "origins", "add", "com.test.kv", site])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let bad = alice
        .try_run(&[
            "package",
            "origins",
            "add",
            "com.test.kv",
            site,
            "--rp-id",
            "other.com",
            "--dev-passkey",
            pk,
        ])
        .unwrap_err();
    assert!(bad.contains("BAD_RP_ID"), "{bad}");
    let _ = alice.run(&[
        "package",
        "origins",
        "add",
        "com.test.kv",
        site,
        "--rp-id",
        "example.com",
        "--dev-passkey",
        pk,
    ]);
    let listed = alice.run(&["package", "origins", "list", "com.test.kv"]);
    assert_eq!(listed["items"][0]["origin"], site, "{listed}");
    assert_eq!(listed["items"][0]["rpId"], "example.com", "{listed}");
    let asked = alice
        .try_run(&["package", "origins", "remove", "com.test.kv", site])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let _ = alice.run(&[
        "package",
        "origins",
        "remove",
        "com.test.kv",
        site,
        "--dev-passkey",
        pk,
    ]);
    assert_eq!(
        alice.run(&["package", "origins", "list", "com.test.kv"])["items"],
        json!([])
    );

    // Logout forgets the session.
    let _ = alice.run(&["logout"]);
    assert!(alice.try_run(&["whoami"]).is_err());
    let _ = alice.run(&["node", "remove", "local"]);
    assert!(alice
        .try_run(&["whoami"])
        .unwrap_err()
        .contains("which node"));
}

#[allow(clippy::too_many_lines)]
fn instances(scene: &Scene) {
    let alice = &scene.alice;
    scene.signs_up_with_kv();

    // instance: a running copy of a package, named by an alias.
    let notes = scene.creates("notes");
    let call = alice.run(&[
        "call",
        "--instance",
        "notes",
        "set",
        "--args",
        r#"{"key":"a","value":"1"}"#,
    ]);
    assert!(call["index"].as_u64().unwrap() > 0, "{call}");
    let view = alice.run(&[
        "call",
        "--instance",
        "notes",
        "get",
        "--args",
        r#"{"key":"a"}"#,
        "--view",
    ]);
    assert_eq!(view["result"], "1");
    // An app's refusal names the app's own error, not only `422 APP_ERROR`.
    let refused = alice
        .try_run(&[
            "call",
            "--instance",
            "notes",
            "getResult",
            "--args",
            r#"{"key":"missing"}"#,
            "--view",
        ])
        .unwrap_err();
    assert!(
        refused.contains("422 APP_ERROR") && refused.contains("NotFound"),
        "{refused}"
    );
    assert!(alice
        .run(&["instance", "list"])
        .to_string()
        .contains(&notes));
    assert_eq!(alice.run(&["instance", "get", "notes"])["appId"], notes);
    assert_eq!(
        alice.run(&["instance", "alias", "get", "notes"])["appId"],
        notes
    );
    let _ = alice.run(&["instance", "use", "notes"]);
    assert_eq!(alice.run(&["instance", "alias", "get"])["appId"], notes);
    let _ = alice.run(&["instance", "metadata", "notes", r#"{"colour":"red"}"#]);
    assert_eq!(
        alice.run(&["instance", "get", "notes"])["metadata"]["colour"],
        "red"
    );
    assert!(alice.run(&["instance", "storage", "notes"]).is_object());
    let events = alice
        .cmd()
        .args(["instance", "watch", "notes", "--limit", "1"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&events.stdout).contains("\"kind\""));
    // Past the 10,000 events a node keeps, the reset is printed and takes no place of the limit.
    for _ in 0..10 {
        let args = r#"{"n":1000,"size":1}"#;
        let _ = alice.run(&["call", "--instance", "notes", "fill", "--args", args]);
    }
    let events = alice
        .cmd()
        .args(["instance", "watch", "notes", "--limit", "1"])
        .output()
        .unwrap();
    let lines: Vec<Value> = String::from_utf8_lossy(&events.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["kind"], "events-reset");
    assert_ne!(lines[1]["id"], "");

    // Presence: ephemeral, per device.
    let _ = alice.run(&[
        "instance", "presence", "publish", "notes", "--seq", "1", "--state", "0a0b",
    ]);
    assert!(alice
        .run(&["instance", "presence", "list", "notes"])
        .to_string()
        .contains("0a0b"));

    // The commands of the removed upload and blob routes are no longer offered.
    for removed in [["blob", "list"], ["blob", "upload"], ["file", "upload"]] {
        let gone = alice
            .try_run(&[removed[0], removed[1], "--instance", "notes"])
            .unwrap_err();
        assert!(gone.contains("unrecognized subcommand"), "{gone}");
    }

    let _ = alice.run(&["instance", "alias", "remove", "notes"]);
}

fn watched_view(scene: &Scene) {
    let alice = &scene.alice;
    scene.signs_up_with_kv();
    let _notes = scene.creates("notes");
    let args = r#"{"key":"a","value":"1"}"#;
    let _ = alice.run(&["call", "--instance", "notes", "set", "--args", args]);

    // `--watch`: the view now, then once more after a write to what it read.
    let watcher = alice
        .cmd()
        .args([
            "call",
            "--instance",
            "notes",
            "get",
            "--args",
            r#"{"key":"a"}"#,
            "--view",
            "--watch",
            "--limit",
            "1",
        ])
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    std::thread::sleep(std::time::Duration::from_secs(3));
    let _ = alice.run(&[
        "call",
        "--instance",
        "notes",
        "set",
        "--args",
        r#"{"key":"a","value":"2"}"#,
    ]);
    let out = watcher.wait_with_output().unwrap();
    let lines: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(lines[0]["result"], "1");
    assert_eq!(lines[1]["result"], "2");
}

fn files(scene: &Scene) {
    let (alice, pk) = (&scene.alice, scene.pk.as_str());
    let root = scene.root.as_path();
    scene.signs_up_with_kv();
    let _notes = scene.creates("notes");

    // export: a file the app does not hold is not found, and the whole app exports complete.
    let back = root.join("sealed.out");
    let missing = alice
        .try_run(&[
            "app",
            "export",
            "notes",
            "--ref",
            &"11".repeat(32),
            "--out",
            path(&back),
        ])
        .unwrap_err();
    assert!(missing.contains("NOT_FOUND"), "{missing}");
    let everything = root.join("everything");
    let whole = alice.run(&[
        "app",
        "export",
        "notes",
        "--out",
        path(&everything),
        "--dev-passkey",
        pk,
    ]);
    assert_eq!(whole["files"], json!(0), "{whole}");
    assert!(everything.join("manifest.json").exists());
    assert_eq!(whole["complete"], json!(true), "{whole}");

    // app egress: the bytes switch reads without a state; either change needs the passkey, and
    // `on` needs a release that declares `bytes.egress`.
    let switch = alice.run(&["app", "egress", "notes"]);
    assert_eq!(switch["declared"], json!(false), "{switch}");
    assert!(switch["switch"].is_null(), "{switch}");
    let asked = alice
        .try_run(&["app", "egress", "notes", "off"])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let undeclared = alice
        .try_run(&["app", "egress", "notes", "on", "--dev-passkey", pk])
        .unwrap_err();
    assert!(
        undeclared.contains("BYTES_EGRESS_NOT_DECLARED"),
        "{undeclared}"
    );
    let off = alice.run(&["app", "egress", "notes", "off", "--dev-passkey", pk]);
    assert!(off["index"].as_u64().unwrap() > 0, "{off}");

    byte_calls(root, alice, &scene.publisher);
}

#[allow(clippy::too_many_lines)]
fn updates_and_api_keys(scene: &Scene) {
    let (alice, url, pk) = (&scene.alice, scene.url.as_str(), scene.pk.as_str());
    let (root, kv) = (scene.root.as_path(), scene.kv.as_slice());
    scene.signs_up_with_kv();
    let notes = scene.creates("notes");
    let args = r#"{"key":"a","value":"1"}"#;
    let _ = alice.run(&["call", "--instance", "notes", "set", "--args", args]);

    // context update: to the next release, approved with the owner's passkey.
    let _ = alice.run(&[
        "instance",
        "update",
        "notes",
        "--version",
        "1.1.0",
        "--dev-passkey",
        pk,
    ]);
    assert!(alice
        .run(&["instance", "list", "--package", "com.test.kv"])
        .to_string()
        .contains("1.1.0"));
    let view = alice.run(&[
        "call",
        "--instance",
        "notes",
        "get",
        "--args",
        r#"{"key":"a"}"#,
        "--view",
    ]);
    assert_eq!(view["result"], "1", "the context keeps its state");

    // dev: a raw .wasm context, and a rebuilt .wasm pushed to it.
    let raw_wasm = scene.write("kv.wasm", kv);
    let raw = alice.run(&[
        "instance",
        "create",
        "--path",
        path(&raw_wasm),
        "--name",
        "raw",
    ]);
    let raw = s(&raw["appId"]);
    let rebuilt = scene.write("kv-rebuilt.wasm", &variant(kv, "rebuilt"));
    let before = alice.run(&["instance", "get", &raw])["bundle"].clone();
    let out = alice
        .cmd()
        .args([
            "dev",
            "watch",
            "--path",
            path(&rebuilt),
            "--instance",
            &raw,
            "--dev-passkey",
            pk,
            "--once",
        ])
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let pushed: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(pushed["upgraded"], json!([raw]), "{pushed}");
    assert_ne!(alice.run(&["instance", "get", &raw])["bundle"], before);

    // account api-key: a scoped key works on its own.
    let key = alice.run(&[
        "account",
        "api-key",
        "create",
        "--instance",
        "notes",
        "--dev-passkey",
        pk,
    ]);
    let key = s(&key["key"]);
    // A copy of the passkey file from before that approval signs with a counter
    // the cluster has seen: meroctl says so, not `UNKNOWN_CHALLENGE`.
    let old = root.join("old-passkey.json");
    let _ = std::fs::copy(pk, &old).unwrap();
    let _ = alice.run(&["account", "api-key", "create", "--dev-passkey", pk]);
    let refused = alice
        .try_run(&["account", "api-key", "create", "--dev-passkey", path(&old)])
        .unwrap_err();
    assert!(refused.contains("403 SIGN_COUNT_REPLAYED"), "{refused}");
    let service = Meroctl {
        home: root.join("service"),
    };
    let _ = service.run(&["node", "add", "local", url, "--allow-mock"]);
    let view = service.run(&[
        "--api-key",
        &key,
        "call",
        "--instance",
        &notes,
        "get",
        "--args",
        r#"{"key":"a"}"#,
        "--view",
    ]);
    assert_eq!(view["result"], "1");

    // account api-key --upgrades: CI upgrades its context with the key alone
    // and can do nothing else with it.
    let kv_1_2 = scene.release("1.2.0");
    let _ = alice.run(&["package", "install", "--path", path(&kv_1_2)]);
    let ci_key = alice.run(&[
        "account",
        "api-key",
        "create",
        "--label",
        "ci",
        "--upgrades",
        "notes",
        "--dev-passkey",
        pk,
    ]);
    let ci_key = s(&ci_key["key"]);
    let _ = service.run(&[
        "--api-key",
        &ci_key,
        "instance",
        "update",
        &notes,
        "--version",
        "1.2.0",
    ]);
    assert!(alice
        .run(&["instance", "get", "notes"])
        .to_string()
        .contains(&s(&alice.run(&["package", "versions", "com.test.kv"])
            ["versions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|v| v["version"] == "1.2.0")
            .unwrap()["services"][""])));
    let refused = service
        .try_run(&["--api-key", &ci_key, "whoami"])
        .unwrap_err();
    assert!(refused.contains("UPGRADE_KEY_ONLY"), "{refused}");

    let _ = alice.run(&["instance", "delete", &raw]);
}

#[allow(clippy::too_many_lines)]
fn organizations(scene: &Scene) {
    let (alice, url, pk) = (&scene.alice, scene.url.as_str(), scene.pk.as_str());
    let root = scene.root.as_path();
    scene.signs_up_with_kv();
    let _notes = scene.creates("notes");

    // namespace and group: an organization, its teams, members, metadata.
    let org = alice.run(&["org", "create", "acme"]);
    let org = s(&org["orgId"]);
    assert!(alice.run(&["org", "list"]).to_string().contains(&org));
    let team = alice.run(&["org", "create-team", &org, "eng", "--join", "invite"]);
    let team = s(&team["teamId"]);
    assert!(alice
        .run(&["org", "teams", &org])
        .to_string()
        .contains(&team));
    let _ = alice.run(&["org", "metadata", "set", &org, r#"{"plan":"team"}"#]);
    assert_eq!(
        alice.run(&["org", "metadata", "get", &org])["metadata"]["plan"],
        "team"
    );
    let _ = alice.run(&["team", "metadata", &org, &team, r#"{"colour":"blue"}"#]);
    let sub = alice.run(&["org", "create-team", &org, "infra", "--parent", &team]);
    let sub = s(&sub["teamId"]);
    assert!(alice
        .run(&["team", "subteams", &org, &team])
        .to_string()
        .contains(&sub));
    let _ = alice.run(&["team", "reparent", &org, &sub, "--top"]);
    assert!(!alice
        .run(&["team", "subteams", &org, &team])
        .to_string()
        .contains(&sub));

    // A second person joins with an invitation.
    let bob = Meroctl {
        home: root.join("bob"),
    };
    let bob_pk = root.join("bob-passkey.json");
    let _ = bob.run(&["node", "add", "local", url, "--allow-mock"]);
    let bob_id =
        s(&bob.run(&["login", "--dev-passkey", path(&bob_pk), "--name", "bob"])["accountId"]);
    let token = s(&alice.run(&[
        "org",
        "invite",
        &org,
        "--role",
        "member",
        "--dev-passkey",
        pk,
    ])["token"]);
    let _ = bob.run(&["org", "join", &token]);
    let members = alice.run(&["org", "members", "list", &org]);
    assert!(members.to_string().contains(&bob_id), "{members}");
    let _ = alice.run(&[
        "team",
        "members",
        "add",
        &org,
        &team,
        &bob_id,
        "--role",
        "read-only",
        "--dev-passkey",
        pk,
    ]);
    assert!(alice
        .run(&["team", "members", "list", &org, &team])
        .to_string()
        .contains(&bob_id));
    let _ = alice.run(&[
        "team",
        "members",
        "remove",
        &org,
        &team,
        &bob_id,
        "--dev-passkey",
        pk,
    ]);
    let _ = alice.run(&[
        "org",
        "member-metadata",
        &org,
        &bob_id,
        r#"{"title":"eng"}"#,
    ]);
    let _ = bob.run(&["org", "leave", &org, "--dev-passkey", path(&bob_pk)]);
    assert!(!alice
        .run(&["org", "members", "list", &org])
        .to_string()
        .contains(&bob_id));

    // group upgrade: the organization's contexts to a release, followed to the end.
    let _ = alice.run(&[
        "instance",
        "create",
        "--package",
        "com.test.kv",
        "--version",
        "1.0.0",
        "--name",
        "team-kv",
        "--org",
        &org,
    ]);
    let started = alice.run(&[
        "team",
        "upgrade",
        "trigger",
        &org,
        "--package",
        "com.test.kv",
        "--version",
        "1.1.0",
        "--dev-passkey",
        pk,
    ]);
    let run = s(&started["runId"]);
    let mut finished = Value::Null;
    for _ in 0..200 {
        finished = alice.run(&["team", "upgrade", "status", &org, &run]);
        if finished["finished"] == json!(true) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    assert_eq!(finished["finished"], json!(true), "{finished}");
    assert_eq!(
        finished["items"]
            .as_array()
            .map(|i| i.iter().filter(|a| a["status"] == "done").count()),
        Some(1),
        "{finished}"
    );

    // A personal context moves into an organization its owner administers,
    // with the owner's passkey; the node asks for it first.
    let asked = alice
        .try_run(&["instance", "move", "notes", &org])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let moved = alice.run(&["instance", "move", "notes", &org, "--dev-passkey", pk]);
    assert_eq!(moved["org"], org, "{moved}");
    assert_eq!(alice.run(&["instance", "get", "notes"])["org"], org);

    public_links(alice, &org, pk);

    // Clean up: an organization goes with its contexts.
    // Without a file passkey the request still goes out: the node asks for the
    // owner's approval, which on a real cluster is given in the console.
    let me = alice.run(&["whoami"])["accountId"]
        .as_str()
        .unwrap()
        .to_owned();
    let asked = alice
        .try_run(&["instance", "transfer", "notes", &me])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let asked = alice.try_run(&["org", "delete", &org]).unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let _ = alice.run(&["org", "delete", &org, "--dev-passkey", pk]);
}

#[allow(clippy::too_many_lines)]
fn operator_and_deployments(scene: &Scene) {
    let (alice, pk) = (&scene.alice, scene.pk.as_str());
    scene.signs_up_with_kv();
    let notes = scene.creates("notes");
    let _more = scene.creates("more");

    // Only with the token.
    let no_token = alice.try_run(&["ops", "status"]).unwrap_err();
    assert!(no_token.contains("--ops-token"), "{no_token}");
    let ops = |args: &[&str]| {
        let mut a = vec!["--ops-token", "ops-token", "ops"];
        a.extend_from_slice(args);
        alice.run(&a)
    };
    assert_eq!(ops(&["status"])["apps"], 2);
    let cluster = ops(&["cluster"]);
    assert_eq!(
        cluster["identity"].as_str().map(str::len),
        Some(64),
        "{cluster}"
    );
    assert!(cluster["cluster"].is_string(), "{cluster}");
    let placement = ops(&["placement"]);
    assert_eq!(
        placement["apps"].as_array().map(Vec::len),
        Some(2),
        "{placement}"
    );
    assert!(
        !placement.to_string().contains("notes"),
        "ids and counts only: {placement}"
    );
    let metrics = ops(&["metrics"]);
    assert!(
        metrics.as_str().is_some_and(|m| m.contains("calimero_")),
        "{metrics}"
    );
    // The operator lists only what it installed, never an account's.
    assert!(!ops(&["packages"]).to_string().contains("com.test.kv"));
    let ops_pkg = scene.write(
        "ops.mpk",
        &mpk("com.test.ops", "1.0.0", &scene.kv, &scene.publisher),
    );
    assert_eq!(
        ops(&["install", "--path", path(&ops_pkg)])["package"],
        "com.test.ops"
    );
    assert!(ops(&["packages"]).to_string().contains("com.test.ops"));
    let _ = ops(&["uninstall", "com.test.ops"]);
    assert!(!ops(&["packages"]).to_string().contains("com.test.ops"));
    // This deployment left app upgrades to owners: the operator's is refused.
    let refused = alice
        .try_run(&[
            "--ops-token",
            "ops-token",
            "ops",
            "upgrade",
            &notes,
            "--version",
            "1.1.0",
        ])
        .unwrap_err();
    assert!(refused.contains("owner"), "{refused}");
    assert!(ops(&["quotas"]).is_object());
    // The role is a closed set.
    let refused = alice
        .try_run(&[
            "--ops-token",
            "ops-token",
            "ops",
            "add-node",
            "9",
            "http://127.0.0.1:1/",
            "--role",
            "gpu",
        ])
        .unwrap_err();
    assert!(refused.contains("invalid value"), "{refused}");
    // This cluster has no operator key: the role reaches the node, which asks for the key.
    let refused = alice
        .try_run(&[
            "--ops-token",
            "ops-token",
            "ops",
            "add-node",
            "9",
            "http://127.0.0.1:1/",
            "--role",
            "job",
        ])
        .unwrap_err();
    assert!(refused.contains("no operator key"), "{refused}");
    // Pools: none set yet, and only a job node is registered in one.
    assert_eq!(ops(&["pools"])["pools"], serde_json::json!({}));
    // No price table yet, and a set one is signed: refused here without the operator key.
    assert_eq!(ops(&["prices"]), serde_json::json!({}));
    let refused = alice
        .try_run(&[
            "--ops-token",
            "ops-token",
            "ops",
            "set-prices",
            r#"{"version":1,"fuelPerVcpuSecond":1000000000,"vcpuSecond":1,"gibSecond":1,"connectorGib":0,"storageGibMonth":0,"egressGib":0}"#,
        ])
        .unwrap_err();
    assert!(refused.contains("no operator key"), "{refused}");
    let refused = alice
        .try_run(&[
            "--ops-token",
            "ops-token",
            "ops",
            "add-node",
            "9",
            "http://127.0.0.1:1/",
            "--pool",
            "highmem",
        ])
        .unwrap_err();
    assert!(refused.contains("POOL_FOR_JOB_NODES"), "{refused}");
    // No difference between replicas, as each node says, so there is none to decide on.
    let differences = ops(&["differences"]);
    assert_eq!(differences["items"], serde_json::json!([]), "{differences}");
    assert_eq!(
        differences["unanswered"],
        serde_json::json!([]),
        "{differences}"
    );
    let decide = [
        "--ops-token",
        "ops-token",
        "ops",
        "digest-difference",
        &notes,
    ];
    let decide = |more: &[&str]| alice.try_run(&[&decide[..], more].concat()).unwrap_err();
    let none = decide(&["--right", "1"]);
    assert!(none.contains("no such difference"), "{none}");
    let neither = decide(&[]);
    assert!(neither.contains("--right"), "{neither}");
    // A node no context lives on, and one that does not exist.
    let unknown = alice
        .try_run(&["--ops-token", "ops-token", "ops", "remove-node", "99"])
        .unwrap_err();
    assert!(
        // A cluster without an operator key refuses every fleet change
        // before it looks the node up.
        unknown.contains("no such node")
            || unknown.contains("NOT_LEADER")
            || unknown.contains("no operator key"),
        "{unknown}"
    );

    // This node is told of no uploader, so it has nothing to build a minute from.
    let refused = |args: &[&str]| {
        let mut all = vec!["--ops-token", "ops-token", "ops"];
        all.extend_from_slice(args);
        alice.try_run(&all).unwrap_err()
    };
    let none = refused(&["build", &notes, "--minute", "2026-12-24T18:30:00Z"]);
    assert!(none.contains("BACKUP_NOT_FOUND"), "{none}");
    assert!(none.contains("nothing to build from"), "{none}");
    let name = "00000000000000000001.9.x-unproven.snap";
    let none = refused(&["restore", &notes, "--built", name, "--unproven"]);
    assert!(
        none.contains("among the states built on this node"),
        "{none}"
    );
    let both = refused(&["restore", &notes, "--built", name, "--backup", name]);
    assert!(both.contains("cannot be used with"), "{both}");
    let time = "2026-12-24T18:30:00Z";
    let none = refused(&["build", &notes, "--minute", time, "--brought-back", "r-1"]);
    assert!(none.contains("NOT_BROUGHT_BACK"), "{none}");
    let no_time = refused(&["build", &notes, "--minute", "yesterday"]);
    assert!(no_time.contains("RFC 3339"), "{no_time}");

    // network, attest.
    assert_eq!(alice.run(&["network", "status"])["ok"], true);
    let proven = alice.run(&["attest", "app", "notes"]);
    assert_eq!(
        proven["receiptKeys"].as_object().map(serde_json::Map::len),
        Some(3)
    );
    assert_eq!(proven["governance"]["appUpgrades"], "owner");

    let _ = alice.run(&["org", "create", "acme"]);
    deployments(&scene.root, &scene.url, alice, pk, &scene.kv);
}

/// `call --body` sends a file as the byte body and `call --view -o` writes a streamed answer
/// to a file or stdout; their refusals leave nothing behind.
/// `instance public-link`: once the organization allows them, a manager makes a link with a
/// passkey (the node asks for it first), its token printed once; the list never shows it, and
/// a revoked link leaves the list.
fn public_links(alice: &Meroctl, org: &str, pk: &str) {
    let _ = alice.run(&[
        "raw",
        "post",
        &format!("orgs/{org}/settings"),
        r#"{"allowPublicLinks":true}"#,
        "--dev-passkey",
        pk,
    ]);
    let asked = alice
        .try_run(&[
            "instance",
            "public-link",
            "create",
            "notes",
            "--label",
            "Survey",
        ])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let out = alice
        .cmd()
        .args([
            "instance",
            "public-link",
            "create",
            "notes",
            "--label",
            "Survey",
            "--rate-per-minute",
            "30",
            "--dev-passkey",
            pk,
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{stderr}");
    assert!(stderr.contains("shown once"), "{stderr}");
    let made: Value = serde_json::from_slice(&out.stdout).unwrap();
    let link = s(&made["link"]);
    let token = s(&made["token"]);
    assert!(!token.is_empty(), "{made}");

    let listed = alice.run(&["instance", "public-link", "list", "notes"]);
    assert_eq!(listed["items"][0]["link"], link, "{listed}");
    assert_eq!(listed["items"][0]["label"], "Survey", "{listed}");
    assert_eq!(listed["items"][0]["ratePerMinute"], 30, "{listed}");
    assert!(!listed.to_string().contains(&token), "{listed}");

    let asked = alice
        .try_run(&["instance", "public-link", "revoke", "notes", &link])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let _ = alice.run(&[
        "instance",
        "public-link",
        "revoke",
        "notes",
        &link,
        "--dev-passkey",
        pk,
    ]);
    assert_eq!(
        alice.run(&["instance", "public-link", "list", "notes"])["items"],
        json!([])
    );
}

fn byte_calls(root: &Path, alice: &Meroctl, publisher: &ed25519_dalek::SigningKey) {
    let mpk_path = root.join("files-1.0.0.mpk");
    std::fs::write(
        &mpk_path,
        mpk("com.test.files", "1.0.0", &files_wasm(), publisher),
    )
    .unwrap();
    let _ = alice.run(&["package", "install", "--path", path(&mpk_path)]);
    let _ = alice.run(&[
        "instance",
        "create",
        "--package",
        "com.test.files",
        "--version",
        "1.0.0",
        "--name",
        "blobs",
        "--alias",
        "blobs",
    ]);
    let photo: Vec<u8> = (0..200_000u32).map(|i| (i * 31 % 251) as u8).collect();
    let photo_path = root.join("photo.bin");
    std::fs::write(&photo_path, &photo).unwrap();

    let missing = root.join("no-such-body.bin");
    let refused = alice
        .try_run(&["call", "-i", "blobs", "putBody", "--body", path(&missing)])
        .unwrap_err();
    assert!(refused.contains("no-such-body.bin"), "{refused}");

    let put = alice.run(&[
        "call",
        "-i",
        "blobs",
        "putBody",
        "--body",
        path(&photo_path),
    ]);
    let id = s(&put["result"]);
    let parts = json!({ "parts": [{ "id": id }] }).to_string();
    let stream = |extra: &[&str]| {
        let mut args = vec![
            "call",
            "-i",
            "blobs",
            "streamParts",
            "--args",
            &parts,
            "--view",
        ];
        args.extend_from_slice(extra);
        alice.try_run(&args)
    };

    let back = root.join("photo-back.bin");
    let done = stream(&["-o", path(&back)]).unwrap();
    assert_eq!(std::fs::read(&back).unwrap(), photo, "{done}");
    assert_eq!(done["size"], json!(photo.len()), "{done}");

    let out = alice
        .cmd()
        .args([
            "call",
            "-i",
            "blobs",
            "streamParts",
            "--args",
            &parts,
            "--view",
            "-o",
            "-",
        ])
        .output()
        .unwrap();
    assert!(out.status.success());
    assert_eq!(out.stdout, photo);

    // A view that answers a value is not a stream: nothing is written.
    let value = root.join("value.out");
    let refused = alice
        .try_run(&[
            "call",
            "-i",
            "notes",
            "get",
            "--args",
            r#"{"key":"a"}"#,
            "--view",
            "-o",
            path(&value),
        ])
        .unwrap_err();
    assert!(refused.contains("not a stream"), "{refused}");
    assert!(!value.exists() && !root.join("value.out.part").exists());

    // A stream that cannot be checked leaves the file that was there as it was.
    std::fs::write(&value, b"old").unwrap();
    let bad = json!({ "parts": [{ "id": "11".repeat(32) }] }).to_string();
    let failed = alice
        .try_run(&[
            "call",
            "-i",
            "blobs",
            "streamParts",
            "--args",
            &bad,
            "--view",
            "-o",
            path(&value),
        ])
        .unwrap_err();
    assert!(!failed.is_empty());
    assert_eq!(std::fs::read(&value).unwrap(), b"old");
    assert!(!root.join("value.out.part").exists());

    let _ = alice.run(&["instance", "delete", "blobs"]);
    let _ = alice.run(&["package", "uninstall", "com.test.files"]);
}

/// `meroctl app release` and `meroctl deployment`: a release shipped in one
/// step (and a version not newer refused before anything is built), offered
/// in a deployment named by its name, its secret set from stdin (never an
/// argument, never answered back), a customer's instance counted per
/// organization, and the deployment taken down again.
#[allow(clippy::too_many_lines)]
fn deployments(root: &Path, url: &str, alice: &Meroctl, pk: &str, kv: &[u8]) {
    // The app's crate: its package, its outbound prefix and the secret it declares.
    let app = root.join("dep-app");
    std::fs::create_dir_all(&app).unwrap();
    std::fs::write(
        app.join("Cargo.toml"),
        "[package]\nname = \"dep\"\nversion = \"0.1.0\"\n\n[package.metadata.calimero]\n\
         package = \"com.test.dep\"\noutbound = [\"https://api.example.com/v1/\"]\n\n\
         [package.metadata.calimero.secrets.API_KEY]\nhost = \"api.example.com\"\n\
         paths = [\"/v1/\"]\nheader = \"x-api-key\"\n\
         description = \"the API's key\"\nrequired = false\n",
    )
    .unwrap();
    // A WASM of each release's own: one that ships in another signer's package
    // is refused, and the node names an instance's release by its WASM.
    let wasm = app.join("app.wasm");
    let org = s(&alice.run(&["org", "list"])["orgs"][0]["orgId"]);
    let release = |version: &str| {
        std::fs::write(&wasm, variant(kv, &format!("dep-{version}"))).unwrap();
        alice.try_run(&[
            "app",
            "release",
            path(&app),
            "--wasm",
            path(&wasm),
            "--version",
            version,
            "--install-org",
            &org,
        ])
    };
    let shipped = release("1.0.0").unwrap();
    assert_eq!(shipped["package"], "com.test.dep", "{shipped}");
    assert_eq!(shipped["installed"]["version"], "1.0.0", "{shipped}");
    assert!(app.join("dist/com.test.dep-1.0.0.mpk").exists());
    for stale in ["1.0.0", "0.9.0"] {
        let refused = release(stale).unwrap_err();
        assert!(refused.contains("not newer than 1.0.0"), "{refused}");
    }
    assert!(!app.join("dist/com.test.dep-0.9.0.mpk").exists());
    let _ = release("1.1.0").unwrap();

    // A deployment of this account, named by its name from here on.
    let asked = alice
        .try_run(&["deployment", "create", "acme-apps", "--owner", "account"])
        .unwrap_err();
    assert!(asked.contains("CONFIRM_REQUIRED"), "{asked}");
    let created = alice.run(&[
        "deployment",
        "create",
        "acme-apps",
        "--owner",
        "account",
        "--dev-passkey",
        pk,
    ]);
    let id = s(&created["id"]);
    let listed = alice.run(&["deployment", "list"]);
    assert_eq!(listed["items"][0]["id"], id.as_str(), "{listed}");

    // Offer: a new app names its package; the next offer keeps it.
    let new_app = alice
        .try_run(&[
            "deployment",
            "offer",
            "acme-apps",
            "notes",
            "1.0.0",
            "--dev-passkey",
            pk,
        ])
        .unwrap_err();
    assert!(new_app.contains("--package"), "{new_app}");
    let _ = alice.run(&[
        "deployment",
        "offer",
        "acme-apps",
        "notes",
        "1.0.0",
        "--package",
        "com.test.dep",
        "--dev-passkey",
        pk,
    ]);
    let _ = alice.run(&[
        "deployment",
        "offer",
        "acme-apps",
        "notes",
        "1.1.0",
        "--dev-passkey",
        pk,
    ]);
    let got = alice.run(&["deployment", "get", "acme-apps"]);
    assert_eq!(got["id"], id.as_str(), "{got}");
    assert_eq!(got["apps"][0]["version"], "1.1.0", "{got}");
    assert_eq!(got["apps"][0]["package"], "com.test.dep", "{got}");

    // A secret's value comes from stdin and is never answered or listed.
    let secret_set = |extra: &[&str], value: &str| {
        use std::io::Write as _;
        let mut args = vec!["deployment", "secret", "set", "acme-apps", "API_KEY"];
        args.extend_from_slice(extra);
        let mut child = alice
            .cmd()
            .args(&args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        child
            .stdin
            .take()
            .unwrap()
            .write_all(value.as_bytes())
            .unwrap();
        child.wait_with_output().unwrap()
    };
    let asked = secret_set(&[], "sk-test-1\n");
    assert!(!asked.status.success());
    assert!(String::from_utf8_lossy(&asked.stderr).contains("CONFIRM_REQUIRED"));
    let empty = secret_set(&["--dev-passkey", pk], "");
    assert!(String::from_utf8_lossy(&empty.stderr).contains("no value for API_KEY"));
    let set = secret_set(&["--dev-passkey", pk], "sk-test-1\n");
    assert!(
        set.status.success(),
        "{}",
        String::from_utf8_lossy(&set.stderr)
    );
    let set_out = String::from_utf8_lossy(&set.stdout).into_owned();
    assert!(!set_out.contains("sk-test-1"), "{set_out}");
    let secrets = alice.run(&["deployment", "secret", "list", "acme-apps"]);
    let row = &secrets["secrets"]["API_KEY"];
    assert_eq!(row["set"], true, "{secrets}");
    assert!(row["fingerprint"].is_string(), "{secrets}");
    assert!(!secrets.to_string().contains("sk-test-1"), "{secrets}");
    let _ = alice.run(&[
        "deployment",
        "secret",
        "clear",
        "acme-apps",
        "API_KEY",
        "--dev-passkey",
        pk,
    ]);
    let secrets = alice.run(&["deployment", "secret", "list", "acme-apps"]);
    assert_eq!(secrets["secrets"]["API_KEY"]["set"], false, "{secrets}");

    // A customer makes an instance from the offer; usage counts it per organization.
    let bob = Meroctl {
        home: root.join("bob-deployments"),
    };
    let bob_pk = root.join("bob-deployments-passkey.json");
    let _ = bob.run(&["node", "add", "local", url, "--allow-mock"]);
    let _ = bob.run(&["login", "--dev-passkey", path(&bob_pk), "--name", "bob"]);
    let bobs_org = s(&bob.run(&["org", "create", "Globex"])["orgId"]);
    let made = bob.run(&[
        "raw",
        "post",
        "/apps",
        &json!({ "deployment": id, "package": "com.test.dep", "org": bobs_org, "name": "n" })
            .to_string(),
    ]);
    let customer_app = s(&made["appId"]);
    let usage = alice.run(&["deployment", "usage", "acme-apps", "--by", "org"]);
    assert_eq!(usage["items"][0]["orgId"], bobs_org.as_str(), "{usage}");
    assert_eq!(usage["items"][0]["instances"], 1, "{usage}");
    assert_eq!(usage["items"][0]["apps"][0]["version"], "1.1.0", "{usage}");
    let csv = alice.run(&["deployment", "usage", "acme-apps", "--by", "org", "--csv"]);
    let csv = s(&csv);
    let mut lines = csv.lines();
    assert_eq!(
        lines.next(),
        Some("org_id,name,instances,members,active_members_30d,releases,first_created_at")
    );
    assert!(
        lines.next().is_some_and(
            |l| l.starts_with(&format!("{bobs_org},Globex,1,1,")) && l.contains("notes@1.1.0")
        ),
        "{csv}"
    );
    let since = alice
        .try_run(&[
            "deployment",
            "usage",
            "acme-apps",
            "--by",
            "org",
            "--since",
            "2026-11-01",
        ])
        .unwrap_err();
    assert!(since.contains("not supported by the node yet"), "{since}");
    assert_eq!(
        alice.run(&["deployment", "orgs", "acme-apps"])["items"][0]["orgId"],
        bobs_org.as_str()
    );

    // Handed to bob's account: offered, cancelled, offered again and accepted.
    let bob_id = s(&bob.run(&["whoami"])["accountId"]);
    let to_bob = format!("account:{bob_id}");
    let offer_to_bob = [
        "deployment",
        "transfer",
        "acme-apps",
        "--to",
        &to_bob,
        "--dev-passkey",
        pk,
    ];
    let _ = alice.run(&offer_to_bob);
    let _ = alice.run(&[
        "deployment",
        "cancel-transfer",
        "acme-apps",
        "--dev-passkey",
        pk,
    ]);
    let _ = alice.run(&offer_to_bob);
    let offered = bob.run(&["deployment", "list"]);
    assert_eq!(offered["offered"][0]["id"], id.as_str(), "{offered}");
    let accept = [
        "deployment",
        "accept",
        &id,
        "--to",
        "account",
        "--dev-passkey",
        path(&bob_pk),
    ];
    // The offered release is alice's organization's: bob installs it before taking over.
    let unusable = bob.try_run(&accept).unwrap_err();
    assert!(unusable.contains("OFFERS_NOT_USABLE"), "{unusable}");
    let _ = bob.run(&[
        "package",
        "install",
        "--path",
        path(&app.join("dist/com.test.dep-1.1.0.mpk")),
    ]);
    let _ = bob.run(&accept);
    assert_eq!(alice.run(&["deployment", "list"])["items"], json!([]));

    // Taken down by its new owner: withdrawn once no instance runs it, then deleted.
    let _ = bob.run(&["instance", "delete", &customer_app]);
    let bob_pk = path(&bob_pk);
    let _ = bob.run(&[
        "deployment",
        "withdraw",
        "acme-apps",
        "notes",
        "--dev-passkey",
        bob_pk,
    ]);
    let _ = bob.run(&["deployment", "delete", "acme-apps", "--dev-passkey", bob_pk]);
    assert_eq!(bob.run(&["deployment", "list"])["items"], json!([]));
}

/// POST `len` bytes to the proxy at `base` over a plain socket, the whole body
/// written before anything is read (or, with `expect`, only the head, waiting
/// for `100 Continue`), and return what came back. A write or read error is a
/// failure: it is what a client sees when the body is left unread.
async fn upload_then_read(base: &str, len: usize, expect: bool) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let addr = base.trim_start_matches("http://");
    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    let expect = if expect {
        "Expect: 100-continue\r\n"
    } else {
        ""
    };
    let head = format!(
        "POST /apps/none/blobs HTTP/1.1\r\nHost: {addr}\r\nContent-Type: \
         application/octet-stream\r\nContent-Length: {len}\r\n{expect}\r\n"
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    if expect.is_empty() {
        let chunk = vec![7u8; 1 << 20];
        let mut left = len;
        while left > 0 {
            let n = left.min(chunk.len());
            socket
                .write_all(&chunk[..n])
                .await
                .unwrap_or_else(|e| panic!("the body was cut off after {} bytes: {e}", len - left));
            left -= n;
        }
    }
    let mut answer = Vec::new();
    let read = tokio::time::timeout(Duration::from_secs(60), async {
        let mut buf = [0u8; 4096];
        loop {
            match socket.read(&mut buf).await {
                Ok(0) => break Ok(()),
                Ok(n) => {
                    answer.extend_from_slice(&buf[..n]);
                    if answer.windows(4).any(|w| w == b"\r\n\r\n") && answer.ends_with(b"}") {
                        break Ok(());
                    }
                }
                Err(e) => break Err(e),
            }
        }
    })
    .await
    .expect("an answer within 60 s");
    read.unwrap_or_else(|e| panic!("no answer: {e}"));
    String::from_utf8_lossy(&answer).into_owned()
}

/// `meroctl proxy`: a node's API as plain HTTP on loopback, every request
/// sent through the attested, sealed channel. Plain `reqwest` here, as curl or
/// an OpenAPI client would call it: the saved session goes on a request that
/// carries none, a request's own `Authorization` is passed through, a `412`
/// step-up round-trips, an event stream stays a stream, and a web page's
/// request is refused.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn the_proxy_serves_the_api_as_plain_http() {
    let dir = tempfile::tempdir().unwrap();
    let mut attempt = 0;
    let cluster = loop {
        attempt += 1;
        let started = calimero_node::local::start(
            1,
            free_base_port(),
            &dir.path().join(format!("cluster{attempt}")),
            "ops-token",
            vec!["http://localhost:3000".into()],
            None,
        )
        .await;
        match started {
            Ok(c) => break c,
            Err(e) if attempt < 5 && port_taken(&e) => continue,
            Err(e) => panic!("the local cluster did not start: {e:?}"),
        }
    };
    let url = cluster.urls[0].clone();
    let root = dir.path().to_path_buf();
    let alice = Meroctl {
        home: root.join("alice"),
    };
    let pk = root.join("alice-passkey.json");
    let mpk_path = root.join("kv.mpk");

    // Sign up as a meroctl user would; the proxy uses the saved session.
    let (account, mut proxy) = {
        let (url, pk, mpk_path) = (url.clone(), pk.clone(), mpk_path.clone());
        let kv = tokio::task::spawn_blocking(kv_wasm).await.unwrap();
        let publisher = ed25519_dalek::SigningKey::from_bytes(&[9; 32]);
        std::fs::write(&mpk_path, mpk("com.test.kv", "1.0.0", &kv, &publisher)).unwrap();
        tokio::task::spawn_blocking(move || {
            // A real node's quote is required by default: the proxy refuses this one.
            let refused = alice
                .cmd()
                .args(["--node", &url, "proxy", "--listen", "127.0.0.1:0"])
                .output()
                .unwrap();
            assert!(!refused.status.success());
            assert!(
                String::from_utf8_lossy(&refused.stderr).contains("mock quote refused"),
                "{}",
                String::from_utf8_lossy(&refused.stderr)
            );
            // Nor does it serve beyond loopback unless told to.
            let remote = alice
                .cmd()
                .args([
                    "--node",
                    &url,
                    "--allow-mock",
                    "proxy",
                    "--listen",
                    "0.0.0.0:0",
                ])
                .output()
                .unwrap();
            assert!(String::from_utf8_lossy(&remote.stderr).contains("--allow-remote"));

            let _ = alice.run(&["node", "add", "local", &url, "--allow-mock"]);
            let me = alice.run(&["login", "--dev-passkey", path(&pk), "--name", "alice"]);
            let child = alice
                .cmd()
                .args(["proxy", "--listen", "127.0.0.1:0"])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()
                .unwrap();
            (s(&me["accountId"]), child)
        })
        .await
        .unwrap()
    };
    let mut stdout = std::io::BufReader::new(proxy.stdout.take().unwrap());
    let mut line = String::new();
    let _n = std::io::BufRead::read_line(&mut stdout, &mut line).unwrap();
    let started: Value = serde_json::from_str(&line).unwrap_or_else(|e| panic!("{line:?}: {e}"));
    let base = s(&started["listening"]);
    let http = reqwest::Client::new();
    let at = |p: &str| format!("{base}{p}");

    // Plain requests, with the saved session.
    let health = http.get(at("/health")).send().await.unwrap();
    assert_eq!(health.status(), 200);
    let me: Value = http
        .get(at("/auth/me"))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(me["accountId"], account);

    // A request's own credential is passed through as it is.
    let theirs = http
        .get(at("/auth/me"))
        .bearer_auth("not-a-session")
        .send()
        .await
        .unwrap();
    assert_eq!(theirs.status(), 401);

    // A web page's request is refused: the proxy holds the user's session.
    let page = http
        .get(at("/auth/me"))
        .header("origin", "https://evil.example")
        .send()
        .await
        .unwrap();
    assert_eq!(page.status(), 403);
    let refused: Value = page.json().await.unwrap();
    assert_eq!(refused["error"], "BROWSER_REFUSED");

    // A body past the sealed cap, sent whole before the answer is read (as
    // `git push` and curl do): the proxy reads and drops it, so the client
    // gets the 413, not a reset or a broken pipe.
    let too_large = upload_then_read(&base, 200_000_000, false).await;
    assert!(too_large.starts_with("HTTP/1.1 413"), "{too_large}");
    assert!(too_large.contains("\"TOO_LARGE\""), "{too_large}");
    assert!(too_large.contains("64 MiB"), "{too_large}");
    // A client waiting for `100 Continue` has sent nothing: it is answered at once.
    let waiting = upload_then_read(&base, 70_000_000, true).await;
    assert!(waiting.starts_with("HTTP/1.1 413"), "{waiting}");
    assert!(waiting.contains("\"TOO_LARGE\""), "{waiting}");

    // The 412 step-up round trip: the node's challenge comes back as it is,
    // the caller signs it and sends the same request again with `confirm`.
    let org: Value = http
        .post(at("/orgs"))
        .json(&json!({ "name": "acme" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let org = s(&org["orgId"]);
    let asked = http
        .delete(at(&format!("/orgs/{org}")))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(asked.status(), 412);
    let asked: Value = asked.json().await.unwrap();
    assert_eq!(asked["error"], "CONFIRM_REQUIRED");
    let challenge =
        calimero_identity::from_b64url(asked["details"]["challenge"].as_str().unwrap()).unwrap();
    let mut passkey = calimero_identity::testing::SoftAuthenticator::from_json(
        &std::fs::read_to_string(&pk).unwrap(),
    )
    .map_err(|e| e.to_string())
    .unwrap();
    let assertion = passkey.assert(&challenge);
    let confirmed = http
        .delete(at(&format!("/orgs/{org}")))
        .json(&json!({
            "confirm": { "challengeId": asked["details"]["challengeId"], "assertion": assertion }
        }))
        .send()
        .await
        .unwrap();
    assert_eq!(confirmed.status(), 200, "{:?}", confirmed.text().await);

    // A raw body (a signed package), then an app instance and a call.
    let installed = http
        .post(at("/packages"))
        .header("content-type", "application/octet-stream")
        .body(std::fs::read(&mpk_path).unwrap())
        .send()
        .await
        .unwrap();
    assert_eq!(installed.status(), 200, "{:?}", installed.text().await);
    let app: Value = http
        .post(at("/apps"))
        .json(&json!({ "name": "notes", "package": "com.test.kv", "version": "1.0.0" }))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    let app = s(&app["appId"]);
    let call = http
        .post(at(&format!("/apps/{app}/intents")))
        .json(&json!({ "method": "set", "args": { "key": "a", "value": "1" }, "idempotencyKey": "proxy-1" }))
        .send()
        .await
        .unwrap();
    assert_eq!(call.status(), 200, "{:?}", call.text().await);

    // The event stream, passed through as a stream.
    let events = http
        .get(at(&format!("/apps/{app}/events")))
        .query(&[("from", "0")])
        .send()
        .await
        .unwrap();
    assert_eq!(events.status(), 200);
    assert!(events.headers()["content-type"]
        .to_str()
        .unwrap()
        .starts_with("text/event-stream"));
    let mut stream = events.bytes_stream();
    let mut seen = String::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !seen.contains("\n\n") || !seen.contains("data:") {
        let chunk = tokio::time::timeout_at(deadline, futures_util::StreamExt::next(&mut stream))
            .await
            .expect("an event within 30 s")
            .expect("the stream stays open")
            .unwrap();
        seen.push_str(&String::from_utf8_lossy(&chunk));
    }
    assert!(seen.contains("event:"), "{seen}");
    drop(stream);

    // The API's document: the node's when it serves one, else a clear 404.
    let spec = http.get(at("/openapi.json")).send().await.unwrap();
    if spec.status() == 200 {
        let spec: Value = spec.json().await.unwrap();
        assert_eq!(spec["servers"][0]["url"], base);
    } else {
        assert_eq!(spec.status(), 404);
        let note: Value = spec.json().await.unwrap();
        assert!(s(&note["message"]).contains("--openapi"), "{note}");
    }

    let _ = proxy.kill();
    let out = proxy.wait_with_output().unwrap();
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(log.contains("GET /auth/me -> 200"), "{log}");
    // Never a credential in the log.
    assert!(!log.contains("not-a-session"), "{log}");
    cluster.stop().await;
}

/// A command whose session token the node no longer takes refreshes it and saves the new session
/// at once, whatever the command then answers: the next command goes on with it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_session_refreshed_during_a_command_is_the_next_commands() {
    let dir = tempfile::tempdir().unwrap();
    let mut attempt = 0;
    let cluster = loop {
        attempt += 1;
        let origins = vec!["http://localhost:3000".into()];
        let mut options = calimero_node::local::Options::new(1, free_base_port(), origins, None);
        // Every refresh exchanges its token, so the one before is spent.
        options.refresh_rotate_after = Duration::ZERO;
        let state = dir.path().join(format!("cluster{attempt}"));
        match calimero_node::local::start_on(&state, "ops-token", options).await {
            Ok(c) => break c,
            Err(e) if attempt < 5 && port_taken(&e) => continue,
            Err(e) => panic!("the local cluster did not start: {e:?}"),
        }
    };
    let url = cluster.urls[0].clone();
    let root = dir.path().to_path_buf();
    tokio::task::spawn_blocking(move || {
        let alice = Meroctl {
            home: root.join("alice"),
        };
        let pk = root.join("alice-passkey.json");
        let _ = alice.run(&["node", "add", "local", &url, "--allow-mock"]);
        let me = alice.run(&["login", "--dev-passkey", path(&pk), "--name", "alice"]);
        for (command, answers) in [("auth/me", true), ("apps/none", false)] {
            refuse_saved_token(&alice);
            let answered = alice.try_run(&["raw", "get", command]);
            assert_eq!(answered.is_ok(), answers, "{command}: {answered:?}");
            assert_eq!(alice.run(&["whoami"])["accountId"], me["accountId"]);
        }
    })
    .await
    .unwrap();
    cluster.stop().await;
}

/// Replace the saved session token with one no node takes; its refresh token stays.
fn refuse_saved_token(person: &Meroctl) {
    let file = person.home.join("meroctl/sessions.json");
    let mut all: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    for session in all.as_object_mut().unwrap().values_mut() {
        session["sessionToken"] = json!("v2.none.none");
    }
    std::fs::write(&file, all.to_string()).unwrap();
}

/// `ops set-quotas` reads its JSON into the node's closed quota body: a key the
/// body does not list (a typo) is refused here, naming it, before anything is
/// sent, rather than dropped and the rest applied. No node listens at the URL,
/// so reaching it would answer a connection error instead.
#[test]
fn a_misspelled_quota_is_refused_before_it_is_sent() {
    let home = tempfile::tempdir().unwrap();
    let meroctl = Meroctl {
        home: home.path().to_owned(),
    };
    let refused = meroctl
        .try_run(&[
            "--api",
            "http://127.0.0.1:1/",
            "--ops-token",
            "ops-token",
            "ops",
            "set-quotas",
            r#"{"maxAppsPerAcount": 5}"#,
        ])
        .unwrap_err();
    assert!(
        refused.contains("unknown field `maxAppsPerAcount`"),
        "{refused}"
    );
}

/// After the cluster starts over (`local up --fresh`) its passkey file's
/// passkey is unknown there, which the cluster answers exactly as it answers a
/// passkey removed from its account, so `login` never signs up on its own (a
/// removed passkey stays refused: the `account-passkeys` upgrade case). It says
/// what to do, leaves the file as it was, and a new file signs up.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn a_cluster_that_started_over_refuses_the_old_passkey_file_and_says_what_to_do() {
    let dir = tempfile::tempdir().unwrap();
    let start = |name: &'static str, port: u16| {
        let path = dir.path().join(name);
        async move {
            calimero_node::local::start(
                1,
                port,
                &path,
                "ops-token",
                vec!["http://localhost:3000".into()],
                None,
            )
            .await
        }
    };
    let mut attempt = 0;
    let (first, port) = loop {
        attempt += 1;
        let port = free_base_port();
        match start("first", port).await {
            Ok(c) => break (c, port),
            Err(e) if attempt < 5 && port_taken(&e) => continue,
            Err(e) => panic!("the local cluster did not start: {e:?}"),
        }
    };
    let url = first.urls[0].clone();
    let home = dir.path().join("home");
    let file = dir.path().join("me.json");
    let login = {
        let (home, url, file) = (home.clone(), url.clone(), file.display().to_string());
        move || {
            let me = Meroctl { home: home.clone() };
            let _ = me.run(&["node", "add", "local", &url, "--allow-mock"]);
            me.try_run(&["login", "--dev-passkey", &file, "--name", "me"])
        }
    };
    let before = tokio::task::spawn_blocking(login.clone())
        .await
        .unwrap()
        .unwrap();
    let kept = std::fs::read_to_string(&file).unwrap();
    first.stop().await;

    // The same port, a new cluster: what `local up --fresh` makes.
    let second = start("second", port).await.unwrap();
    let refused = tokio::task::spawn_blocking(login.clone())
        .await
        .unwrap()
        .unwrap_err();
    assert!(
        refused.contains("PASSKEY_UNKNOWN_HERE")
            && refused.contains("started over")
            && refused.contains("new passkey file"),
        "{refused}"
    );
    let key = |t: &str| {
        let v: Value = serde_json::from_str(t).unwrap();
        (v["pkcs8"].clone(), v["credentialId"].clone())
    };
    assert_eq!(
        key(&std::fs::read_to_string(&file).unwrap()),
        key(&kept),
        "the file is left as it was"
    );

    // As the message says: a new passkey file signs up.
    std::fs::remove_file(&file).unwrap();
    let after = tokio::task::spawn_blocking(login).await.unwrap().unwrap();
    assert_ne!(
        after["accountId"], before["accountId"],
        "a new account on the new cluster"
    );
    let who = tokio::task::spawn_blocking(move || Meroctl { home }.run(&["whoami"]))
        .await
        .unwrap();
    assert_eq!(who["accountId"], after["accountId"], "{who}");
    second.stop().await;
}
