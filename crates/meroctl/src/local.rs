//! `meroctl local`: a development cluster on this machine and the loop around
//! it. `up` starts `merod local` in the background (the release's container
//! image, or with `--local` the `merod` on PATH or in `MEROD`) and saves it as the node
//! `local`; `dev` builds an app, uploads it, writes its frontend's
//! `.env.development.local`, runs the frontend's dev server and rebuilds on
//! every save; `test` runs the app's tests and scenarios on core's engine;
//! `compute run` runs one compute method alone, as a job node would.

use std::io::Write as _;
use std::net::{Ipv4Addr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant, SystemTime};

use calimero_identity::testing::SoftAuthenticator;
use clap::{Args, Subcommand};
use eyre::{bail, eyre, WrapErr};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::env::{write_private, Env, Home, SavedNode, Trust};

/// The node name `up` saves the cluster as.
pub const NODE: &str = "local";
/// The origin `merod local` trusts passkey ceremonies from, where `dev` runs the frontend.
const DEV_ORIGIN: &str = "http://localhost:5173";
const STATE_FILE: &str = "meroctl-local.json";
/// What a cluster was made with, kept across `down` and `up`: its node count
/// and Docker volume.
const CLUSTER_FILE: &str = "cluster.json";
/// The operator key file `merod local --job-nodes` writes in its state directory.
const OPERATOR_KEY_FILE: &str = "operator.key";
/// A new cluster's nodes.
const DEFAULT_NODES: u16 = 1;
/// The node count every cluster had before `cluster.json` recorded one.
const LEGACY_NODES: u16 = 3;
const READY_TIMEOUT: Duration = Duration::from_secs(180);

#[derive(Debug, Args)]
pub struct ClusterArgs {
    /// How many nodes: 1 for a new cluster (enough to build an app), else
    /// the count the cluster in `--dir` was made with. Core's own tests run 3.
    #[arg(long)]
    pub nodes: Option<u16>,
    /// Node i listens on base-port + i (localhost only).
    #[arg(long, default_value_t = 2500)]
    pub base_port: u16,
    /// Where the cluster keeps its state, kept across restarts (default:
    /// `{home}/meroctl/local`, the same from every directory).
    #[arg(long)]
    pub dir: Option<PathBuf>,
    /// Start from empty state.
    #[arg(long)]
    pub fresh: bool,
    /// Run `merod` from PATH (or `MEROD`) instead of the release's container
    /// image. Setting `MEROD` implies it.
    #[arg(long)]
    pub local: bool,
    /// The release's container image, the default: kept so older scripts
    /// still parse.
    #[arg(long, hide = true, conflicts_with = "local")]
    pub docker: bool,
    /// The image the node runs in (`merod local --bind 0.0.0.0`, its ports
    /// published on 127.0.0.1).
    #[arg(long, default_value_t = default_image())]
    pub image: String,
    /// The package registry the cluster installs from, so `meroctl package install
    /// PACKAGE@VERSION` works on it (default: the `--profile`'s; empty: none;
    /// `package install --path` still does).
    #[arg(long, env = "MEROD_REGISTRY_URL")]
    pub registry_url: Option<String>,
    /// Origins allowed to call the cluster from a browser (CORS) and to run
    /// passkey ceremonies; they replace the defaults
    /// (http://localhost:3000,http://localhost:5173; `local dev` serves on the
    /// second). Kept in `--dir`: left out, the cluster's own.
    #[arg(long, value_delimiter = ',', value_name = "URL,...")]
    pub origins: Vec<String>,
    /// The relying-party id passkeys are bound to (default `localhost`): every
    /// `--origins` host and `--apps-domain` equals it or is a subdomain of it.
    /// Kept in `--dir`.
    #[arg(long, value_name = "ID")]
    pub rp_id: Option<String>,
    /// The domain the cluster serves app frontends under, at
    /// `{label}.{domain}` (default `localhost`). Kept in `--dir`.
    #[arg(long, value_name = "DOMAIN")]
    pub apps_domain: Option<String>,
    /// Job nodes to start beside the nodes, so the cluster runs its apps' compute methods
    /// (default 0, or what the cluster in `--dir` was made with). A new cluster then gets an
    /// operator key, which `ops` commands against it use without `--operator-key-file`.
    /// Kept in `--dir`.
    #[arg(long, value_name = "N", value_parser = clap::value_parser!(u16).range(0..=8))]
    pub job_nodes: Option<u16>,
}

fn default_image() -> String {
    format!(
        "ghcr.io/calimero-network/merod:{}",
        env!("CALIMERO_RELEASE_VERSION")
    )
}

