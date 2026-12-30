//! `merod init`, `config`, `run`, `inspect` and `attest`, through the binary: v1's
//! command line over the node.

#![allow(
    clippy::unwrap_used,
    reason = "a test's panic is its report; clippy.toml exempts #[test] fns, not their helpers"
)]

use std::io::{BufRead, BufReader, Read, Write};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Output};
use std::time::{Duration, Instant};

const CLUSTER_IDENTITY: &str = "c0bfb91fd240b8b36345da220f2a4040028c563d3499d01af91919e90fe1990a"; // a strong point: what `[1; 32]` as cluster key derives

fn merod(home: &Path) -> Command {
    let mut c = Command::new(env!("CARGO_BIN_EXE_merod"));
    let _ = c.env("CALIMERO_HOME", home).env("RUST_LOG", "warn");
    for (k, _) in std::env::vars() {
        if k.starts_with("MEROD_") || k.starts_with("MERO_TEE_") {
            let _ = c.env_remove(k);
        }
    }
    c
}

/// `[workspace.metadata.workspaces].version` of the root `Cargo.toml`, read
/// here independently of the build script that feeds `RELEASE_VERSION`.
fn workspace_release() -> String {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../Cargo.toml");
    let text = std::fs::read_to_string(root).unwrap();
    let section = text
        .split("[workspace.metadata.workspaces]")
        .nth(1)
        .expect("the root Cargo.toml has [workspace.metadata.workspaces]");
    let line = section
        .lines()
        .find(|l| l.trim_start().starts_with("version"))
        .expect("[workspace.metadata.workspaces] names a version");
    line.split('"').nth(1).unwrap().to_owned()
}

#[test]
fn version_names_the_release() {
    let out = ok(merod(Path::new("/nonexistent"))
        .arg("--version")
        .output()
        .unwrap());
    // The cut is SemVer build metadata: `1.0.0-rc.45` prints as `1.0.0+rc.45`.
    let release = workspace_release();
    let printed = match release.split_once('-') {
        Some((core, cut)) => format!("{core}+{cut}"),
        None => release,
    };
    assert_eq!(out.trim(), format!("merod {printed}"));
    assert_eq!(calimero_node::BUILD_VERSION, printed);
    assert!(!out.contains("0.0.0"), "{out}");
}

