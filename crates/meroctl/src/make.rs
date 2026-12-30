//! `meroctl app` without a node: start a project, build it, generate its
//! clients, pin and vendor the apps it uses (`uses`, in `make/uses.rs`), compare its ABI, make a signing key (`signer`), pack and sign an `.mpk`,
//! inspect one, and publish it to a registry. Each calls the library the
//! tool it replaced was built on (`calimero-app-build`, `calimero-app-abi`,
//! `meroctl-sign`, `calimero-bundle`), so the formats are the node's own.

use std::collections::BTreeSet;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use calimero_app_build::abi_tools::{self, DiffOutcome};
use calimero_bundle::{
    check_frontend_html, extract_bundle_manifest, format_bundle_hash, is_outbound_url, mime_type,
    BundleArtifact, BundleFrontend, VerifiedBundle, FRONTEND_ROOT,
};
use clap::{Args, Subcommand, ValueEnum};
use eyre::{bail, eyre, WrapErr};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};

use crate::env::Home;

mod connectors;
pub mod uses;

/// The default component file names, as `mero-app-build` wrote them.
pub const APP_FILE: &str = "app.component.wasm";

/// Where an app's crate builds: `CARGO_TARGET_DIR` when set (as cargo does),
/// else `<dir>/target`.
pub fn target_dir(dir: &Path) -> PathBuf {
    std::env::var_os("CARGO_TARGET_DIR")
        .filter(|v| !v.is_empty())
        .map_or_else(|| dir.join("target"), PathBuf::from)
}
const COMPUTE_FILE: &str = "compute.component.wasm";
const WASM_MAGIC: &[u8] = b"\0asm\x0d\0\x01\0"; // a component; a core module is an SDK 0.12 app
const DEFAULT_MIN_RUNTIME: &str = "0.1.0";
/// The longest service name `pack` writes: the name `instance create --service`
/// takes, and a file name in the archive.
const MAX_SERVICE_NAME: usize = 64;

#[derive(Debug, Args)]
pub struct NewArgs {
    /// The directory to create (it must not exist, or be empty).
    pub dir: PathBuf,
    /// The app under `apps/` to start from.
    #[arg(long, default_value = "kv-store")]
    pub template: String,
    /// The branch or tag of the apps repository.
    #[arg(long = "ref", default_value = "main")]
    pub git_ref: String,
    /// The apps repository to clone.
    #[arg(long, default_value = crate::dev::APPS_REPO, hide = true)]
    pub repo: String,
    /// Skip `git init` in the new project.
    #[arg(long)]
    pub no_git: bool,
}