#[derive(Debug, Subcommand)]
pub enum LocalCmd {
    /// Start a development cluster in the background and save it as the node
    /// `local` (mock attestation, a development storage key: never for real data).
    Up(ClusterArgs),
    /// Stop the cluster `up` started; its state stays for the next `up`.
    Down {
        /// The cluster's state directory (default: the one `up` uses).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Whether the cluster runs, and its nodes.
    Status {
        /// The cluster's state directory (default: the one `up` uses).
        #[arg(long)]
        dir: Option<PathBuf>,
    },
    /// Develop an app on the cluster: start it if it is not running, build the
    /// app, upload it, write the frontend's `.env.development.local`, run the
    /// frontend on http://localhost:5173 and rebuild and upload on every save.
    Dev(DevArgs),
    /// The app's tests: `cargo test` of its crate, which runs every
    /// `scenarios/*.json` on core's engine (the apps template's harness).
    Test {
        /// The app (`<dir>/logic`) or its crate.
        #[arg(default_value = ".")]
        dir: PathBuf,
        /// Arguments after `--` go to `cargo test`.
        #[arg(last = true)]
        cargo_args: Vec<String>,
    },
    /// Compute without a cluster.
    #[command(subcommand)]
    Compute(ComputeCmd),
}

#[derive(Debug, Subcommand)]
pub enum ComputeCmd {
    /// Run one compute method of a compute component alone, with the engine,
    /// caps and determinism of a job node and plain files in place of sealed ones.
    #[cfg(feature = "compute")]
    Run(meroctl_compute::RunArgs),
    /// Not built in: this meroctl was built without the `compute` feature.
    #[cfg(not(feature = "compute"))]
    Run,
}

#[derive(Debug, Args)]
pub struct DevArgs {
    /// The app: a directory holding `logic/` (its crate) and `app/` (its
    /// frontend), as `meroctl app new` lays it out, or the crate itself.
    #[arg(value_name = "DIR", default_value = ".")]
    pub app: PathBuf,
    /// Do not run the frontend's dev server.
    #[arg(long)]
    pub no_frontend: bool,
    #[command(flatten)]
    pub cluster: ClusterArgs,
}

/// What `up` left for `down` and `status`.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct State {
    pid: Option<u32>,
    container: Option<String>,
    urls: Vec<String>,
    ops_token: String,
    log: PathBuf,
    /// The cluster's operator key (a 32-byte seed, hex), when it was made with job nodes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    operator_key_file: Option<PathBuf>,
}

/// What a cluster in a state directory was made with (`cluster.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Made {
    nodes: u16,
    /// Its Docker volume (and container); none for a cluster run with `--local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    volume: Option<String>,
    /// Its browser settings, given once and kept for the next `up`.
    #[serde(flatten)]
    web: Web,
    /// Its job nodes, given once and kept for the next `up`.
    #[serde(default, skip_serializing_if = "is_zero")]
    job_nodes: u16,
}

#[allow(
    clippy::trivially_copy_pass_by_ref,
    reason = "serde's skip_serializing_if passes a reference"
)]
const fn is_zero(n: &u16) -> bool {
    *n == 0
}

/// The job nodes `up` starts: `--job-nodes`, else what the cluster kept in `dir` was made with
/// (`--fresh` keeps nothing).
fn job_nodes(a: &ClusterArgs, dir: &Path) -> u16 {
    a.job_nodes.unwrap_or_else(|| {
        if a.fresh {
            0
        } else {
            made(dir, a.base_port).map_or(0, |m| m.job_nodes)
        }
    })
}

/// The browser settings `up` passes to `merod local`: `--origins`, `--rp-id`
/// and `--apps-domain`; one left unset is `merod local`'s default.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Web {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    origins: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    rp_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    apps_domain: Option<String>,
}

/// The browser settings `up` runs with: each flag given, else what the
/// cluster kept in `dir` was made with (`--fresh` keeps nothing).
fn web(a: &ClusterArgs, dir: &Path) -> Web {
    let kept = if a.fresh {
        Web::default()
    } else {
        made(dir, a.base_port).map(|m| m.web).unwrap_or_default()
    };
    Web {
        origins: if a.origins.is_empty() {
            kept.origins
        } else {
            a.origins.clone()
        },
        rp_id: a.rp_id.clone().or(kept.rp_id),
        apps_domain: a.apps_domain.clone().or(kept.apps_domain),
    }
}

/// The Docker volume and container of the cluster kept in `dir`: named after
/// the directory, so two state directories never share one. Before this they
/// were named after the port only, so a second `--dir` (or another home) on
/// the same port took over the first one's data.
fn volume_of(dir: &Path) -> String {
    let id = calimero_identity::sha256(dir.as_os_str().as_encoded_bytes());
    format!("meroctl-local-{}", hex::encode(&id[..6]))
}

/// How many nodes `merod local` keeps in `dir` (`node1`..`nodeN`, as
/// `calimero_node::local::existing_nodes` counts them; that crate is not a
/// dependency of the binary).
fn node_dirs(dir: &Path) -> u64 {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return 0;
    };
    let count = entries
        .filter_map(Result::ok)
        .filter(|e| e.path().is_dir())
        .filter(|e| {
            e.file_name()
                .to_str()
                .and_then(|n| n.strip_prefix("node"))
                .is_some_and(|i| !i.is_empty() && i.bytes().all(|b| b.is_ascii_digit()))
        })
        .count();
    u64::try_from(count).unwrap_or(u64::MAX)
}