fn ok(out: Output) -> String {
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn health(port: u16) -> Option<String> {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    write!(
        s,
        "GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out.contains("200 OK").then_some(out)
}

fn send(child: &Child, signal: &str) {
    let sent = Command::new("kill")
        .args([signal, &child.id().to_string()])
        .status()
        .unwrap();
    assert!(sent.success(), "kill {signal}");
}

fn exit_of(mut child: Child) -> ExitStatus {
    let deadline = Instant::now() + Duration::from_secs(20);
    while Instant::now() < deadline {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    let _ = child.kill();
    panic!("merod did not stop");
}

/// Asks for a stop with `signal` (`-INT` as a terminal does, `-TERM` as systemd and Docker do):
/// the process finishes it and exits with 0, which one ended by the signal does not.
fn stop_with(signal: &str, child: Child) {
    send(&child, signal);
    let status = exit_of(child);
    assert!(status.success(), "{signal}: {status}");
}

#[test]
fn init_config_run_and_inspect_a_node() {
    let home = tempfile::tempdir().unwrap();
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let url = format!("http://127.0.0.1:{port}");
    let listen = format!("127.0.0.1:{port}");
    let peer = format!("1={url}");

    let written = ok(merod(home.path())
        .args([
            "--node",
            "n1",
            "init",
            "--node-id",
            "1",
            "--public-url",
            &url,
        ])
        .args([
            "--listen",
            &listen,
            "--peers",
            &peer,
            "--bootstrap",
            "--dev",
        ])
        .args(["--replicas", "1", "--app-upgrades", "operator"])
        .output()
        .unwrap());
    let file = home.path().join("n1").join("config.toml");
    assert_eq!(written.trim(), file.to_str().unwrap());
    let text = std::fs::read_to_string(&file).unwrap();
    assert!(text.contains("node-id = 1"), "{text}");
    assert!(text.contains("app-upgrades = \"operator\""), "{text}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "the configuration is its owner's only");
    }

    // A second init does not overwrite it; `config` changes it.
    let again = merod(home.path())
        .args([
            "--node",
            "n1",
            "init",
            "--node-id",
            "2",
            "--public-url",
            &url,
        ])
        .output()
        .unwrap();
    assert!(!again.status.success());
    assert!(String::from_utf8_lossy(&again.stderr).contains("config"));
    let changed = ok(merod(home.path())
        .args(["--node", "n1", "config", "--cluster", "test-cluster"])
        .output()
        .unwrap());
    assert!(changed.contains("cluster = \"test-cluster\""), "{changed}");
    assert!(changed.contains("node-id = 1"), "the rest stays: {changed}");

    // A refused configuration says what is missing.
    let missing = merod(home.path())
        .args(["--node", "nobody", "run"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&missing.stderr).contains("node's id"));

    // An rp id the app frontends' or an origin's host cannot use is refused
    // at start, naming the flag, rather than failing every passkey sign-in.
    for (flag, value) in [
        ("--apps-domain", "apps.example.com"),
        ("--origins", "https://evil-calimero.network"),
    ] {
        let refused = merod(home.path())
            .args([
                "--node",
                "n1",
                "run",
                "--rp-id",
                "calimero.network",
                flag,
                value,
            ])
            .output()
            .unwrap();
        assert!(!refused.status.success());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains(flag) && stderr.contains(value), "{stderr}");
    }

    // A verifier the consent page could not link to safely is refused at
    // start, naming the flag.
    for bad in [
        "http://verify.calimero.network",
        "https://verify.calimero.network/?node=1",
        "https://verify.calimero.network/#x",
    ] {
        let refused = merod(home.path())
            .args(["--node", "n1", "run", "--attestation-verifier-url", bad])
            .output()
            .unwrap();
        assert!(!refused.status.success());
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(
            stderr.contains("--attestation-verifier-url") && stderr.contains(bad),
            "{stderr}"
        );
    }
    // A valid one is kept in the file and the node starts with it.
    let changed = ok(merod(home.path())
        .args([
            "--node",
            "n1",
            "config",
            "--attestation-verifier-url",
            "https://verify.calimero.network",
        ])
        .output()
        .unwrap());
    assert!(
        changed.contains("attestation-verifier-url = \"https://verify.calimero.network\""),
        "{changed}"
    );

    // `run` starts the node from the file.
    let child = merod(home.path())
        .args(["--node", "n1", "run"])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    let answer = loop {
        if let Some(a) = health(port) {
            break a;
        }
        assert!(Instant::now() < deadline, "merod never answered /health");
        std::thread::sleep(Duration::from_millis(200));
    };
    assert!(answer.contains("\"node\":1"), "{answer}");
    stop_with("-INT", child);

    // `inspect` reads the stopped node's store from its data directory.
    let inspected = ok(merod(home.path())
        .args(["--node", "n1", "inspect"])
        .output()
        .unwrap());
    assert!(inspected.contains("groups"), "{inspected}");
}

/// A bootstrapped one-node cluster from flags alone.
fn one_node(home: &Path, port: u16) -> Command {
    let url = format!("http://127.0.0.1:{port}");
    let mut command = merod(home);
    let _ = command
        .args(["run", "--dev", "--bootstrap", "--node-id", "1"])
        .args(["--replicas", "1", "--app-upgrades", "operator"])
        .args(["--public-url", &url, "--peers", &format!("1={url}")])
        .args(["--listen", &format!("127.0.0.1:{port}")])
        .arg("--data-dir")
        .arg(home.join("data"));
    command
}

/// [`one_node`], once it answers `/health`.
fn running_node(home: &Path, port: u16) -> Child {
    let child = one_node(home, port).spawn().unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while health(port).is_none() {
        assert!(Instant::now() < deadline, "merod never answered /health");
        std::thread::sleep(Duration::from_millis(200));
    }
    child
}

/// Signals a process the moment it prints a line with `said`: it stops cleanly.
fn stop_once_it_says(said: &str, command: &mut Command) {
    let mut child = command
        .stdout(std::process::Stdio::piped())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains(said) {
        line.clear();
        assert_ne!(out.read_line(&mut line).unwrap(), 0, "never said {said:?}");
    }
    // Read on, so that it never waits for a full pipe.
    let rest = std::thread::spawn(move || std::io::copy(&mut out, &mut std::io::sink()));
    stop_with("-INT", child);
    let _read = rest.join().unwrap().unwrap();
}

/// A node, a job node and a local cluster each stop cleanly on a signal sent as soon as they
/// say they serve.
#[test]
fn a_signal_right_after_the_start_stops_cleanly() {
    let home = tempfile::tempdir().unwrap();
    let node = &mut one_node(home.path(), free_port());
    stop_once_it_says("merod serving", node.env("RUST_LOG", "calimero_node=info"));

    let job = &mut merod(home.path());
    let _ = job
        .args(["run", "--job-node", "--dev", "--node-id", "9"])
        .args(["--cluster-identity", CLUSTER_IDENTITY])
        .args(["--listen", "127.0.0.1:0"])
        .arg("--data-dir")
        .arg(home.path().join("job"));
    stop_once_it_says("merod serving", job.env("RUST_LOG", "calimero_node=info"));

    let local = &mut merod(home.path());
    let _ = local
        .args(["local", "--nodes", "1", "--base-port"])
        .arg((free_port() - 1).to_string())
        .arg("--dir")
        .arg(home.path().join("cluster"));
    stop_once_it_says("dev-passkey.json", local);
}

/// A node that waits for its cluster's key, which no peer brings here, ends soon after a signal,
/// and at once on a second one.
#[test]
fn a_signal_during_the_start_ends_it() {
    let (home, port) = (tempfile::tempdir().unwrap(), free_port());
    let starting = |signals: &[&str]| {
        let child = merod(home.path())
            .args(["run", "--dev", "--node-id", "2"])
            .args(["--public-url", &format!("http://127.0.0.1:{port}")])
            .args(["--peers", "1=http://127.0.0.1:1"])
            .args(["--listen", &format!("127.0.0.1:{port}"), "--data-dir"])
            .arg(home.path().join("data"))
            .spawn()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(60);
        while std::net::TcpStream::connect(("127.0.0.1", port)).is_err() {
            assert!(Instant::now() < deadline, "merod does not listen");
            std::thread::sleep(Duration::from_millis(50));
        }
        let asked = Instant::now();
        for signal in signals {
            send(&child, signal);
            std::thread::sleep(Duration::from_millis(200));
        }
        (exit_of(child).code(), asked.elapsed())
    };
    let (code, took) = starting(&["-TERM"]);
    assert_eq!(code, Some(143));
    assert!(took < Duration::from_secs(5), "{took:?}");
    let (code, took) = starting(&["-TERM", "-INT"]);
    assert_eq!(code, Some(130));
    assert!(took < Duration::from_secs(2), "{took:?}");
}

#[test]
fn sigterm_stops_a_node_cleanly() {
    let home = tempfile::tempdir().unwrap();
    stop_with("-TERM", running_node(home.path(), free_port()));
}

/// The first signal lets open requests finish; the second does not wait for them.
#[test]
fn a_second_signal_ends_a_stopping_node_at_once() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let child = running_node(home.path(), port);
    // A request whose body never comes keeps the server draining.
    let mut open = std::net::TcpStream::connect(("127.0.0.1", port)).unwrap();
    write!(
        open,
        "POST /auth/account-proof HTTP/1.1\r\nHost: 127.0.0.1\r\n\
         Content-Type: application/json\r\nContent-Length: 9\r\n\r\n"
    )
    .unwrap();
    std::thread::sleep(Duration::from_millis(200));
    send(&child, "-TERM");
    std::thread::sleep(Duration::from_millis(300));
    send(&child, "-INT");
    assert_eq!(exit_of(child).code(), Some(130));
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

/// `GET path` on 127.0.0.1:port: the status line and the body.
fn get(port: u16, path: &str) -> Option<(String, String)> {
    let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).ok()?;
    s.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    write!(
        s,
        "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n"
    )
    .ok()?;
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    let (head, body) = out.split_once("\r\n\r\n")?;
    Some((head.lines().next()?.to_owned(), body.to_owned()))
}

fn verify(
    doc: &calimero_client::attest::release::ReleaseAttestation,
    nonce: &[u8; 32],
    allow_mock: bool,
) -> eyre::Result<calimero_client::attest::release::VerifiedRelease> {
    let policy = calimero_client::Policy {
        allow_mock,
        ..calimero_client::Policy::default()
    };
    tokio::runtime::Runtime::new().unwrap().block_on(
        calimero_client::attest::release::verify_release(doc, nonce, &policy),
    )
}

/// A release attestation needs no node, no store and no KMS: a boot script
/// runs it before the KMS has released anything.
#[test]
fn attest_prints_a_release_attestation_bound_to_the_nonce() {
    let home = tempfile::tempdir().unwrap();
    let nonce = [9u8; 32];
    let out = ok(merod(home.path())
        .args([
            "attest",
            "--dev",
            "--nonce",
            &hex::encode(nonce),
            "--tee-release",
            "2.4.0",
            "--tee-profile",
            "locked-read-only",
        ])
        .output()
        .unwrap());
    let doc: calimero_client::attest::release::ReleaseAttestation =
        serde_json::from_str(&out).unwrap();
    assert!(doc.mock);
    // The release this build is, never the workspace placeholder `0.0.0`
    // every crate's `CARGO_PKG_VERSION` is: a verifier pins the claim's
    // version to the release it trusts.
    assert_eq!(doc.claim.merod_version, calimero_node::RELEASE_VERSION);
    assert_ne!(doc.claim.merod_version, "0.0.0");
    assert_eq!(doc.claim.merod_version, workspace_release());
    assert_eq!(doc.claim.tee_release.as_deref(), Some("2.4.0"));
    assert_eq!(doc.claim.tee_profile.as_deref(), Some("locked-read-only"));
    assert_eq!(doc.claim.identity, None);
    // The digest of the binary that made it.
    let binary = std::fs::read(env!("CARGO_BIN_EXE_merod")).unwrap();
    assert_eq!(
        doc.claim.merod_sha256,
        Some(hex::encode(calimero_identity::sha256(&binary)))
    );

    let verified = verify(&doc, &nonce, true).unwrap();
    assert_eq!(verified.claim, doc.claim);
    let err = verify(&doc, &[8; 32], true).unwrap_err();
    assert!(err.to_string().contains("nonce mismatch"), "{err}");
    let err = verify(&doc, &nonce, false).unwrap_err();
    assert!(err.to_string().contains("mock quote refused"), "{err}");

    // `--out`, and the configured node's `--dev` and release.
    let _ = ok(merod(home.path())
        .args([
            "--node",
            "n1",
            "init",
            "--node-id",
            "1",
            "--public-url",
            "http://127.0.0.1:1",
            "--dev",
            "--tee-release",
            "2.5.0",
        ])
        .output()
        .unwrap());
    let file = home.path().join("attestation.json");
    let _ = ok(merod(home.path())
        .args(["--node", "n1", "attest", "--out"])
        .arg(&file)
        .output()
        .unwrap());
    let doc: calimero_client::attest::release::ReleaseAttestation =
        serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert!(doc.mock);
    assert_eq!(doc.claim.tee_release.as_deref(), Some("2.5.0"));
    let nonce: [u8; 32] = hex::decode(&doc.nonce).unwrap().try_into().unwrap();
    let _verified = verify(&doc, &nonce, true).unwrap();

    // An identity to bind must exist: it is never created here.
    let missing = home.path().join("no-identity");
    let out = merod(home.path())
        .args(["attest", "--dev", "--identity"])
        .arg(&missing)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(!missing.exists());
    let out = merod(home.path())
        .args(["attest", "--dev", "--nonce", "abcd"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}

/// `--serve`: a fresh quote per caller nonce, until stopped.
#[test]
fn attest_serve_answers_each_nonce() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let child = merod(home.path())
        .args(["attest", "--dev", "--serve", &format!("127.0.0.1:{port}")])
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    let nonce = [3u8; 32];
    let path = format!("/attestation/release?nonce={}", hex::encode(nonce));
    let (status, body) = loop {
        if let Some(answer) = get(port, &path) {
            break answer;
        }
        assert!(
            Instant::now() < deadline,
            "merod attest --serve did not answer"
        );
        std::thread::sleep(Duration::from_millis(100));
    };
    assert!(status.contains("200"), "{status} {body}");
    let doc: calimero_client::attest::release::ReleaseAttestation =
        serde_json::from_str(&body).unwrap();
    let _verified = verify(&doc, &nonce, true).unwrap();
    assert!(verify(&doc, &[4; 32], true).is_err());

    let (status, _) = get(port, "/attestation/release?nonce=00").unwrap();
    assert!(status.contains("400"), "{status}");
    let (status, _) = get(port, "/attestation").unwrap();
    assert!(status.contains("404"), "{status}");
    stop_with("-INT", child);
}

/// `--job-node` takes only what a job node uses: a flag that would make it hold
/// a cluster (here `--bootstrap`, a storage key) is refused before it starts.
#[test]
fn a_job_node_refuses_flags_that_make_no_sense_for_it() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let job = |extra: &[&str]| {
        merod(home.path())
            .args(["--node", "j1", "run", "--job-node", "--dev"])
            .args(["--node-id", "9"])
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .args(extra)
            .output()
            .unwrap()
    };
    for (flag, value) in [("--bootstrap", None), ("--storage-key", Some("aa"))] {
        let out = job(&[Some(flag), value]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>());
        assert!(!out.status.success(), "{flag}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains(&format!("{flag} makes no sense")), "{err}");
    }
    assert!(health(port).is_none(), "nothing started");
}

/// A job node over the binary: a scratch directory, `/health`, an attestation
/// binding its job key, and no receipts.
#[test]
fn a_job_node_attests_its_job_key_and_has_no_receipts() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let data = home.path().join("data");
    let child = merod(home.path())
        .args(["run", "--job-node", "--dev", "--node-id", "9"])
        .args(["--cluster-identity", CLUSTER_IDENTITY])
        .args(["--listen", &format!("127.0.0.1:{port}")])
        .arg("--data-dir")
        .arg(&data)
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while health(port).is_none() {
        assert!(Instant::now() < deadline, "the job node did not start");
        std::thread::sleep(Duration::from_millis(100));
    }
    let nonce = [6u8; 32];
    let jobs = format!("/attestation?nonce={}&purpose=jobs", hex::encode(nonce));
    let (status, body) = get(port, &jobs).unwrap();
    assert!(status.contains("200"), "{status} {body}");
    let doc: calimero_client::attest::AttestationDoc = serde_json::from_str(&body).unwrap();
    let mock = calimero_client::Policy {
        allow_mock: true,
        ..calimero_client::Policy::default()
    };
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (transport, job_key) = rt
        .block_on(calimero_client::attest::verify_job_key(&doc, &nonce, &mock))
        .unwrap();
    assert_eq!(hex::encode(transport), doc.transport_key);
    assert_eq!(Some(hex::encode(job_key)), doc.job_key);
    // Another nonce does not verify the same document.
    assert!(rt
        .block_on(calimero_client::attest::verify_job_key(
            &doc, &[7; 32], &mock
        ))
        .is_err());

    let receipts = format!("/attestation?nonce={}&purpose=receipts", hex::encode(nonce));
    let (status, _) = get(port, &receipts).unwrap();
    assert!(status.contains("404"), "{status}");
    // No other attestation: a channel that attests the transport key the usual way never opens.
    let plain = format!("/attestation?nonce={}", hex::encode(nonce));
    let (status, _) = get(port, &plain).unwrap();
    assert!(status.contains("404"), "{status}");

    assert!(data.join("scratch").is_dir());
    assert!(!data.join("raft").exists() && !data.join("cluster.key").exists());
    stop_with("-TERM", child);
}

/// A job node needs the identity of the cluster whose work it takes, as 32 bytes of hex.
#[test]
fn a_job_node_needs_the_cluster_identity_it_takes_work_from() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let job = |extra: &[&str]| {
        merod(home.path())
            .args([
                "--node",
                "j2",
                "run",
                "--job-node",
                "--dev",
                "--node-id",
                "9",
            ])
            .args(["--listen", &format!("127.0.0.1:{port}")])
            .args(extra)
            .output()
            .unwrap()
    };
    let out = job(&[]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--cluster-identity is required"), "{err}");
    for bad in ["zz", "ab", &"ab".repeat(33)] {
        let out = job(&["--cluster-identity", bad]);
        assert!(!out.status.success(), "{bad}");
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("64 hex digits"), "{err}");
    }
    // A key anyone can sign with is no identity.
    let weak = format!("01{}", "00".repeat(31));
    let out = job(&["--cluster-identity", &weak]);
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("weak"), "{err}");
    // The peers of a cluster node mean nothing to it.
    let out = job(&[
        "--cluster-identity",
        CLUSTER_IDENTITY,
        "--peers",
        "1=http://a:1",
    ]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("--peers makes no sense"));
    assert!(health(port).is_none(), "nothing started");
}