#[derive(Debug, Args)]
pub struct BuildArgs {
    /// The app's crate (the directory holding its Cargo.toml).
    #[arg(default_value = ".")]
    pub dir: PathBuf,
    /// The app component (default: `<dir>/app.component.wasm`).
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// The compute component, when the app has compute methods (default:
    /// `compute.component.wasm` beside `--out`).
    #[arg(long)]
    pub compute_out: Option<PathBuf>,
    /// Cargo's target directory (default: `CARGO_TARGET_DIR`, else `<dir>/target`).
    #[arg(long)]
    pub target_dir: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
pub enum AbiCmd {
    /// An ABI as JSON, read from a component, an `.mpk`, a `manifest.json` or ABI JSON.
    Show {
        file: PathBuf,
        /// The service of a multi-service bundle.
        #[arg(long)]
        service: Option<String>,
    },
    /// What changed between two releases (each a component, `.mpk` or ABI JSON); exits 1
    /// when a change breaks existing callers. `-- --help` prints its flags.
    #[command(disable_help_flag = true)]
    Diff {
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        args: Vec<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum SignerCmd {
    /// A new Ed25519 signing key, written owner-only (`meroctl-sign`'s `generate_key`).
    New {
        /// The key file to write.
        output: PathBuf,
        /// Replace an existing key file (the old key becomes unrecoverable).
        #[arg(long)]
        force: bool,
    },
    /// The `did:key` signer id of a key file: a package's identity is package + signer.
    Id { key: PathBuf },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Upgrades {
    Owner,
    Publisher,
}

/// Whether the package's instances take guests (`guests` in the manifest).
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Guests {
    /// An instance's listed accounts reach it without joining its organization.
    Allowed,
    /// Only its organization's members reach it (the default).
    Forbidden,
}

/// Where the package's instances go (`instanceOrg` in the manifest).
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum InstanceOrg {
    /// Each instance gets an organization of its own, made with it.
    Standalone,
    /// Each instance goes into an organization its creator is in.
    Org,
    /// The organization named, the creator's only one, else a new one (the default).
    Either,
}

#[derive(Clone, Debug, Args)]
pub struct PackArgs {
    /// The app's crate: reads `[package.metadata.calimero]` (`package`,
    /// `min-runtime-version`, `frontend-dir`, `services`) and the crate's
    /// `version` (in a virtual workspace, `[workspace.metadata.calimero]` and
    /// `[workspace.package]`), and builds the components unless `--wasm` /
    /// `--compute` name them.
    pub dir: Option<PathBuf>,
    /// The app component (omit, with no DIR, for a compute-only package).
    #[arg(long)]
    pub wasm: Option<PathBuf>,
    /// A service of a multi-service package, `NAME=PATH` (repeatable): PATH is
    /// the service's crate directory, which is built, or its component. The
    /// manifest then declares `services` instead of `wasm`; replaces DIR's
    /// `services`.
    #[arg(long = "service", value_name = "NAME=PATH", value_parser = named_path)]
    pub services: Vec<(String, PathBuf)>,
    /// The compute component of a service given as a component, `NAME=PATH`
    /// (a crate directory builds its own).
    #[arg(long = "service-compute", value_name = "NAME=PATH", value_parser = named_path)]
    pub service_compute: Vec<(String, PathBuf)>,
    /// The compute component of the same build, packed as `compute.wasm`.
    #[arg(long)]
    pub compute: Option<PathBuf>,
    /// A recipe YAML file to ship as `recipes/<name>.yaml` (repeatable): signed with the
    /// package and listed by the node, never compiled at install.
    #[arg(long = "recipe")]
    pub recipes: Vec<PathBuf>,
    /// A static web build directory, shipped as `frontend/` and checked with the node's rules.
    #[arg(long)]
    pub frontend: Option<PathBuf>,
    /// The page under `--frontend` served at `/`.
    #[arg(long, default_value = "index.html")]
    pub frontend_entry: String,
    /// Leave out the frontend DIR's metadata names.
    #[arg(long, conflicts_with = "frontend")]
    pub no_frontend: bool,
    /// An `https://` URL prefix the app's runs may send requests under (repeatable).
    #[arg(long = "outbound")]
    pub outbound: Vec<String>,
    /// Who upgrades the package's instances (absent: the owner).
    #[arg(long, value_enum)]
    pub upgrades: Option<Upgrades>,
    /// Which organization an instance is created in (absent: `either`; DIR's
    /// `instance-org` otherwise).
    #[arg(long, value_enum)]
    pub instance_org: Option<InstanceOrg>,
    /// Whether an instance takes guests (absent: `forbidden`; DIR's `guests` otherwise).
    #[arg(long, value_enum)]
    pub guests: Option<Guests>,
    /// The package id, e.g. `com.example.kv-store` (default: DIR's metadata).
    #[arg(long)]
    pub package: Option<String>,
    /// The app's display name, `metadata.name` (default: DIR's `name`). A
    /// registry needs it, with a description, icon and category, to list a new
    /// package.
    #[arg(long)]
    pub name: Option<String>,
    /// A one-line description (default: DIR's `description`).
    #[arg(long)]
    pub description: Option<String>,
    /// A PNG icon, shipped as a data URI (default: DIR's `icon`, relative to DIR).
    #[arg(long)]
    pub icon: Option<PathBuf>,
    /// The storefront category, from the registry's list (default: DIR's `category`).
    #[arg(long)]
    pub category: Option<String>,
    /// The release's version (default: DIR's crate version).
    #[arg(long)]
    pub app_version: Option<String>,
    /// The oldest node release that runs it (default: DIR's metadata, else 0.1.0).
    #[arg(long)]
    pub min_runtime_version: Option<String>,
    /// The `.mpk` to write (default: `<DIR>/dist/<package>-<version>.mpk`, else in `.`).
    #[arg(long)]
    pub out: Option<PathBuf>,
    /// Sign with this key file (`meroctl app signer new`); without it, the
    /// development key, which a public registry refuses.
    #[arg(long)]
    pub key: Option<PathBuf>,
    /// The last release (`.mpk`, `.wasm` or ABI JSON): warn about changes that
    /// break callers, refuse a state change without a state version bump.
    #[arg(long)]
    pub previous: Option<PathBuf>,
}

/// A `--service`-style value: `NAME=PATH`.
fn named_path(value: &str) -> Result<(String, PathBuf), String> {
    match value.split_once('=') {
        Some((name, path)) if !path.is_empty() => Ok((name.to_owned(), PathBuf::from(path))),
        _ => Err("expected NAME=PATH, e.g. room=crates/room".to_owned()),
    }
}

#[derive(Debug, Args)]
pub struct SignArgs {
    /// The manifest.json to sign in place.
    pub manifest: PathBuf,
    /// The key file; without it `--dev` must be given.
    #[arg(long, short, conflicts_with = "dev")]
    pub key: Option<PathBuf>,
    /// The well-known development key (a public registry refuses it).
    #[arg(long)]
    pub dev: bool,
    /// The last release: report ABI changes first, as `pack --previous` does.
    #[arg(long)]
    pub previous: Option<PathBuf>,
}

#[derive(Debug, Args)]
pub struct PublishArgs {
    /// The signed `.mpk`.
    pub mpk: PathBuf,
    /// The registry (default: the `--profile`'s).
    #[arg(long, env = "CALIMERO_REGISTRY_URL")]
    pub registry: Option<String>,
    /// The registry API key (the registry's Organizations page, CLI Access),
    /// or with `--org` the Cloud organization's `ck_live_` key.
    #[arg(long, env = "CALIMERO_REGISTRY_API_KEY", hide_env_values = true)]
    pub api_key: Option<String>,
    /// Publish as a Calimero Cloud organization: the org key is traded at the
    /// Cloud for a short publish token first.
    #[arg(long)]
    pub org: Option<String>,
    /// The Cloud's manager API, for `--org` (default: the `--profile`'s).
    #[arg(long, env = "CALIMERO_CLOUD_URL")]
    pub cloud: Option<String>,
    /// List a new package publicly. Without it the registry decides: a new
    /// package published with `--org` (a Cloud organization) is private, one
    /// published with a registry account's API key is public. A publish never
    /// changes an existing package's visibility.
    #[arg(long)]
    pub public: bool,
}

#[derive(Debug, Args)]
pub struct ReleaseArgs {
    /// The release's version (semver): newer than every release of the
    /// package the cluster has installed.
    #[arg(long, conflicts_with = "app_version")]
    pub version: String,
    /// What `pack` takes (DIR defaults to `.`).
    #[command(flatten)]
    pub pack: PackArgs,
    /// Also push the `.mpk` to the app registry first (`app publish`).
    #[arg(long)]
    pub publish: bool,
    /// The registry, with `--publish` (default: the `--profile`'s).
    #[arg(long, env = "CALIMERO_REGISTRY_URL")]
    pub registry: Option<String>,
    /// The registry API key, or with `--org` the Cloud organization's
    /// `ck_live_` key (`app publish --api-key`).
    #[arg(long, env = "CALIMERO_REGISTRY_API_KEY", hide_env_values = true)]
    pub registry_api_key: Option<String>,
    /// Publish as a Calimero Cloud organization (`app publish --org`).
    #[arg(long, requires = "publish")]
    pub org: Option<String>,
    /// The Cloud's manager API, for `--org` (default: the `--profile`'s).
    #[arg(long, env = "CALIMERO_CLOUD_URL")]
    pub cloud: Option<String>,
    /// List the package publicly (`app publish --public`).
    #[arg(long, requires = "publish")]
    pub public: bool,
    /// The cluster organization it is installed for (`package install --org`; default: your
    /// only one).
    #[arg(long)]
    pub install_org: Option<String>,
}

impl ReleaseArgs {
    /// `pack`'s arguments for this release: its version, and DIR `.` when
    /// nothing else names the components.
    pub fn pack_args(&self) -> PackArgs {
        let mut pack = self.pack.clone();
        pack.app_version = Some(self.version.clone());
        let named = pack.dir.is_some()
            || pack.wasm.is_some()
            || pack.compute.is_some()
            || !pack.services.is_empty();
        if !named {
            pack.dir = Some(PathBuf::from("."));
        }
        pack
    }

    /// The package the release is of, read as `pack` reads it (no build).
    pub fn package(&self) -> eyre::Result<String> {
        let pack = self.pack_args();
        let meta = pack
            .dir
            .as_deref()
            .map(crate_meta)
            .transpose()?
            .unwrap_or_default();
        package_of(&pack, &meta)
    }

    /// `app publish`'s arguments for the `.mpk` `pack` wrote.
    pub fn publish_args(&self, mpk: PathBuf) -> PublishArgs {
        PublishArgs {
            mpk,
            registry: self.registry.clone(),
            api_key: self.registry_api_key.clone(),
            org: self.org.clone(),
            cloud: self.cloud.clone(),
            public: self.public,
        }
    }
}

/// Refuse a release `version` that is not semver, or not newer than every
/// one of `installed` (the package's releases on the cluster).
pub fn check_newer<'v>(
    package: &str,
    version: &str,
    installed: impl IntoIterator<Item = &'v str>,
) -> eyre::Result<()> {
    let new = semver::Version::parse(version)
        .map_err(|e| eyre!("--version {version}: not a semver version ({e}), e.g. 1.4.0"))?;
    let newest = installed
        .into_iter()
        .filter_map(|v| semver::Version::parse(v).ok())
        .max();
    if let Some(newest) = newest.filter(|n| *n >= new) {
        bail!("{package}@{version} is not newer than {newest}, the newest release the cluster has installed");
    }
    Ok(())
}

/// `app new`, as `dev new` always did.
pub fn new(a: &NewArgs) -> eyre::Result<Value> {
    crate::dev::new(&a.dir, &a.template, &a.git_ref, &a.repo, !a.no_git)
}

/// `app build`: the app component (and the compute component when there is one).
pub fn build(a: &BuildArgs) -> eyre::Result<Value> {
    let out = a.out.clone().unwrap_or_else(|| a.dir.join(APP_FILE));
    let target = a.target_dir.clone().unwrap_or_else(|| target_dir(&a.dir));
    let built = calimero_app_build::build_components(&a.dir, &target)?;
    write_file(&out, &built.app.component)?;
    let mut answer = json!({ "app": out });
    match (&built.compute, &a.compute_out) {
        (Some(compute), path) => {
            let path = path
                .clone()
                .unwrap_or_else(|| out.with_file_name(COMPUTE_FILE));
            write_file(&path, &compute.component)?;
            answer["compute"] = json!(path);
        }
        (None, Some(_)) => bail!("{} has no compute methods", a.dir.display()),
        (None, None) => {}
    }
    Ok(answer)
}

/// `app codegen`: `abi_tools::codegen`, which prints what it wrote.
pub fn codegen(args: &[String]) -> eyre::Result<Value> {
    abi_tools::codegen(args.iter().cloned())?;
    Ok(Value::Null)
}

pub fn abi(cmd: &AbiCmd) -> eyre::Result<Value> {
    match cmd {
        AbiCmd::Show { file, service } => {
            Ok(calimero_app_abi::load::load_one(file, service.as_deref())?.json)
        }
        AbiCmd::Diff { args } => match abi_tools::abi_diff(args.iter().cloned())? {
            DiffOutcome::Compatible => Ok(Value::Null),
            DiffOutcome::Breaking => {
                std::io::stdout().flush()?;
                std::process::exit(1)
            }
        },
    }
}

pub fn signer(cmd: &SignerCmd) -> eyre::Result<Value> {
    match cmd {
        SignerCmd::New { output, force } => {
            meroctl_sign::generate_key(output, *force)?;
            Ok(Value::Null)
        }
        SignerCmd::Id { key } => {
            meroctl_sign::derive_signer_id(key)?;
            Ok(Value::Null)
        }
    }
}

fn signing_key(key: Option<&Path>) -> eyre::Result<ed25519_dalek::SigningKey> {
    match key {
        Some(k) => meroctl_sign::load_signing_key(k),
        None => Ok(meroctl_sign::dev_signing_key()),
    }
}

fn report_abi(manifest: &Path, previous: &Path) -> eyre::Result<()> {
    let check = meroctl_sign::check_abi(manifest, previous)?;
    eprintln!("ABI changes since {}:", previous.display());
    eprint!("{}", check.report);
    if check.breaking {
        eprintln!(
            "\u{26a0}  This release breaks existing callers of the app (see `breaking` above)."
        );
    }
    Ok(())
}

pub fn sign(a: &SignArgs) -> eyre::Result<Value> {
    if a.key.is_none() && !a.dev {
        bail!("give --key <file>, or --dev for the development key");
    }
    if let Some(previous) = &a.previous {
        report_abi(&a.manifest, previous)?;
    }
    meroctl_sign::sign_manifest(&a.manifest, &signing_key(a.key.as_deref())?)?;
    Ok(json!({ "signed": a.manifest }))
}

/// `app inspect`: open a bundle as a node does (signature, every artifact's
/// hash) and print its manifest and signer.
pub fn inspect(mpk: &Path) -> eyre::Result<Value> {
    let data: Arc<[u8]> = std::fs::read(mpk)
        .wrap_err_with(|| format!("reading {}", mpk.display()))?
        .into();
    let release = semver::Version::parse(env!("CALIMERO_RELEASE_VERSION"))
        .unwrap_or_else(|_| semver::Version::new(u64::MAX, 0, 0));
    let bundle = VerifiedBundle::open(data, &release)?;
    let _ = bundle.contents()?;
    Ok(json!({
        "verified": true,
        "signerId": bundle.signer_id(),
        "bundleHash": format_bundle_hash(&bundle.manifest_hash()),
        "manifest": bundle.manifest(),
    }))
}

/// A file as it goes into the archive: its path there and its bytes.
type ArchiveFile = (String, Vec<u8>);

/// What a crate's Cargo.toml says about its package: `[package] version` and
/// `[package.metadata.calimero]`.
#[derive(Default)]
struct CrateMeta {
    version: Option<String>,
    package: Option<String>,
    min_runtime: Option<String>,
    frontend_dir: Option<PathBuf>,
    /// `services = [{ name, path }]`, each path relative to the crate.
    services: Vec<(String, PathBuf)>,
    /// `[package.metadata.calimero]` as written, for the display metadata,
    /// links and the rest `pack` copies into the manifest (`manifest_extras`).
    table: toml::Table,
    /// Where `calimero-sdk` comes from (`[dependencies]`, a git source and its
    /// tag), written into the manifest's `buildInfo` as `mero-component` did.
    sdk: Option<(String, Option<String>)>,
    dir: PathBuf,
}

/// `DIR/Cargo.toml`'s package and `[package.metadata.calimero]`; in a virtual
/// workspace (no `[package]`, as a multi-service app's `logic/` is), its
/// `[workspace.package]` and `[workspace.metadata.calimero]` instead.
fn crate_meta(dir: &Path) -> eyre::Result<CrateMeta> {
    let path = dir.join("Cargo.toml");
    let text =
        std::fs::read_to_string(&path).wrap_err_with(|| format!("reading {}", path.display()))?;
    let doc: toml::Table = text
        .parse()
        .wrap_err_with(|| format!("parsing {}", path.display()))?;
    let workspace = doc.get("workspace").and_then(toml::Value::as_table);
    let (package, meta, deps) = match doc.get("package").and_then(toml::Value::as_table) {
        Some(p) => (Some(p), p.get("metadata"), doc.get("dependencies")),
        None => (
            workspace
                .and_then(|w| w.get("package"))
                .and_then(toml::Value::as_table),
            workspace.and_then(|w| w.get("metadata")),
            workspace.and_then(|w| w.get("dependencies")),
        ),
    };
    let meta = meta
        .and_then(|m| m.get("calimero"))
        .and_then(toml::Value::as_table);
    let text_of = |t: Option<&toml::Table>, k: &str| {
        t.and_then(|t| t.get(k))
            .and_then(toml::Value::as_str)
            .map(str::to_owned)
    };
    // A component app takes `calimero-sdk` from core's git; one inherited from
    // a workspace (`workspace = true`) names no source here.
    let sdk = deps
        .and_then(|d| d.get("calimero-sdk"))
        .and_then(toml::Value::as_table)
        .and_then(|d| {
            let git = d.get("git")?.as_str()?.to_owned();
            Some((git, text_of(Some(d), "tag")))
        });
    let services = match meta.and_then(|m| m.get("services")) {
        None => Vec::new(),
        Some(list) => {
            let bad = || {
                eyre!(
                    "{}: services is a list of {{ name = \"..\", path = \"..\" }}",
                    path.display()
                )
            };
            let mut services = Vec::new();
            for s in list.as_array().ok_or_else(bad)? {
                let s = s.as_table().ok_or_else(bad)?;
                if s.keys().any(|k| k != "name" && k != "path") {
                    return Err(bad());
                }
                let (Some(name), Some(rel)) = (text_of(Some(s), "name"), text_of(Some(s), "path"))
                else {
                    return Err(bad());
                };
                services.push((name, dir.join(rel)));
            }
            services
        }
    };
    Ok(CrateMeta {
        sdk,
        services,
        version: text_of(package, "version"),
        package: text_of(meta, "package"),
        min_runtime: text_of(meta, "min-runtime-version"),
        frontend_dir: text_of(meta, "frontend-dir").map(|d| dir.join(d)),
        table: meta.cloned().unwrap_or_default(),
        dir: dir.to_owned(),
    })
}

/// A PNG file as the data URI `metadata.icon` carries.
fn icon_uri(path: &Path) -> eyre::Result<String> {
    use base64::Engine as _;
    let bytes = std::fs::read(path).wrap_err_with(|| format!("reading icon {}", path.display()))?;
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        bail!("icon {} is not a PNG", path.display());
    }
    Ok(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

/// The apps the crate references, as its `[package.metadata.calimero.uses]` declares them
/// (`name = { package, range, mode }`), each with the release and ABI digest its
/// `calimero.lock` pins (`[[uses]] name, package, version, range, mode, abi`) and, when the
/// vendored ABI (`calimero/abi/<name>.json`) is there, checked against it. Without a lock
/// the references are packed unpinned, with a note. Checked as a node checks them at
/// install (`BundleManifest::check_uses`).
fn uses_of(
    meta: &CrateMeta,
    package: &str,
) -> eyre::Result<Option<std::collections::BTreeMap<String, calimero_bundle::BundleUse>>> {
    use std::collections::BTreeMap;
    let Some(table) = meta.table.get("uses") else {
        return Ok(None);
    };
    let declared: BTreeMap<String, calimero_bundle::BundleUse> = serde_json::to_value(table)
        .and_then(serde_json::from_value)
        .wrap_err(
            "[package.metadata.calimero.uses]: each NAME takes { package, range, mode, methods }",
        )?;
    let lock_path = meta.dir.join("calimero.lock");
    let mut uses = declared.clone();
    if lock_path.exists() {
        #[derive(serde::Deserialize)]
        struct Lock {
            #[serde(default)]
            uses: Vec<Locked>,
        }
        #[derive(serde::Deserialize)]
        struct Locked {
            name: String,
            package: String,
            version: String,
            #[serde(default)]
            range: String,
            mode: calimero_bundle::UseMode,
            abi: String,
        }
        let lock: Lock = toml::from_str(&std::fs::read_to_string(&lock_path)?)
            .wrap_err_with(|| format!("reading {}", lock_path.display()))?;
        for l in lock.uses {
            let Some(u) = uses.get_mut(&l.name) else {
                bail!(
                    "calimero.lock pins {} but [package.metadata.calimero.uses] does not declare it: update the lock",
                    l.name
                );
            };
            if l.package != u.package || l.range != u.range || l.mode != u.mode {
                bail!(
                    "calimero.lock pins {} as {} {} ({:?}) but Cargo.toml declares {} {} ({:?}): update the lock",
                    l.name, l.package, l.range, l.mode, u.package, u.range, u.mode
                );
            }
            let vendored = meta
                .dir
                .join("calimero/abi")
                .join(format!("{}.json", l.name));
            if vendored.exists() {
                use sha2::Digest as _;
                let digest = format!(
                    "sha256:{}",
                    hex::encode(sha2::Sha256::digest(std::fs::read(&vendored)?))
                );
                if digest != l.abi {
                    bail!(
                        "{} is not the ABI calimero.lock pins for {} ({}): update the lock",
                        vendored.display(),
                        l.name,
                        l.abi
                    );
                }
                // The methods it calls as the person are methods that release has.
                let abi: serde_json::Value = serde_json::from_slice(&std::fs::read(&vendored)?)
                    .wrap_err_with(|| format!("reading {}", vendored.display()))?;
                if let Some(missing) = u
                    .methods
                    .iter()
                    .find(|m| abi["methods"].get(m.as_str()).is_none())
                {
                    bail!(
                        "{} lists method {missing} for {}, which {} {} does not have",
                        "[package.metadata.calimero.uses]",
                        l.name,
                        l.package,
                        l.version
                    );
                }
            }
            u.version = Some(l.version);
            u.abi = Some(l.abi);
        }
        if let Some(missing) = uses.iter().find(|(_, u)| u.version.is_none()) {
            bail!("calimero.lock does not pin {}: update the lock", missing.0);
        }
    } else if !uses.is_empty() {
        eprintln!("note: no calimero.lock: references packed without a pinned release or ABI");
    }
    let probe = calimero_bundle::BundleManifest {
        uses: Some(uses.clone()),
        ..serde_json::from_value(json!({
            "version": "1.0", "package": package, "appVersion": "0.0.0",
            "minRuntimeVersion": "0.0.0",
        }))?
    };
    probe
        .check_uses()
        .map_err(|e| eyre!("[package.metadata.calimero.uses]: {e}"))?;
    Ok((!uses.is_empty()).then_some(uses))
}

/// What the manifest carries besides the artifacts, from the crate's
/// `[package.metadata.calimero]` and the flags, the keys `mero-component bundle`
/// (and `cargo mero` before it) read: `metadata` (`name`, `description`,
/// `author`, `icon`, `tags`, `license`, `category`, `guide`), `handlers.slug`
/// (default: the package), `links` (`frontend`, `github`, `docs`),
/// `frontendAliases`, `outbound`, `upgrades`, `instanceOrg` (`instance-org`), `guests`, `lineage` and `buildInfo` (the
/// `calimero-sdk` git source and tag). A flag wins over the table.
fn manifest_extras(
    a: &PackArgs,
    meta: &CrateMeta,
    package: &str,
    manifest: &mut Map<String, Value>,
) -> eyre::Result<()> {
    let t = &meta.table;
    let text = |k: &str| t.get(k).and_then(toml::Value::as_str).map(str::to_owned);
    let list = |k: &str| -> Vec<String> {
        t.get(k)
            .and_then(toml::Value::as_array)
            .map(|v| {
                v.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let icon = match (&a.icon, text("icon")) {
        (Some(p), _) => Some(icon_uri(p)?),
        (None, Some(rel)) if rel == "default" => {
            eprintln!(
                "note: icon = \"default\" names cargo-mero's built-in mark; packed without an icon"
            );
            None
        }
        (None, Some(rel)) => Some(icon_uri(&meta.dir.join(rel))?),
        (None, None) => None,
    };
    let guide = text("guide")
        .map(|rel| {
            let path = meta.dir.join(rel);
            std::fs::read_to_string(&path)
                .wrap_err_with(|| format!("reading guide {}", path.display()))
        })
        .transpose()?;
    if let Some(name) = a.name.clone().or_else(|| text("name")) {
        let mut m = Map::new();
        let _ = m.insert("name".into(), json!(name));
        let mut put = |k: &str, v: Option<String>| {
            if let Some(v) = v {
                let _ = m.insert(k.into(), json!(v));
            }
        };
        put(
            "description",
            a.description.clone().or_else(|| text("description")),
        );
        put("author", text("author"));
        put("icon", icon);
        put("license", text("license"));
        put("category", a.category.clone().or_else(|| text("category")));
        put("guide", guide);
        let _ = m.insert("tags".into(), json!(list("tags")));
        let _ = manifest.insert("metadata".into(), Value::Object(m));
    } else if a.description.is_some() || a.icon.is_some() || a.category.is_some() {
        bail!("--description, --icon and --category describe the app under its --name: give --name too");
    }
    let _ = manifest.insert(
        "handlers".into(),
        json!({ "slug": text("slug").unwrap_or_else(|| package.to_owned()) }),
    );
    let mut links = Map::new();
    for k in ["frontend", "github", "docs"] {
        if let Some(v) = text(k) {
            if !calimero_bundle::is_web_url(&v) {
                bail!("{k} = {v:?} is not an http(s) URL");
            }
            let _ = links.insert(k.into(), json!(v));
        }
    }
    if !links.is_empty() {
        let _ = manifest.insert("links".into(), Value::Object(links));
    }
    if let Some((source, version)) = &meta.sdk {
        let mut b = Map::new();
        let _ = b.insert("sdkSource".into(), json!(source));
        if let Some(v) = version {
            let _ = b.insert("sdkVersion".into(), json!(v));
        }
        let _ = manifest.insert("buildInfo".into(), Value::Object(b));
    }
    let aliases = list("frontend-aliases");
    if !aliases.is_empty() {
        let _ = manifest.insert("frontendAliases".into(), json!(aliases));
    }
    Ok(())
}

fn artifact(path: &str, data: &[u8]) -> BundleArtifact {
    BundleArtifact {
        path: path.to_owned(),
        hash: hex::encode(Sha256::digest(data)),
        size: data.len() as u64,
    }
}

/// `[package.metadata.calimero] <key>`, a list of strings (`frontend-connect`'s origins,
/// `frontend-embed`'s path patterns); refused otherwise, with `example`. The node's rules
/// for each entry (`BundleFrontend::validate`) are applied once it is on the frontend.
fn frontend_list(meta: &CrateMeta, key: &str, example: &str) -> eyre::Result<Vec<String>> {
    let Some(value) = meta.table.get(key) else {
        return Ok(Vec::new());
    };
    value
        .as_array()
        .and_then(|v| v.iter().map(|x| x.as_str().map(str::to_owned)).collect())
        .ok_or_else(|| eyre!("{key} is a list of strings, e.g. {example}"))
}

/// Every file under `root` as `frontend/<path>`, sorted, refused as the node
/// would refuse the manifest (`BundleFrontend::validate`).
fn frontend_files(root: &Path, entry: &str) -> eyre::Result<(BundleFrontend, Vec<ArchiveFile>)> {
    if !root.is_dir() {
        bail!("--frontend {}: not a directory", root.display());
    }
    let mut stack = vec![root.to_owned()];
    let mut found = Vec::new();
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir)? {
            let p = e?.path();
            if p.is_dir() {
                stack.push(p);
            } else if p.is_file() {
                found.push(p);
            }
        }
    }
    found.sort();
    let mut files = Vec::new();
    for f in found {
        let rel = f.strip_prefix(root)?;
        let rel = rel
            .components()
            .map(|c| c.as_os_str().to_str().map(str::to_owned))
            .collect::<Option<Vec<_>>>()
            .ok_or_else(|| eyre!("--frontend: {} is not UTF-8", f.display()))?
            .join("/");
        files.push((format!("{FRONTEND_ROOT}{rel}"), std::fs::read(&f)?));
    }
    let frontend = BundleFrontend {
        entry: format!("{FRONTEND_ROOT}{entry}"),
        files: files.iter().map(|(p, d)| artifact(p, d)).collect(),
        connect: Vec::new(),
        embed: Vec::new(),
    };
    frontend.validate().map_err(|e| eyre!("--frontend: {e}"))?;
    // The node only checks paths, sizes and types; the HTML rules (no remote or
    // escaping URL, no inline code) are what the served page's CSP enforces.
    for (path, data) in &files {
        if mime_type(path) == Some("text/html; charset=utf-8") || path.ends_with(".html") {
            check_frontend_html(path, data).map_err(|e| eyre!("--frontend: {e}"))?;
        }
    }
    Ok((frontend, files))
}

fn component(path: &Path) -> eyre::Result<Vec<u8>> {
    let data = std::fs::read(path).wrap_err_with(|| format!("reading {}", path.display()))?;
    if !data.starts_with(WASM_MAGIC) {
        bail!(
            "{}: not a WASM component (an SDK 0.12 core module is refused by the node)",
            path.display()
        );
    }
    Ok(data)
}

/// Each recipe file as `<dir>/<file name>`, refusing two of one name.
fn recipe_files(dir: &str, files: &[&Path], flag: &str) -> eyre::Result<Vec<ArchiveFile>> {
    let mut out: Vec<ArchiveFile> = Vec::new();
    for f in files {
        let name = f
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or_else(|| eyre!("{flag} {}: no file name", f.display()))?;
        let path = format!("{dir}/{name}");
        if out.iter().any(|(p, _)| *p == path) {
            bail!("two {flag} files have the same name");
        }
        let data = std::fs::read(f).wrap_err_with(|| format!("reading {}", f.display()))?;
        out.push((path, data));
    }
    Ok(out)
}

/// A service's name is what `instance create --service` names and a file name
/// in the archive (`services/<name>.wasm`), so letters, digits, `-` and `_`.
fn check_service_name(name: &str) -> eyre::Result<()> {
    let ok = !name.is_empty()
        && name.len() <= MAX_SERVICE_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    if !ok {
        bail!("service name {name:?}: 1 to {MAX_SERVICE_NAME} letters, digits, '-' or '_'");
    }
    Ok(())
}

/// The manifest's `services` (in the order given) and the files they name: a
/// service's component as `services/<name>.wasm`, its compute component as
/// `services/<name>.compute.wasm`.
/// A crate directory is built into DIR's target directory when DIR is given (a
/// workspace's services share one), else its own (`target_dir`).
fn pack_services(
    a: &PackArgs,
    services: &[(String, PathBuf)],
) -> eyre::Result<(Value, Vec<ArchiveFile>)> {
    let mut names = BTreeSet::new();
    for (name, _) in services {
        check_service_name(name)?;
        if !names.insert(name.as_str()) {
            bail!("service {name} is named twice");
        }
    }
    if let Some((name, _)) = (a.service_compute.iter()).find(|(n, _)| !names.contains(n.as_str())) {
        bail!("--service-compute {name}=..: the package has no service {name}");
    }
    let shared_target = a.dir.as_deref().map(target_dir);
    let (mut list, mut components) = (Vec::new(), Vec::new());
    for (name, path) in services {
        let computes: Vec<&Path> = a
            .service_compute
            .iter()
            .filter(|(n, _)| n == name)
            .map(|(_, p)| p.as_path())
            .collect();
        if computes.len() > 1 {
            bail!("--service-compute {name} is given twice");
        }
        let (wasm, compute) = if path.is_dir() {
            if !computes.is_empty() {
                bail!(
                    "--service-compute {name}: the service is built from {}, which builds its compute component",
                    path.display()
                );
            }
            eprintln!("building service {name} from {}", path.display());
            let target = shared_target.clone().unwrap_or_else(|| target_dir(path));
            let built = calimero_app_build::build_components(path, &target)?;
            (built.app.component, built.compute.map(|c| c.component))
        } else {
            (
                component(path)?,
                computes.first().map(|p| component(p)).transpose()?,
            )
        };
        let mut entry = Map::new();
        let _ = entry.insert("name".into(), json!(name));
        let wasm_path = format!("services/{name}.wasm");
        let _ = entry.insert(
            "wasm".into(),
            serde_json::to_value(artifact(&wasm_path, &wasm))?,
        );
        components.push((wasm_path, wasm));
        if let Some(compute) = compute {
            let compute_path = format!("services/{name}.compute.wasm");
            let _ = entry.insert(
                "compute".into(),
                serde_json::to_value(artifact(&compute_path, &compute))?,
            );
            components.push((compute_path, compute));
        }
        list.push(Value::Object(entry));
    }
    Ok((Value::Array(list), components))
}

/// `app pack`: the manifest the node reads, signed, and every file it names, as a `.mpk`.
/// The package `pack` writes a release of: `--package`, else DIR's metadata.
fn package_of(a: &PackArgs, meta: &CrateMeta) -> eyre::Result<String> {
    a.package
        .clone()
        .or_else(|| meta.package.clone())
        .ok_or_else(|| {
            eyre!(
                "give --package, or a DIR whose Cargo.toml has [package.metadata.calimero] package"
            )
        })
}

pub fn pack(a: &PackArgs) -> eyre::Result<Value> {
    let meta = a
        .dir
        .as_deref()
        .map(crate_meta)
        .transpose()?
        .unwrap_or_default();
    let package = package_of(a, &meta)?;
    let version = a
        .app_version
        .clone()
        .or_else(|| meta.version.clone())
        .ok_or_else(|| eyre!("give --app-version, or a DIR whose crate has a version"))?;
    let min_runtime = a
        .min_runtime_version
        .clone()
        .or_else(|| meta.min_runtime.clone())
        .unwrap_or_else(|| DEFAULT_MIN_RUNTIME.to_owned());

    // The components: one app's (named, or built from DIR), or each service's
    // (`--service`, else DIR's `services`).
    let services = if a.services.is_empty() {
        &meta.services
    } else {
        &a.services
    };
    let mut fields: Vec<(&str, Value)> = Vec::new();
    let components = if services.is_empty() {
        if !a.service_compute.is_empty() {
            bail!("--service-compute belongs to a --service: name the services too");
        }
        let (mut wasm, mut compute) = (
            a.wasm.as_deref().map(component).transpose()?,
            a.compute.as_deref().map(component).transpose()?,
        );
        if let (Some(dir), None, None) = (&a.dir, &wasm, &compute) {
            eprintln!("building {}", dir.display());
            let built = calimero_app_build::build_components(dir, &target_dir(dir))?;
            wasm = Some(built.app.component);
            compute = built.compute.map(|c| c.component);
        }
        if wasm.is_none() && compute.is_none() {
            bail!("give --wasm, --compute or both, or the app's crate DIR");
        }
        let mut components: Vec<ArchiveFile> = Vec::new();
        for (key, name, data) in [
            ("wasm", "app.wasm", wasm),
            ("compute", "compute.wasm", compute),
        ] {
            if let Some(data) = data {
                fields.push((key, serde_json::to_value(artifact(name, &data))?));
                components.push((name.to_owned(), data));
            }
        }
        components
    } else {
        for (flag, given) in [
            ("--wasm", a.wasm.is_some()),
            ("--compute", a.compute.is_some()),
        ] {
            if given {
                bail!("{flag} packs a single-service app; a package of services (--service, or DIR's services) takes each service's own: --service-compute");
            }
        }
        let (list, components) = pack_services(a, services)?;
        fields.push(("services", list));
        components
    };

    let recipe_paths: Vec<&Path> = a.recipes.iter().map(PathBuf::as_path).collect();
    let recipes = recipe_files("recipes", &recipe_paths, "--recipe")?;
    if !recipes.is_empty() {
        let list: Vec<_> = recipes.iter().map(|(n, d)| artifact(n, d)).collect();
        fields.push(("recipes", serde_json::to_value(list)?));
    }

    let frontend_dir = match (&a.frontend, a.no_frontend, meta.frontend_dir.clone()) {
        (Some(d), _, _) => Some(d.clone()),
        (None, false, Some(d)) if d.is_dir() => Some(d),
        (None, false, Some(d)) => {
            eprintln!(
                "note: no frontend packed: {} (frontend-dir) does not exist; build the frontend first, or pass --no-frontend",
                d.display()
            );
            None
        }
        _ => None,
    };
    let mut frontend = frontend_dir
        .map(|d| frontend_files(&d, &a.frontend_entry))
        .transpose()?;
    // `frontend-connect = ["https://api.example.com", ...]`: origins the served page may
    // also connect to, signed with the frontend and shown before install.
    let connect = frontend_list(&meta, "frontend-connect", r#"["https://api.example.com"]"#)?;
    if !connect.is_empty() {
        let Some((f, _)) = frontend.as_mut() else {
            bail!("frontend-connect lists origins, but no frontend is packed: they only apply to a served page");
        };
        f.connect = connect;
        f.validate().map_err(|e| eyre!("frontend-connect: {e}"))?;
        for origin in &f.connect {
            eprintln!("frontend connect: {origin}");
        }
    }
    // `frontend-embed = ["widget/*", "book.html"]`: the pages other websites may frame,
    // once the instance's owner names them; each must match a packed file.
    let embed = frontend_list(&meta, "frontend-embed", r#"["widget/*", "book.html"]"#)?;
    if !embed.is_empty() {
        let Some((f, _)) = frontend.as_mut() else {
            bail!("frontend-embed lists pages, but no frontend is packed: they only apply to a served page");
        };
        f.embed = embed;
        f.validate().map_err(|e| eyre!("frontend-embed: {e}"))?;
        for pattern in &f.embed {
            eprintln!("frontend embed: {pattern}");
        }
    }

    for url in &a.outbound {
        if !is_outbound_url(url) {
            bail!("--outbound {url}: an https:// prefix with a host, no credentials, query or fragment");
        }
    }

    let mut manifest = Map::new();
    let _ = manifest.insert("version".into(), json!("1.0"));
    let _ = manifest.insert("package".into(), json!(package));
    let _ = manifest.insert("appVersion".into(), json!(version));
    let _ = manifest.insert("minRuntimeVersion".into(), json!(min_runtime));
    for (key, value) in fields {
        let _ = manifest.insert(key.into(), value);
    }
    if let Some((f, _)) = &frontend {
        let _ = manifest.insert("frontend".into(), serde_json::to_value(f)?);
    }
    manifest_extras(a, &meta, &package, &mut manifest)?;
    let mut outbound: Vec<String> = meta
        .table
        .get("outbound")
        .and_then(toml::Value::as_array)
        .map(|v| {
            v.iter()
                .filter_map(|x| x.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    let mut secrets: Map<String, Value> = match meta.table.get("secrets") {
        None => Map::new(),
        Some(s) => serde_json::to_value(s)
            .and_then(serde_json::from_value)
            .wrap_err("[package.metadata.calimero.secrets] is a table of NAME = binding")?,
    };
    connectors::merge(&meta, &mut outbound, &mut secrets)?;
    for url in &a.outbound {
        if !outbound.contains(url) {
            outbound.push(url.clone());
        }
    }
    for url in &outbound {
        if !is_outbound_url(url) {
            bail!(
                "outbound {url}: an https:// prefix with a host, no credentials, query or fragment"
            );
        }
    }
    if !outbound.is_empty() {
        let _ = manifest.insert("outbound".into(), json!(outbound));
    }
    // `[package.metadata.calimero.secrets.NAME] host, paths, header (+ format) or
    // bodyField, description, required, stream`: each credential the app needs and where the node attaches
    // it, so whoever deploys it knows what to supply and the app never places it. Checked
    // as a node checks it at install (`BundleManifest::check_secrets`), against the
    // outbound prefixes above.
    if !secrets.is_empty() {
        let secrets: std::collections::BTreeMap<String, calimero_bundle::BundleSecret> =
            serde_json::from_value(Value::Object(secrets))
                .wrap_err("[package.metadata.calimero.secrets]: each NAME takes host, paths (path prefixes on it, [\"/\"] for all), then header (with an optional format, \"Bearer {}\") or bodyField, and description, required and stream (where a streamed answer carries its text)")?;
        let probe = calimero_bundle::BundleManifest {
            outbound: outbound.clone(),
            secrets: Some(secrets.clone()),
            ..serde_json::from_value(json!({
                "version": "1.0", "package": package, "appVersion": "0.0.0",
                "minRuntimeVersion": "0.0.0",
            }))?
        };
        probe
            .check_secrets()
            .map_err(|e| eyre!("[package.metadata.calimero.secrets]: {e}"))?;
        let _ = manifest.insert("secrets".into(), serde_json::to_value(&secrets)?);
    }
    if let Some(uses) = uses_of(&meta, &package)? {
        let _ = manifest.insert("uses".into(), serde_json::to_value(&uses)?);
    }
    let upgrades = match a.upgrades {
        Some(Upgrades::Owner) => Some("owner".to_owned()),
        Some(Upgrades::Publisher) => Some("publisher".to_owned()),
        None => meta
            .table
            .get("upgrades")
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
    };
    if let Some(u) = upgrades {
        if u != "owner" && u != "publisher" {
            bail!("upgrades = {u:?}: owner or publisher");
        }
        let _ = manifest.insert("upgrades".into(), json!(u));
    }
    let instance_org = match a.instance_org {
        Some(InstanceOrg::Standalone) => Some("standalone".to_owned()),
        Some(InstanceOrg::Org) => Some("org".to_owned()),
        Some(InstanceOrg::Either) => Some("either".to_owned()),
        None => meta
            .table
            .get("instance-org")
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
    };
    if let Some(m) = instance_org {
        if !["standalone", "org", "either"].contains(&m.as_str()) {
            bail!("instance-org = {m:?}: standalone, org or either");
        }
        let _ = manifest.insert("instanceOrg".into(), json!(m));
    }
    let guests = match a.guests {
        Some(Guests::Allowed) => Some("allowed".to_owned()),
        Some(Guests::Forbidden) => Some("forbidden".to_owned()),
        None => meta
            .table
            .get("guests")
            .and_then(toml::Value::as_str)
            .map(str::to_owned),
    };
    if let Some(g) = guests {
        if g != "allowed" && g != "forbidden" {
            bail!("guests = {g:?}: allowed or forbidden");
        }
        let _ = manifest.insert("guests".into(), json!(g));
    }
    if let Some(l) = lineage_of(&meta.table)? {
        let _ = manifest.insert("lineage".into(), json!(l));
    }
    refuse_file_grants(&meta.table)?;
    if bytes_egress_of(&meta.table)? {
        let _ = manifest.insert("bytes".into(), json!({ "egress": true }));
    }
    if let Some(visitors) = visitors_of(&meta.table)? {
        let _ = manifest.insert("visitors".into(), visitors);
    }

    let key = signing_key(a.key.as_deref())?;
    if a.key.is_none() {
        eprintln!(
            "signing with the development key (a public registry refuses it; --key for yours)"
        );
    }
    // The shape the node reads, before anything is signed.
    let manifest = Value::Object(manifest);
    let _: calimero_bundle::BundleManifest = serde_json::from_value(manifest.clone())
        .wrap_err("the manifest pack wrote is not the bundle crate's")?;
    let tmp = tempfile::tempdir()?;
    let path = tmp.path().join("manifest.json");
    std::fs::write(&path, serde_json::to_vec(&manifest)?)?;
    // Beside the manifest, where `--previous` reads the new ABI from.
    for (name, data) in &components {
        let file = tmp.path().join(name);
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(file, data)?;
    }
    if let Some(previous) = &a.previous {
        report_abi(&path, &std::path::absolute(previous)?)?;
    }
    meroctl_sign::sign_manifest(&path, &key)?;
    let signed = std::fs::read(&path)?;

    let out = a.out.clone().unwrap_or_else(|| {
        let file = format!("{package}-{version}.mpk");
        match &a.dir {
            Some(d) => d.join("dist").join(file),
            None => PathBuf::from(file),
        }
    });
    let gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    let mut tar = tar::Builder::new(gz);
    let mut entries: Vec<(&str, &[u8])> = vec![("manifest.json", &signed)];
    entries.extend(components.iter().map(|(n, d)| (n.as_str(), d.as_slice())));
    entries.extend(recipes.iter().map(|(n, d)| (n.as_str(), d.as_slice())));
    if let Some((_, files)) = &frontend {
        entries.extend(files.iter().map(|(n, d)| (n.as_str(), d.as_slice())));
    }
    for (name, data) in entries {
        let mut header = tar::Header::new_gnu();
        header.set_size(data.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, name, data)?;
    }
    let mpk = tar.into_inner()?.finish()?;
    // Opened as a node opens it (any runtime version): the manifest's paths and
    // bounds, the signature, every artifact's digest.
    VerifiedBundle::open(mpk.clone().into(), &semver::Version::new(u64::MAX, 0, 0))
        .and_then(|b| b.contents().map(drop))
        .wrap_err("the package pack wrote does not open as a node opens it")?;
    write_file(&out, &mpk)?;
    let mut answer = json!({ "wrote": out, "package": package, "appVersion": version });
    if !services.is_empty() {
        answer["services"] = json!(services.iter().map(|(n, _)| n).collect::<Vec<_>>());
    }
    Ok(answer)
}

/// The largest `POST /api/bundles/push` body `app publish` sends with the
/// `.mpk` inline: the app registry runs on Vercel, which refuses a request body
/// over 4.5 MB, and hex doubles the bundle. Kept under that with room to spare.
pub const INLINE_PUSH_LIMIT: usize = 4_000_000;

/// `app publish`: the registry's `POST /api/bundles/push`, the signed
/// manifest's own fields (all of them: the signature covers every key) with
/// the whole `.mpk` as hex in `_binary`. A body over [`INLINE_PUSH_LIMIT`]
/// stages the `.mpk` in the registry's storage first (`stage_upload`) and
/// pushes `_upload: { object }` in place of `_binary`, as the registry's
/// [Large bundles](https://github.com/calimero-network/app-registry/blob/main/PUBLISHING.md#large-bundles)
/// describes; a registry without that route gets the inline push.
pub async fn publish(a: &PublishArgs, home: &Home) -> eyre::Result<Value> {
    let data = std::fs::read(&a.mpk).wrap_err_with(|| format!("reading {}", a.mpk.display()))?;
    let body = publish_body(&data, a.public).wrap_err_with(|| a.mpk.display().to_string())?;
    let registry = home.registry_url(a.registry.as_deref());
    let registry = registry.trim_end_matches('/');
    if !registry.starts_with("https://") && !is_loopback(registry) {
        bail!("--registry must be https:// (an API key is never sent in the clear)");
    }
    // The key `registry login` saved is a registry key, never an org's Cloud key.
    let saved = || {
        a.org
            .is_none()
            .then(|| home.registry_key(registry))
            .flatten()
    };
    let key = a.api_key.clone().or_else(saved).ok_or_else(|| {
        eyre!(
            "give --api-key or CALIMERO_REGISTRY_API_KEY, or sign in with `meroctl registry login`"
        )
    })?;
    // No total limit: a large package on a slow link must still upload.
    let http = reqwest::Client::builder()
        .connect_timeout(calimero_client::CONNECT_TIMEOUT)
        .build()?;
    let token = match &a.org {
        Some(org) => {
            let cloud = home.cloud_url(a.cloud.as_deref());
            registry_token(&http, &cloud, &key, org).await?
        }
        None => key,
    };
    let inline = serde_json::to_vec(&body)?;
    let oversized = inline.len() > INLINE_PUSH_LIMIT;
    let staged = if oversized {
        stage_upload(&http, registry, &token, &data).await?
    } else {
        None
    };
    let push = http
        .post(format!("{registry}/api/bundles/push"))
        .bearer_auth(&token);
    let push = match &staged {
        Some(object) => {
            let mut body = body;
            if let Some(fields) = body.as_object_mut() {
                let _ = fields.remove("_binary");
                let _ = fields.insert("_upload".into(), json!({ "object": object }));
            }
            push.json(&body)
        }
        None => push
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(inline),
    };
    let res = push.send().await?;
    let status = res.status();
    let answer: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let code = answer["error"].as_str().unwrap_or("error");
        let message = answer["message"].as_str().unwrap_or_default();
        if oversized && staged.is_none() {
            bail!(
                "the registry refused the bundle: {status} {code}: {message} (the .mpk is {} bytes, \
                 over what a registry takes inline as hex, and this registry serves no \
                 /api/bundles/upload-url to stage it)",
                data.len()
            );
        }
        bail!("the registry refused the bundle: {status} {code}: {message}");
    }
    Ok(answer)
}

/// Stage `mpk` in the registry's storage: `POST /api/bundles/upload-url` for a
/// signed URL, then the raw `.mpk` sent to it with the answer's `method` and
/// `headers` replayed verbatim (never the API key). Answers the staging
/// `object` the push names, or `None` when the registry has no such route.
async fn stage_upload(
    http: &reqwest::Client,
    registry: &str,
    token: &str,
    mpk: &[u8],
) -> eyre::Result<Option<String>> {
    let res = http
        .post(format!("{registry}/api/bundles/upload-url"))
        .bearer_auth(token)
        .json(&json!({}))
        .send()
        .await?;
    let status = res.status();
    if matches!(
        status,
        reqwest::StatusCode::NOT_FOUND | reqwest::StatusCode::METHOD_NOT_ALLOWED
    ) {
        return Ok(None);
    }
    let grant: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        let code = grant["error"].as_str().unwrap_or("error");
        let message = grant["message"].as_str().unwrap_or_default();
        bail!("the registry refused an upload URL for the bundle: {status} {code}: {message}");
    }
    let (Some(object), Some(url)) = (grant["object"].as_str(), grant["url"].as_str()) else {
        bail!("the registry's upload URL answer has no `object` or `url`: {grant}");
    };
    if !url.starts_with("https://") && !is_loopback(url) {
        bail!("the registry's upload URL is not https://: {url}");
    }
    let method = grant["method"].as_str().unwrap_or("PUT");
    let method = reqwest::Method::from_bytes(method.as_bytes())
        .wrap_err_with(|| format!("the registry's upload method {method:?}"))?;
    let mut upload = http.request(method, url).body(mpk.to_vec());
    for (name, value) in grant["headers"].as_object().into_iter().flatten() {
        if let Some(value) = value.as_str() {
            upload = upload.header(name.as_str(), value);
        }
    }
    let res = upload.send().await?;
    let status = res.status();
    if !status.is_success() {
        let text = res.text().await.unwrap_or_default();
        bail!("uploading the bundle to the registry's storage failed: {status}: {text}");
    }
    Ok(Some(object.to_owned()))
}

fn publish_body(mpk: &[u8], public: bool) -> eyre::Result<Value> {
    let (manifest, _) = extract_bundle_manifest(mpk, &semver::Version::new(u64::MAX, 0, 0))?;
    let Value::Object(mut body) = manifest else {
        bail!("the manifest is not an object");
    };
    let _ = body.insert("_binary".into(), json!(hex::encode(mpk)));
    if public {
        let _ = body.insert("_visibility".into(), json!("public"));
    }
    Ok(Value::Object(body))
}

pub fn is_loopback(url: &str) -> bool {
    ["http://127.0.0.1", "http://localhost", "http://[::1]"]
        .iter()
        .any(|p| url.starts_with(p))
}

fn write_file(out: &Path, bytes: &[u8]) -> eyre::Result<()> {
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(out, bytes).wrap_err_with(|| format!("writing {}", out.display()))
}

/// Trade a Cloud organization's API key (`ck_live_…`, scope `registry:publish`)
/// for the short-lived token the registry takes from that organization:
/// `POST /api/registry/token`.
async fn registry_token(
    http: &reqwest::Client,
    cloud: &str,
    org_key: &str,
    org: &str,
) -> eyre::Result<String> {
    let cloud = cloud.trim_end_matches('/');
    let res = http
        .post(format!("{cloud}/api/registry/token"))
        .bearer_auth(org_key)
        .json(&json!({ "org": org, "scope": "publish" }))
        .send()
        .await?;
    let status = res.status();
    let answer: Value = res.json().await.unwrap_or(Value::Null);
    if !status.is_success() {
        bail!(
            "the Cloud refused the organization key: {status} {}",
            answer["detail"]
                .as_str()
                .or(answer["message"].as_str())
                .unwrap_or_default()
        );
    }
    answer["token"]
        .as_str()
        .map(str::to_owned)
        .ok_or_else(|| eyre!("the Cloud answered no token"))
}

/// The crate's `lineage` (`[package.metadata.calimero]`): `pinned` or `free`.
fn lineage_of(t: &toml::Table) -> eyre::Result<Option<&str>> {
    let Some(l) = t.get("lineage").and_then(toml::Value::as_str) else {
        return Ok(None);
    };
    if l != "pinned" && l != "free" {
        bail!("lineage = {l:?}: pinned or free");
    }
    Ok(Some(l))
}

/// Refuses the removed `files.grants` (`[package.metadata.calimero.files]`): a node refuses a
/// release that declares it.
fn refuse_file_grants(t: &toml::Table) -> eyre::Result<()> {
    if t.contains_key("files") {
        bail!("[package.metadata.calimero.files] is removed: files leave through the owner's and members' export, or `bytes.egress`");
    }
    Ok(())
}

/// Whether the crate declares `bytes.egress` (`[package.metadata.calimero.bytes]`, `egress = true`).
fn bytes_egress_of(t: &toml::Table) -> eyre::Result<bool> {
    let Some(bytes) = t.get("bytes") else {
        return Ok(false);
    };
    let egress = bytes
        .as_table()
        .filter(|b| b.keys().all(|k| k == "egress"))
        .and_then(|b| b.get("egress"))
        .and_then(toml::Value::as_bool);
    match egress {
        Some(declared) => Ok(declared),
        None => bail!("[package.metadata.calimero.bytes] takes only egress = true or false"),
    }
}

/// `[package.metadata.calimero.visitors]`: what a public link's visitors may use beyond the
/// instance's public methods, `presence`, `events` and `bodies`, each `true` or `false`; the
/// manifest's `visitors` names those set to true, and is left out when none is
/// ([Visitors](https://calimero-network.github.io/core/protocol/presence/#visitors),
/// [Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors),
/// [Bodies from visitors](https://calimero-network.github.io/core/protocol/blobs/#bodies-from-visitors)).
fn visitors_of(t: &toml::Table) -> eyre::Result<Option<serde_json::Value>> {
    let Some(visitors) = t.get("visitors") else {
        return Ok(None);
    };
    let refused = || {
        eyre::eyre!(
            "[package.metadata.calimero.visitors] takes only presence, events and bodies, each true or false"
        )
    };
    let table = visitors
        .as_table()
        .filter(|v| !v.is_empty())
        .ok_or_else(refused)?;
    let mut declared = serde_json::Map::new();
    for (key, value) in table {
        let on = matches!(key.as_str(), "presence" | "events" | "bodies")
            .then(|| value.as_bool())
            .flatten()
            .ok_or_else(refused)?;
        if on {
            let _ = declared.insert(key.clone(), serde_json::Value::Bool(true));
        }
    }
    Ok((!declared.is_empty()).then_some(serde_json::Value::Object(declared)))
}

#[cfg(test)]
mod lineage_tests {
    /// `lineage` is copied as written when it is `pinned` or `free`, and refused otherwise.
    #[test]
    fn lineage_is_pinned_or_free() {
        let table = |s: &str| -> toml::Table { s.parse().unwrap() };
        assert_eq!(super::lineage_of(&table("")).unwrap(), None);
        for word in ["pinned", "free"] {
            let t = table(&format!("lineage = \"{word}\""));
            assert_eq!(super::lineage_of(&t).unwrap(), Some(word));
        }
        assert!(super::lineage_of(&table("lineage = \"locked\"")).is_err());
    }

    /// `bytes.egress` is read as a bool; anything else under `bytes` is refused.
    #[test]
    fn bytes_egress_is_a_bool() {
        let table = |s: &str| -> toml::Table { s.parse().unwrap() };
        assert!(!super::bytes_egress_of(&table("")).unwrap());
        assert!(super::bytes_egress_of(&table("[bytes]\negress = true")).unwrap());
        assert!(!super::bytes_egress_of(&table("[bytes]\negress = false")).unwrap());
        for bad in [
            "[bytes]\negress = \"yes\"",
            "[bytes]\negress = true\nmore = 1",
            "bytes = 1",
            "[bytes]",
        ] {
            assert!(super::bytes_egress_of(&table(bad)).is_err(), "{bad}");
        }
    }

    /// `visitors.presence` is read as a bool; anything else under `visitors` is refused.
    #[test]
    fn visitors_presence_and_events_are_bools() {
        use serde_json::json;
        let table = |s: &str| -> toml::Table { s.parse().unwrap() };
        let of = |s: &str| super::visitors_of(&table(s)).unwrap();
        assert_eq!(of(""), None);
        assert_eq!(
            of("[visitors]\npresence = true"),
            Some(json!({ "presence": true }))
        );
        assert_eq!(of("[visitors]\npresence = false"), None);
        assert_eq!(
            of("[visitors]\nevents = true"),
            Some(json!({ "events": true }))
        );
        assert_eq!(
            of("[visitors]\npresence = true\nevents = true"),
            Some(json!({ "presence": true, "events": true }))
        );
        assert_eq!(
            of("[visitors]\nbodies = true\nevents = false"),
            Some(json!({ "bodies": true }))
        );
        for bad in [
            "[visitors]\npresence = \"yes\"",
            "[visitors]\nevents = 1",
            "[visitors]\nbodies = \"yes\"",
            "[visitors]\npresence = true\nmore = 1",
            "visitors = 1",
            "[visitors]",
        ] {
            assert!(super::visitors_of(&table(bad)).is_err(), "{bad}");
        }
    }

    /// The removed `files.grants` is refused at build, whatever it holds.
    #[test]
    fn file_grants_are_refused() {
        let table = |s: &str| -> toml::Table { s.parse().unwrap() };
        assert!(super::refuse_file_grants(&table("")).is_ok());
        for bad in ["[files]\ngrants = \"export\"", "files = 1"] {
            assert!(super::refuse_file_grants(&table(bad)).is_err(), "{bad}");
        }
    }
}

#[cfg(test)]
mod release_tests {
    use super::check_newer;

    /// A release must be semver and newer than every release installed.
    #[test]
    fn a_release_is_newer_than_every_installed_one() {
        check_newer("p", "1.4.0", []).unwrap();
        check_newer("p", "1.4.0", ["1.3.0", "1.3.9", "not-semver"]).unwrap();
        let same = check_newer("p", "1.4.0", ["1.4.0"])
            .unwrap_err()
            .to_string();
        assert!(same.contains("not newer than 1.4.0"), "{same}");
        let older = check_newer("p", "1.3.0", ["1.2.0", "1.10.0"])
            .unwrap_err()
            .to_string();
        assert!(older.contains("not newer than 1.10.0"), "{older}");
        let loose = check_newer("p", "1.4", []).unwrap_err().to_string();
        assert!(loose.contains("not a semver version"), "{loose}");
    }
}

#[cfg(test)]
mod publish_tests {
    use calimero_bundle::{sign_manifest_json, verify_manifest_signature};
    use serde_json::{json, Value};

    use super::publish_body;

    fn mpk_without_migrations() -> (Vec<u8>, Value) {
        let mut manifest = json!({
            "version": "1.0", "package": "com.example.app", "appVersion": "1.0.0",
            "minRuntimeVersion": "0.0.0",
        });
        let key = ed25519_dalek::SigningKey::from_bytes(&[7; 32]);
        let _ = sign_manifest_json(&mut manifest, &key).expect("sign");
        let bytes = serde_json::to_vec(&manifest).expect("serialize");
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        let mut header = tar::Header::new_gnu();
        header.set_size(bytes.len() as u64);
        header.set_mode(0o644);
        header.set_cksum();
        tar.append_data(&mut header, "manifest.json", bytes.as_slice())
            .expect("append");
        let mpk = tar.into_inner().expect("tar").finish().expect("gzip");
        (mpk, manifest)
    }

    /// The registry verifies the signature over every key but `_`-prefixed ones, so
    /// the body may not carry a key the signed manifest lacks.
    #[test]
    fn the_body_carries_exactly_the_signed_manifest() {
        let (mpk, manifest) = mpk_without_migrations();
        let body = publish_body(&mpk, false).expect("body");
        let unsigned: serde_json::Map<String, Value> = body
            .as_object()
            .expect("object")
            .iter()
            .filter(|(k, _)| !k.starts_with('_'))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect();
        assert_eq!(Value::Object(unsigned), manifest);
        let _ = verify_manifest_signature(&body).expect("signature holds over the body");
        assert!(body["_binary"].is_string());
        assert!(body.get("_visibility").is_none());
        assert_eq!(
            publish_body(&mpk, true).expect("body")["_visibility"],
            "public"
        );
    }
}