/// What the cluster kept in `dir` was made with: `cluster.json`, else what an
/// earlier meroctl left (its `merod.log`: 3 nodes, a volume named after the
/// port, or a native cluster's node directories), else none (a new cluster).
fn made(dir: &Path, base_port: u16) -> Option<Made> {
    if let Some(m) = std::fs::read_to_string(dir.join(CLUSTER_FILE))
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
    {
        return Some(m);
    }
    let native = node_dirs(&dir.join("cluster"));
    if native > 0 {
        return Some(Made {
            nodes: u16::try_from(native).unwrap_or(u16::MAX),
            volume: None,
            web: Web::default(),
            job_nodes: 0,
        });
    }
    dir.join("merod.log").exists().then(|| Made {
        nodes: LEGACY_NODES,
        volume: Some(format!("meroctl-local-{base_port}")),
        web: Web::default(),
        job_nodes: 0,
    })
}

/// The node count and Docker volume `up` runs with: `--nodes` or the kept
/// cluster's count (a different count for a kept cluster is refused: it never
/// reaches a majority with fewer nodes), and the kept volume, else one named
/// after the directory. `--fresh` starts over, so nothing kept counts.
fn plan(a: &ClusterArgs, dir: &Path) -> eyre::Result<(u16, String)> {
    let kept = if a.fresh {
        None
    } else {
        made(dir, a.base_port)
    };
    let nodes = match (a.nodes, &kept) {
        (Some(0), _) => bail!("--nodes must be at least 1"),
        (Some(n), Some(k)) if n != k.nodes => bail!(
            "the cluster in {} has {} node{}: pass --nodes {}, or --fresh to start over with {n}",
            dir.display(),
            k.nodes,
            if k.nodes == 1 { "" } else { "s" },
            k.nodes
        ),
        (Some(n), _) => n,
        (None, Some(k)) => k.nodes,
        (None, None) => DEFAULT_NODES,
    };
    let volume = kept
        .and_then(|k| k.volume)
        .unwrap_or_else(|| volume_of(dir));
    Ok((nodes, volume))
}

/// A cluster this process started, stopped when it is dropped (`dev`).
pub struct Started {
    dir: PathBuf,
    child: Option<Child>,
}

impl Drop for Started {
    fn drop(&mut self) {
        if let Some(child) = &mut self.child {
            let _ = Command::new("kill")
                .args(["-INT", &child.id().to_string()])
                .stderr(Stdio::null())
                .status();
            let _ = child.wait();
        }
        let _ = stop(&self.dir);
    }
}

fn urls(nodes: u16, base_port: u16) -> Vec<String> {
    (1..=nodes)
        .map(|i| format!("http://localhost:{}/", base_port + i))
        .collect()
}

/// Whether a node of this cluster answers on its port; nodes listen on the loopback address.
fn listening(url: &str) -> bool {
    let Some(port) = url::Url::parse(url).ok().and_then(|u| u.port()) else {
        return false;
    };
    TcpStream::connect_timeout(
        &(Ipv4Addr::LOCALHOST, port).into(),
        Duration::from_millis(300),
    )
    .is_ok()
}

/// Where a cluster keeps its state when `--dir` names none: under the meroctl
/// home, so `up` in one directory and `down` in another find the same cluster.
fn default_dir(home: &Home) -> PathBuf {
    home.dir.join("meroctl").join("local")
}

/// The state directory `down` and `status` act on: `--dir`, else the default;
/// failing that, a cluster an older meroctl started in `./.merod-local`.
fn found_dir(home: &Home, dir: Option<PathBuf>) -> PathBuf {
    dir.unwrap_or_else(|| {
        let default = default_dir(home);
        let legacy = PathBuf::from(".merod-local");
        if read_state(&default).is_none() && read_state(&legacy).is_some() {
            legacy
        } else {
            default
        }
    })
}

fn read_state(dir: &Path) -> Option<State> {
    serde_json::from_str(&std::fs::read_to_string(dir.join(STATE_FILE)).ok()?).ok()
}

fn alive(state: &State) -> bool {
    state.urls.iter().all(|u| listening(u))
}