/// A job node outside `--dev` attests itself with a TEE release and profile: without them it
/// does not start.
#[test]
fn a_tdx_job_node_needs_the_release_and_profile_to_attest_itself() {
    let home = tempfile::tempdir().unwrap();
    let out = merod(home.path())
        .args(["run", "--job-node", "--node-id", "9"])
        .args(["--cluster-identity", CLUSTER_IDENTITY])
        .args(["--listen", &format!("127.0.0.1:{}", free_port())])
        .arg("--data-dir")
        .arg(home.path().join("data"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("MERO_TEE_VERSION"), "{err}");
}

/// A TDX node holds its peers to at least the built-in release floor: a lower
/// `--peer-min-release` stops it before it starts.
#[test]
fn a_peer_floor_below_the_built_in_one_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let port = free_port();
    let out = merod(home.path())
        .args(["run", "--node-id", "1"])
        .args(["--public-url", &format!("http://127.0.0.1:{port}/")])
        .args(["--listen", &format!("127.0.0.1:{port}")])
        .args(["--storage-key", &"ab".repeat(32)])
        .args([
            "--tee-release",
            "2.4.0",
            "--tee-profile",
            "locked-read-only",
        ])
        .args(["--peer-min-release", "2.0.0"])
        .arg("--data-dir")
        .arg(home.path().join("data"))
        .output()
        .unwrap();
    assert!(!out.status.success());
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("--peer-min-release 2.0.0 is below")
            && err.contains(calimero_client::attest::DEFAULT_MIN_RELEASE),
        "{err}"
    );
    assert!(health(port).is_none(), "nothing started");
}