/// Start the cluster and wait until every node listens; with `own`, it is
/// stopped when the answer is dropped.
pub fn up(a: &ClusterArgs, home: &Home, own: bool) -> eyre::Result<(Value, Option<Started>)> {
    let state_dir = a.dir.clone().unwrap_or_else(|| default_dir(home));
    if let Some(state) = read_state(&state_dir).filter(alive) {
        if a.fresh {
            bail!(
                "a cluster is running from {}: `meroctl local down` first",
                state_dir.display()
            );
        }
        // The running cluster was started with its kept settings: other ones
        // would be silently ignored.
        let running = made(&state_dir, a.base_port)
            .map(|m| m.web)
            .unwrap_or_default();
        if web(a, &state_dir) != running {
            bail!(
                "a cluster is running from {} with other --origins, --rp-id or --apps-domain: \
                 `meroctl local down` first",
                state_dir.display()
            );
        }
        save_node(home, &state.urls[0])?;
        return Ok((describe(&state_dir, &state, true), None));
    }
    std::fs::create_dir_all(&state_dir)?;
    let dir = std::path::absolute(&state_dir)?;
    // A new cluster (`--fresh`, or none kept here) knows no account a saved
    // session names: forget those, or the next command answers `401
    // UNAUTHENTICATED` with a session the old cluster signed.
    let new_cluster = a.fresh || made(&dir, a.base_port).is_none();
    let (nodes, volume) = plan(a, &dir)?;
    let urls = urls(nodes, a.base_port);
    if let Some(busy) = urls.iter().find(|u| listening(u)) {
        bail!("{busy} is taken by another process: stop it, or pass --base-port");
    }
    let token = hex::encode(calimero_identity::random::<16>());
    let log = dir.join("merod.log");
    let web = web(a, &dir);
    let registry = home.registry_url(a.registry_url.as_deref());
    let mut local = merod_local_args(a, &registry, nodes, &token, &web);
    let job_nodes = job_nodes(a, &dir);
    if job_nodes > 0 {
        local.extend(["--job-nodes".into(), job_nodes.to_string()]);
    }
    // The release's image unless `--local` (or MEROD) asks for a `merod` binary:
    // only Docker is needed, on Linux and macOS alike.
    let docker = !a.local && std::env::var_os("MEROD").is_none();
    if docker {
        docker_ready()?;
    }
    // What this cluster is made with, written before anything that can leave a
    // `merod.log` behind: without it, the log of an `up` that failed to start
    // reads as a cluster an earlier meroctl made (3 nodes), and the next `up`
    // starts that instead. Kept across `down`, so the next `up` starts the same
    // cluster.
    let kept = Made {
        nodes,
        volume: docker.then_some(volume.clone()),
        web,
        job_nodes,
    };
    std::fs::write(dir.join(CLUSTER_FILE), serde_json::to_string_pretty(&kept)?)?;
    let out = std::fs::File::create(&log)?;
    let (pid, container, child) = if docker {
        // The image's merod writes as uid 10001 under /data, a named volume; it
        // listens on 0.0.0.0 inside the container and the ports are published on
        // loopback only, so this works on macOS and Linux alike.
        local.extend([
            "--dir".into(),
            "/data/cluster".into(),
            "--bind".into(),
            "0.0.0.0".into(),
        ]);
        let name = volume.clone();
        let _ = Command::new("docker")
            .args(["rm", "-f", &name])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        let first = a.base_port + 1;
        let last = a.base_port + nodes;
        let mut cmd = Command::new("docker");
        let _ = cmd
            .args(["run", "-d", "--name", &name, "-p"])
            .arg(format!("127.0.0.1:{first}-{last}:{first}-{last}"))
            // A named volume: the image's user (uid 10001) cannot write a
            // host directory owned by someone else.
            .arg("-v")
            .arg(format!("{name}:/data"))
            .arg(&a.image)
            .args(&local);
        let status = cmd
            .stdout(Stdio::null())
            .status()
            .wrap_err("running docker (is it installed and on PATH?)")?;
        if !status.success() {
            bail!("docker run {} failed ({status})", a.image);
        }
        // Follow the container's output into the log, as merod's own would be.
        let _ = Command::new("docker")
            .args(["logs", "-f", &name])
            .stdout(out.try_clone()?)
            .stderr(out)
            .spawn();
        (None, Some(name), None)
    } else {
        local.extend(["--dir".into(), dir.join("cluster").display().to_string()]);
        let merod = std::env::var_os("MEROD").unwrap_or_else(|| "merod".into());
        let child = Command::new(&merod)
            .args(&local)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out)
            .spawn()
            .wrap_err_with(|| {
                format!(
                    "starting {} (with --local, put merod on PATH or set MEROD; without it the node runs in Docker)",
                    merod.to_string_lossy()
                )
            })?;
        (Some(child.id()), None, Some(child))
    };
    let mut state = State {
        pid,
        container,
        urls: urls.clone(),
        ops_token: token,
        log: log.clone(),
        operator_key_file: None,
    };
    write_private(
        &dir.join(STATE_FILE),
        &serde_json::to_string_pretty(&state)?,
    )?;
    // Only a caller that owns the cluster (`dev`) stops it when done.
    let started = own.then(|| Started {
        dir: state_dir.clone(),
        child,
    });
    let deadline = Instant::now() + READY_TIMEOUT;
    // `merod local` prints its ops token once every node has started.
    let printed_ready = || std::fs::read_to_string(&log).is_ok_and(|t| t.contains("ops token"));
    while !(alive(&state) && printed_ready()) {
        if Instant::now() > deadline {
            bail!(
                "the cluster did not start in {READY_TIMEOUT:?}; its log: {}",
                log.display()
            );
        }
        if let Some(pid) = state.pid {
            if !Path::new(&format!("/proc/{pid}")).exists() && cfg!(target_os = "linux") {
                bail!(
                    "merod local exited; its log: {}\n{}",
                    log.display(),
                    tail(&log)
                );
            }
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    state.operator_key_file = operator_key_file(&dir, state.container.as_deref())?;
    write_private(
        &dir.join(STATE_FILE),
        &serde_json::to_string_pretty(&state)?,
    )?;
    if new_cluster {
        for url in &urls {
            home.save_session(url, None)?;
        }
    }
    save_node(home, &urls[0])?;
    let answer = describe(&state_dir, &state, true);
    Ok((answer, started))
}

fn tail(log: &Path) -> String {
    let text = std::fs::read_to_string(log).unwrap_or_default();
    let lines: Vec<_> = text.lines().collect();
    lines[lines.len().saturating_sub(20)..].join("\n")
}

/// Save the cluster as the node `local` (mock quotes trusted), the default when none is.
fn save_node(home: &Home, url: &str) -> eyre::Result<()> {
    let mut nodes = home.nodes();
    let _ = nodes.nodes.insert(
        NODE.to_owned(),
        SavedNode {
            url: url.to_owned(),
            allow_mock: true,
        },
    );
    if nodes.default.is_none() {
        nodes.default = Some(NODE.to_owned());
    }
    home.save_nodes(&nodes)
}

fn describe(dir: &Path, state: &State, running: bool) -> Value {
    json!({
        "running": running,
        "node": NODE,
        "urls": state.urls,
        "opsToken": state.ops_token,
        "operatorKeyFile": state.operator_key_file,
        "dir": dir,
        "log": state.log,
        "docker": state.container,
    })
}

/// The operator key file `merod local` wrote, once the cluster is up: in the state directory
/// for a binary (`cluster/operator.key`); for the image, copied out of its volume to
/// `operator.key` beside it, owner-only. None for a cluster made without one.
fn operator_key_file(dir: &Path, container: Option<&str>) -> eyre::Result<Option<PathBuf>> {
    let Some(name) = container else {
        let file = dir.join("cluster").join(OPERATOR_KEY_FILE);
        return Ok(file.exists().then_some(file));
    };
    let file = dir.join(OPERATOR_KEY_FILE);
    let copied = Command::new("docker")
        .args(["cp", &format!("{name}:/data/cluster/{OPERATOR_KEY_FILE}")])
        .arg(&file)
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .is_ok_and(|s| s.success());
    if !copied {
        return Ok(None);
    }
    calimero_utils_fs::restrict_existing_to_owner(&file)?;
    Ok(Some(file))
}

/// The operator key file of the cluster `local up` runs from the default state directory, if
/// `url` is one of its nodes: what `ops` commands use without `--operator-key-file`.
#[must_use]
pub fn operator_key_file_for(home: &Home, url: &str) -> Option<PathBuf> {
    let state = read_state(&default_dir(home))?;
    let same = |u: &String| u.trim_end_matches('/') == url.trim_end_matches('/');
    state
        .urls
        .iter()
        .any(same)
        .then_some(state.operator_key_file)
        .flatten()
        .filter(|f| f.exists())
}

/// Stop what `up` started from `dir`; nothing to stop is not an error.
pub fn stop(dir: &Path) -> eyre::Result<Value> {
    let Some(state) = read_state(dir) else {
        return Ok(json!({ "running": false }));
    };
    if let Some(pid) = state.pid {
        let _ = Command::new("kill")
            .args(["-INT", &pid.to_string()])
            .stderr(Stdio::null())
            .status();
    }
    if let Some(name) = &state.container {
        let _ = Command::new("docker")
            .args(["stop", name])
            .stdout(Stdio::null())
            .status();
        let _ = Command::new("docker")
            .args(["rm", name])
            .stdout(Stdio::null())
            .status();
    }
    let deadline = Instant::now() + Duration::from_secs(30);
    while state.urls.iter().any(|u| listening(u)) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(200));
    }
    std::fs::remove_file(dir.join(STATE_FILE))?;
    Ok(json!({ "running": false, "stopped": state.urls }))
}

pub async fn run(cmd: LocalCmd, home: Home) -> eyre::Result<Value> {
    match cmd {
        LocalCmd::Up(a) => Ok(up(&a, &home, false)?.0),
        LocalCmd::Down { dir } => stop(&found_dir(&home, dir)),
        LocalCmd::Status { dir } => {
            let dir = found_dir(&home, dir);
            Ok(match read_state(&dir) {
                Some(state) => {
                    let running = alive(&state);
                    describe(&dir, &state, running)
                }
                None => json!({ "running": false }),
            })
        }
        LocalCmd::Dev(a) => dev(a, home).await,
        LocalCmd::Test { dir, cargo_args } => {
            let krate = crate_dir(&dir);
            let status = Command::new("cargo")
                .arg("test")
                .arg("--manifest-path")
                .arg(krate.join("Cargo.toml"))
                .args(cargo_args)
                .status()
                .wrap_err("running cargo")?;
            if !status.success() {
                std::process::exit(status.code().unwrap_or(1));
            }
            Ok(Value::Null)
        }
        #[cfg(feature = "compute")]
        LocalCmd::Compute(ComputeCmd::Run(args)) => {
            let code = meroctl_compute::main_run(args);
            if code != std::process::ExitCode::SUCCESS {
                std::process::exit(1);
            }
            Ok(Value::Null)
        }
        #[cfg(not(feature = "compute"))]
        LocalCmd::Compute(ComputeCmd::Run) => {
            bail!("this meroctl was built without the `compute` feature")
        }
    }
}

/// The app's crate: `<dir>/logic` when there is one, else `dir`.
fn crate_dir(dir: &Path) -> PathBuf {
    let logic = dir.join("logic");
    if logic.join("Cargo.toml").is_file() {
        logic
    } else {
        dir.to_owned()
    }
}