/// A cluster's state holds its nodes' votes: `merod local` with fewer nodes
/// than it was made with never reaches a majority and hangs, so it is refused
/// before anything starts, naming the count and `--fresh`.
#[test]
fn local_refuses_another_node_count_than_its_cluster_has() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("cluster");
    for i in 1..=3 {
        std::fs::create_dir_all(dir.join(format!("node{i}"))).unwrap();
    }
    let out = merod(tmp.path())
        .args([
            "local",
            "--nodes",
            "1",
            "--base-port",
            &free_port().to_string(),
            "--dir",
        ])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        !out.status.success(),
        "a one-node start of a three-node cluster ran"
    );
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(
        err.contains("has 3 nodes") && err.contains("--nodes 3") && err.contains("--fresh"),
        "{err}"
    );
    assert!(
        dir.join("node3").exists(),
        "the refused start touched the cluster"
    );
}

/// `OPTIONS /auth/me` from `origin` on 127.0.0.1:port: whether the node allows
/// it (`Access-Control-Allow-Origin` names it).
fn cors_allows(port: u16, origin: &str) -> bool {
    let Ok(mut s) = std::net::TcpStream::connect(("127.0.0.1", port)) else {
        return false;
    };
    let _ = s.set_read_timeout(Some(Duration::from_secs(5)));
    let _ = write!(
        s,
        "OPTIONS /auth/me HTTP/1.1\r\nHost: 127.0.0.1\r\nOrigin: {origin}\r\n\
         Access-Control-Request-Method: POST\r\nConnection: close\r\n\r\n"
    );
    let mut out = String::new();
    let _ = s.read_to_string(&mut out);
    out.lines().any(|l| {
        l.split_once(':').is_some_and(|(k, v)| {
            k.eq_ignore_ascii_case("access-control-allow-origin") && v.trim() == origin
        })
    })
}