/// The newest modification under the crate's sources and manifest.
fn sources_changed_at(krate: &Path) -> Option<SystemTime> {
    let mut newest = None;
    let mut stack = vec![krate.join("src"), krate.join("Cargo.toml")];
    while let Some(p) = stack.pop() {
        let Ok(meta) = std::fs::metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&p) {
                stack.extend(entries.flatten().map(|e| e.path()));
            }
        } else if let Ok(m) = meta.modified() {
            newest = newest.max(Some(m));
        }
    }
    newest
}

async fn dev(a: DevArgs, home: Home) -> eyre::Result<Value> {
    let krate = crate_dir(&a.app);
    if !krate.join("Cargo.toml").is_file() {
        bail!(
            "{} holds no crate (no Cargo.toml, nor logic/Cargo.toml)",
            a.app.display()
        );
    }
    let frontend =
        Some(a.app.join("app")).filter(|f| !a.no_frontend && f.join("package.json").is_file());

    let (cluster, _owned) = up(&a.cluster, &home, true)?;
    let url = cluster["urls"][0]
        .as_str()
        .ok_or_else(|| eyre!("no node"))?
        .to_owned();
    eprintln!(
        "• cluster: {} (log: {})",
        url,
        cluster["log"].as_str().unwrap_or_default()
    );

    // A deployer account of its own: a raw bundle is visible to every account
    // on a development cluster, so the person signing in to the frontend
    // creates their instance from it.
    let env = Env::connect(
        Home {
            dir: home.dir.clone(),
            profile: home.profile,
        },
        url.clone(),
        Trust {
            allow_mock: true,
            ..Trust::default()
        },
        None,
        None,
    )?;
    let mut passkey = SoftAuthenticator::new("localhost", DEV_ORIGIN);
    // A fresh cluster's system group may still be electing: retry a little.
    let mut tries = 0;
    loop {
        match env.client.sign_up(&mut passkey, "deployer").await {
            Ok(_) => break,
            Err(e) if tries < 15 => {
                tries += 1;
                eprintln!("• waiting for the cluster ({e})");
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            Err(e) => return Err(e.into()),
        }
    }

    // The build's output stays in the target dir, not beside the sources.
    let wasm = std::path::absolute(crate::make::target_dir(&krate).join(crate::make::APP_FILE))?;
    let nodes: Vec<String> = cluster["urls"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let target = Deploy {
        krate: krate.clone(),
        wasm,
        frontend: frontend.clone(),
        nodes,
    };
    let first = target.deploy(&env).await?;

    let mut vite = match &frontend {
        Some(f) => {
            eprintln!("• frontend: {DEV_ORIGIN}/ (Ctrl-C stops it and the cluster)");
            Some(
                tokio::process::Command::new("pnpm")
                    .arg("--dir")
                    .arg(f)
                    .args(["dev", "--port", "5173", "--strictPort"])
                    .kill_on_drop(true)
                    .spawn()
                    .wrap_err(
                        "running pnpm (install the frontend's dependencies first: pnpm install)",
                    )?,
            )
        }
        None => None,
    };

    let mut seen = sources_changed_at(&krate);
    let mut last = first;
    loop {
        tokio::select! {
            _ = tokio::signal::ctrl_c() => break,
            status = async { match &mut vite { Some(v) => v.wait().await, None => std::future::pending().await } } => {
                eprintln!("• the frontend's dev server exited ({})", status.map(|s| s.to_string()).unwrap_or_default());
                break;
            }
            () = tokio::time::sleep(Duration::from_millis(700)) => {
                let now = sources_changed_at(&krate);
                if now != seen {
                    seen = now;
                    match target.deploy(&env).await {
                        Ok(b) => last = b,
                        Err(e) => eprintln!("• build or upload failed: {e:#}"),
                    }
                }
            }
        }
    }
    if let Some(v) = &mut vite {
        let _ = v.kill().await;
    }
    Ok(json!({ "bundle": last }))
}

/// What `dev` builds, where it uploads it, and the frontend it points at it.
struct Deploy {
    krate: PathBuf,
    wasm: PathBuf,
    frontend: Option<PathBuf>,
    nodes: Vec<String>,
}

impl Deploy {
    /// Build, upload as a raw bundle, and write the frontend's
    /// `.env.development.local` (Vite restarts on it); answers the bundle hash.
    async fn deploy(&self, env: &Env) -> eyre::Result<String> {
        eprintln!("• building {}", self.krate.display());
        let (k, w) = (self.krate.clone(), self.wasm.clone());
        tokio::task::spawn_blocking(move || -> eyre::Result<()> {
            let built = calimero_app_build::build_components(&k, &crate::make::target_dir(&k))?;
            Ok(std::fs::write(&w, built.app.component)?)
        })
        .await??;
        let answer = crate::app::install_file(env, &self.wasm, None).await?;
        let bundle = answer["bundle"].as_str().unwrap_or_default().to_owned();
        eprintln!("• uploaded bundle {bundle}");
        if let Some(f) = &self.frontend {
            let path = f.join(".env.development.local");
            let mut file = std::fs::File::create(&path)?;
            writeln!(
                file,
                "# Written by `meroctl local dev`; regenerated on every upload.\nVITE_CALIMERO_TARGET=local\nVITE_CALIMERO_NODES={}\nVITE_CALIMERO_BUNDLE={bundle}",
                self.nodes.join(",")
            )?;
            eprintln!("• wrote {}", path.display());
        }
        Ok(bundle)
    }
}

/// `merod local`'s arguments for `up`, before where it keeps its state and
/// what it binds (those differ between the image and a binary).
fn merod_local_args(
    a: &ClusterArgs,
    registry: &str,
    nodes: u16,
    token: &str,
    web: &Web,
) -> Vec<String> {
    let mut local = vec![
        "local".to_owned(),
        "--nodes".into(),
        nodes.to_string(),
        "--base-port".into(),
        a.base_port.to_string(),
        "--ops-token".into(),
        token.to_owned(),
    ];
    if a.fresh {
        local.push("--fresh".into());
    }
    if !registry.is_empty() {
        local.extend(["--registry-url".into(), registry.to_owned()]);
    }
    if !web.origins.is_empty() {
        local.extend(["--origins".into(), web.origins.join(",")]);
    }
    if let Some(rp_id) = &web.rp_id {
        local.extend(["--rp-id".into(), rp_id.clone()]);
    }
    if let Some(domain) = &web.apps_domain {
        local.extend(["--apps-domain".into(), domain.clone()]);
    }
    local
}

/// Docker, which runs the node by default: installed, and its daemon up.
fn docker_ready() -> eyre::Result<()> {
    let out = Command::new("docker")
        .args(["info", "--format", "{{.ServerVersion}}"])
        .stdin(Stdio::null())
        .output();
    match out {
        Err(_) => bail!(
            "the development cluster runs in Docker, which is not installed \
             (https://docs.docker.com/get-docker/); or pass --local to run merod from PATH"
        ),
        Ok(o) if !o.status.success() => bail!(
            "Docker is installed but not running: start Docker Desktop or the docker \
             service; or pass --local to run merod from PATH\n{}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Ok(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::endpoints::{EndpointProfile, PRODUCTION, STAGING};

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        cluster: ClusterArgs,
    }

    fn args(argv: &[&str]) -> Vec<String> {
        args_for(EndpointProfile::Production, argv)
    }

    fn args_for(profile: EndpointProfile, argv: &[&str]) -> Vec<String> {
        let cli = Cli::try_parse_from(std::iter::once("up").chain(argv.iter().copied())).unwrap();
        let cluster = cli.cluster;
        let home = Home {
            dir: PathBuf::from("/nonexistent"),
            profile,
        };
        let registry = home.registry_url(cluster.registry_url.as_deref());
        merod_local_args(
            &cluster,
            &registry,
            1,
            "t",
            &web(&cluster, Path::new("/nonexistent")),
        )
    }

    fn cluster(argv: &[&str]) -> ClusterArgs {
        Cli::try_parse_from(std::iter::once("up").chain(argv.iter().copied()))
            .unwrap()
            .cluster
    }

    fn kept(dir: &Path, nodes: u16, volume: Option<&str>) {
        std::fs::create_dir_all(dir).unwrap();
        let made = Made {
            nodes,
            volume: volume.map(str::to_owned),
            web: Web::default(),
            job_nodes: 0,
        };
        std::fs::write(
            dir.join(CLUSTER_FILE),
            serde_json::to_string(&made).unwrap(),
        )
        .unwrap();
    }

    // Two state directories on the same port shared the Docker volume
    // `meroctl-local-2500`: a second home's `local up` ran on the first one's
    // data, and its own sign-up found bundles it never uploaded ("unknown bundle").
    #[test]
    fn each_state_directory_gets_a_volume_of_its_own() {
        let tmp = tempfile::tempdir().unwrap();
        let (one, two) = (tmp.path().join("a"), tmp.path().join("b"));
        let (_, va) = plan(&cluster(&[]), &one).unwrap();
        let (_, vb) = plan(&cluster(&[]), &two).unwrap();
        assert_ne!(va, vb);
        assert_ne!(va, "meroctl-local-2500");
        assert_eq!(
            plan(&cluster(&[]), &one).unwrap().1,
            va,
            "the same directory, the same volume"
        );
    }

    #[test]
    fn a_new_cluster_has_one_node_unless_told() {
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(plan(&cluster(&[]), tmp.path()).unwrap().0, 1);
        assert_eq!(plan(&cluster(&["--nodes", "3"]), tmp.path()).unwrap().0, 3);
        assert!(plan(&cluster(&["--nodes", "0"]), tmp.path()).is_err());
    }

    // A kept cluster restarted with fewer nodes never reaches a majority: it
    // hangs until `merod local` gives up ("did not form within 20 s").
    #[test]
    fn a_kept_cluster_starts_with_its_own_node_count() {
        let tmp = tempfile::tempdir().unwrap();
        kept(tmp.path(), 3, Some("meroctl-local-abc"));
        assert_eq!(
            plan(&cluster(&[]), tmp.path()).unwrap(),
            (3, "meroctl-local-abc".to_owned())
        );
        let err = plan(&cluster(&["--nodes", "1"]), tmp.path())
            .unwrap_err()
            .to_string();
        assert!(
            err.contains("has 3 nodes") && err.contains("--nodes 3") && err.contains("--fresh"),
            "{err}"
        );
        assert_eq!(
            plan(&cluster(&["--nodes", "1", "--fresh"]), tmp.path()).unwrap(),
            (1, volume_of(tmp.path())),
            "--fresh starts over in a volume of the directory's own"
        );
    }

    // A cluster an earlier meroctl made has no `cluster.json`: 3 nodes, in the
    // volume named after its port (Docker) or its node directories (`--local`).
    #[test]
    fn a_cluster_from_before_keeps_its_nodes_and_volume() {
        let tmp = tempfile::tempdir().unwrap();
        let docker = tmp.path().join("docker");
        std::fs::create_dir_all(&docker).unwrap();
        std::fs::write(docker.join("merod.log"), "").unwrap();
        assert_eq!(
            plan(&cluster(&["--base-port", "2600"]), &docker).unwrap(),
            (3, "meroctl-local-2600".to_owned())
        );
        let native = tmp.path().join("native");
        for i in 1..=2 {
            std::fs::create_dir_all(native.join("cluster").join(format!("node{i}"))).unwrap();
        }
        assert_eq!(plan(&cluster(&[]), &native).unwrap().0, 2);
    }

    // A page on http://localhost:8080 could not call a `local up` cluster:
    // `up` had no `--origins` (nor `--rp-id`, `--apps-domain`) to pass to
    // `merod local`, which answered CORS for its defaults only.
    #[test]
    fn up_passes_the_origins_rp_id_and_apps_domain_to_merod_local() {
        let set = args(&[
            "--origins",
            "http://localhost:8080,http://localhost:5173",
            "--rp-id",
            "localhost",
            "--apps-domain",
            "apps.localhost",
        ]);
        for pair in [
            ["--origins", "http://localhost:8080,http://localhost:5173"],
            ["--rp-id", "localhost"],
            ["--apps-domain", "apps.localhost"],
        ] {
            assert!(set.windows(2).any(|w| w == pair), "{pair:?} in {set:?}");
        }
        let default = args(&[]);
        for flag in ["--origins", "--rp-id", "--apps-domain"] {
            assert!(
                !default.iter().any(|a| a == flag),
                "left out, {flag} is merod local's default: {default:?}"
            );
        }
    }

    // `down` then `up` restarts the cluster with the browser settings it was
    // made with; a flag given again replaces its own, `--fresh` forgets them.
    #[test]
    fn the_origins_are_kept_across_restarts() {
        let tmp = tempfile::tempdir().unwrap();
        let first = web(
            &cluster(&["--origins", "http://localhost:8080", "--rp-id", "localhost"]),
            tmp.path(),
        );
        std::fs::write(
            tmp.path().join(CLUSTER_FILE),
            serde_json::to_string(&Made {
                nodes: 1,
                volume: None,
                web: first.clone(),
                job_nodes: 0,
            })
            .unwrap(),
        )
        .unwrap();
        assert_eq!(web(&cluster(&[]), tmp.path()), first);
        let changed = web(
            &cluster(&["--origins", "http://localhost:9000"]),
            tmp.path(),
        );
        assert_eq!(changed.origins, ["http://localhost:9000"]);
        assert_eq!(changed.rp_id.as_deref(), Some("localhost"));
        assert_eq!(web(&cluster(&["--fresh"]), tmp.path()), Web::default());
        // A `cluster.json` written before these settings reads as none.
        std::fs::write(tmp.path().join(CLUSTER_FILE), r#"{"nodes":3,"volume":"v"}"#).unwrap();
        assert_eq!(web(&cluster(&[]), tmp.path()), Web::default());
    }

    // `meroctl package install PACKAGE@VERSION` on a fresh `local up` answered
    // `400 NO_REGISTRY`: the cluster was started without a registry.
    #[test]
    fn the_cluster_installs_from_the_public_registry_unless_told_otherwise() {
        let default = args(&[]);
        let at = default.iter().position(|a| a == "--registry-url").unwrap();
        assert_eq!(default[at + 1], PRODUCTION.registry);
        let other = args(&["--registry-url", "http://127.0.0.1:8080"]);
        assert!(other
            .windows(2)
            .any(|w| w == ["--registry-url", "http://127.0.0.1:8080"]));
        assert!(!args(&["--registry-url", ""]).contains(&"--registry-url".to_owned()));
    }

    /// `--profile staging local up`: the cluster installs from staging's
    /// registry, unless `--registry-url` names another.
    #[test]
    fn a_staging_cluster_installs_from_the_staging_registry() {
        let staging = args_for(EndpointProfile::Staging, &[]);
        assert!(staging
            .windows(2)
            .any(|w| w == ["--registry-url", STAGING.registry]));
        let other = args_for(
            EndpointProfile::Staging,
            &["--registry-url", "http://127.0.0.1:8080"],
        );
        assert!(other
            .windows(2)
            .any(|w| w == ["--registry-url", "http://127.0.0.1:8080"]));
    }
}