/// A page served on another port or host than the defaults (`localhost:3000`,
/// `localhost:5173`) calls a development cluster started with its origin, and
/// passkeys there are bound to `--rp-id`, with frontends under `--apps-domain`.
#[test]
fn local_answers_cors_for_its_origins_and_takes_the_rp_id_and_apps_domain() {
    let tmp = tempfile::tempdir().unwrap();
    let base = free_port() - 1;
    let port = base + 1;
    let child = merod(tmp.path())
        .args([
            "local",
            "--nodes",
            "1",
            "--base-port",
            &base.to_string(),
            "--origins",
            "http://localhost:8080",
            "--rp-id",
            "localhost",
            "--apps-domain",
            "apps.localhost",
            "--dir",
        ])
        .arg(tmp.path().join("cluster"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(60);
    while health(port).is_none() {
        assert!(Instant::now() < deadline, "merod local did not start");
        std::thread::sleep(Duration::from_millis(200));
    }
    let allowed = cors_allows(port, "http://localhost:8080");
    let default = cors_allows(port, "http://localhost:5173");
    // It answers before it is up, and a signal ends it without a clean stop until then.
    send(&child, "-TERM");
    let _status = exit_of(child);
    assert!(allowed, "http://localhost:8080 was refused CORS");
    assert!(!default, "--origins replaces the defaults");

    // An origin the rp id does not cover is refused before anything starts.
    let out = merod(tmp.path())
        .args([
            "local",
            "--nodes",
            "1",
            "--base-port",
            &base.to_string(),
            "--origins",
            "http://app.example.com",
            "--rp-id",
            "localhost",
            "--dir",
        ])
        .arg(tmp.path().join("other"))
        .output()
        .unwrap();
    assert!(!out.status.success(), "a mismatched --rp-id started");
    let err = String::from_utf8_lossy(&out.stderr);
    assert!(err.contains("--rp-id"), "{err}");
}
