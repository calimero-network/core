//! App frontends, served from each package's own origin:
//! `{label}.{apps_domain}`, where the label is the package's (52 lowercase
//! base32 characters). The files are the release's own `.mpk` frontend,
//! fetched like its WASM and verified against the publisher's signature
//! before a byte is served.
//!
//! An app's page is third-party code, so it gets an origin of its own, and a
//! passkey ceremony from that origin opens a session bound to its package
//! (`SessionClaims::app`): it reaches that package's apps and nothing of the
//! account beyond them (`api::Principal::within`, `unbound`).
//!
//! - `GET /` redirects to the newest release's entry, `/{version}/`.
//! - `GET /{version}/{path}`: the file; for a path ending in `/`, that
//!   directory's `index.html` if the frontend has one (a multi-page
//!   frontend's `console/`); for a path with no file, no `.` in its
//!   last segment and an `Accept` naming HTML, the entry (a single-page app's
//!   routes survive a reload); otherwise the path with leading segments
//!   dropped (an entry built with a relative base on a deep link); else 404.
//! - `GET /app/{app}/{path}` redirects to `/{version}/{path}` of the release
//!   of this package that instance runs (`AppRecord::release`; for a record
//!   from before, the newest release shipping its WASM; else 404), so a link
//!   handed to a customer opens the frontend matching their instance. Two
//!   answers are served at the instance's URL instead: a file the release
//!   marks for framing (`frontend.embed`) while the instance's owner named
//!   websites and its organization allows embedding, with those websites in
//!   its `frame-ancestors` and `Cache-Control: no-cache` (the URL names no
//!   release); and `/app/{app}/.well-known/calimero.json`, the package's
//!   well-known file with `app` and, while websites may frame the instance's
//!   pages, `embedSites`
//!   ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
//! - `GET /d/{deployment}/{path}` redirects to
//!   `/{version}/{path}?deployment={id}`, the release that deployment offers
//!   for this package (the newest, if it offers several), so the page knows
//!   which deployment to create instances from.
//! - `GET /.well-known/calimero.json`: the package, the node's cluster (its
//!   `--cluster`), its releases, the deployments offering it (`id`, `name`,
//!   `app`, `version`), the cluster's API URLs, for the page to connect
//!   to, and, by release, the pages its signed manifest marks as ones other
//!   websites may frame (`embed`, left out when no release marks any). Like
//!   the page, it is for finding the cluster, never for trust: the client
//!   attests every node under its own policy.
//! - Nothing else: only `GET` and `HEAD`, never the node's own routes.
//!
//! Every redirect keeps the request's query, after the `deployment` it adds
//! (an invite link, `/?invite=...`, reaches the page with its token); a query
//! past `MAX_REDIRECT_QUERY_BYTES` is refused `414`. The fragment never
//! reaches the node: the browser keeps it across the redirect itself.
//!
//! On a cluster, a package's frontend is also at
//! `{cluster_label}.{apps_domain}` ([`cluster_label`] of the node's
//! `--cluster` and the package): the same site and the same package origin as
//! `{label}`, under a name a hostname-routing front (Calimero Cloud's
//! resolver) can send to this cluster when the package is on several. A
//! cluster label made for another cluster is a 404 here.
//!
//! Every deployment has a host of its own too, `{dlabel}.{apps_domain}`
//! ([`deployment_label`] of its id), serving the frontend of the package it
//! offers (none while it offers nothing or apps of several packages). A
//! package may be deployed on several clusters while each customer lives on
//! one, and the resolver in front routes by hostname alone, so the host names
//! the deployment and with it the cluster. It serves what `/d/{deployment}/`
//! does on the package's host: `GET /` redirects to
//! `/{version}/?deployment={id}`, the files and `/app/{app}/` as above,
//! `/d/{deployment}/` for its own deployment only, and the well-known file
//! with `deployment` set and that deployment listed first. It is an origin of
//! its own, of the same package: CORS admits it and a passkey ceremony from it
//! opens a session bound to that package, as from the package's host
//! (`Node::app_origin_package` answers for both).
//!
//! A cluster that is one product may give its packages names a person can read,
//! `chat.{apps_domain}` (`PUT /ops/app-names`): the same site and the same package
//! origin as `{label}`
//! ([Named hosts](https://calimero-network.github.io/core/protocol/packages/#named-hosts)).
//!
//! A package's manager may also have the cluster serve its frontend on a
//! domain of their own (a custom domain, `kv.example.com`): an origin they
//! registered with `served: true` (`crate::origins`). The node serves the
//! same site there as on the package's host ([`Node::served_site`]); unlike
//! the package's host it is a registered origin, under its own rp-id, so
//! ceremonies, CORS and session binding go as they do for any registered
//! origin. merod holds no certificate for it: TLS ends in front of merod, as it
//! does for the apps domain ([Custom domains](https://calimero-network.github.io/core/protocol/packages/#custom-domains)).

use core::future::Future;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex, Weak};

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, Method, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use calimero_bundle::{embed_matches, is_connect_origin, mime_type, FRONTEND_ROOT};
use tokio::sync::Semaphore;

pub use calimero_control_plane::origins::{deployment_package, Site};

use crate::error::ApiError;
use crate::node::Node;
use crate::system::{compare_versions, SystemState, HOST_LABEL_CHARS};
use crate::types::AppRecord;

/// v1's content security policy up to its `frame-ancestors 'self'`, which
/// [`page_csp`] completes with the websites that may frame the page.
const CSP_HEAD: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'";
/// The policy's last directive, which [`page_csp`] completes with the origins the
/// page may connect to.
const CSP_CONNECT: &str = "; connect-src 'self'";
/// Where a page's client gets what it verifies a node's quote against: the
/// release's signed measurements (`/api/tee/node-releases/{version}`) and
/// Intel's collateral (`/api/tee/pcs`), mero-js's `DEFAULT_RELEASE_MIRROR`
/// and `DEFAULT_COLLATERAL_MIRROR`. Both are signed (Sigstore over the
/// measurements, Intel over the collateral) and checked by the client, so the
/// mirror is trusted with nothing; without it no page can verify a TDX node.
///
/// Production's; a page on staging's apps domain uses
/// [`STAGING_ATTESTATION_MIRROR`] ([`attestation_mirror`]).
const ATTESTATION_MIRROR: &str = "https://cloud.calimero.network";
/// Staging's apps domain and mirror, mero-js's `CLOUD_ENVIRONMENTS.staging`
/// (`appsDomain`, `cloudUrl`) in `sdks/clients/mero-js/src/runtime/directory.ts`.
const STAGING_APPS_DOMAIN: &str = "apps.relay.staging.cloud.calimero.network";
const STAGING_ATTESTATION_MIRROR: &str = "https://staging.cloud.calimero.network";

/// The mirror a page served on `host` attests against: the rule mero-js's
/// `cloudEnvironment` applies to the page's hostname, so the page's client and
/// its `connect-src` name the same mirror. Staging's under staging's apps
/// domain, production's on any other host.
fn attestation_mirror(host: &str) -> &'static str {
    let (name, _port) = host_parts(host);
    let staging = name
        .strip_suffix(STAGING_APPS_DOMAIN)
        .is_some_and(|rest| rest.ends_with('.'));
    if staging {
        STAGING_ATTESTATION_MIRROR
    } else {
        ATTESTATION_MIRROR
    }
}

/// A served page's content security policy: it talks to its own origin, its
/// attestation `mirror`, the cluster's nodes (`api_origins`) and the origins its
/// release recorded from `frontend.connect` (`connect`), and nothing else; it is
/// framed by its own origin and the websites in `framers` ([`frame_ancestors`]),
/// and by nothing else. A declared origin or website is written only if
/// [`is_connect_origin`] holds, so nothing but an origin ever reaches the
/// header, whatever a manifest or a setting said. With no `framers` the policy
/// is v1's, byte for byte.
fn page_csp(
    mirror: &str,
    api_origins: &[String],
    connect: &[String],
    framers: &[String],
) -> String {
    let mut csp = CSP_HEAD.to_owned();
    for site in framers.iter().filter(|s| is_connect_origin(s)) {
        csp.push(' ');
        csp.push_str(site);
    }
    csp.push_str(CSP_CONNECT);
    csp.push_str(&format!(" {mirror} {}", api_origins.join(" ")));
    for origin in connect.iter().filter(|o| is_connect_origin(o)) {
        csp.push(' ');
        csp.push_str(origin);
    }
    csp
}

/// The websites besides the page's own origin that may frame the frontend file
/// `file` (its path relative to the frontend root, as served): on an instance's
/// route (`instance`, the websites its owner named) when one of the release's
/// `embed` patterns names the file ([`embed_matches`]); never on the package's
/// own routes (`None`), whatever the release marks
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
fn frame_ancestors<'a>(
    instance: Option<&'a [String]>,
    embed: &[String],
    file: &str,
) -> &'a [String] {
    match instance {
        Some(sites) if embed.iter().any(|p| embed_matches(p, file)) => sites,
        _ => &[],
    }
}

const IMMUTABLE: &str = "public, max-age=31536000, immutable"; // a file's URL names its release
/// The package's well-known file, at the root of its host and of each instance's route.
const WELL_KNOWN: &str = "/.well-known/calimero.json";
const BASE32: &[u8; 32] = b"abcdefghijklmnopqrstuvwxyz234567";
const MAX_STRIPPED_SEGMENTS: usize = 16;
/// The longest query a redirect carries on to the release it names.
const MAX_REDIRECT_QUERY_BYTES: usize = 4096;
/// How many releases' frontends a node keeps open in memory.
const CACHED_FRONTENDS: usize = 32;
/// How many releases a node remembers shipping no frontend, so a request for
/// one does not fetch and verify its `.mpk` again.
const CACHED_ABSENT_FRONTENDS: usize = 4096;
/// Releases' `.mpk`s fetched and verified for their frontends at once,
/// node-wide: a frontend's URL needs no credential.
const FRONTEND_LOADS: usize = 4;

/// The DNS label of `package`'s origin: SHA-256 of a domain-separated name,
/// unpadded lowercase base32 (52 characters, as v1's).
#[must_use]
pub fn label(package: &str) -> String {
    base32(&calimero_identity::sha256(
        format!("calimero.app-host.v1\0{package}").as_bytes(),
    ))
}

/// The DNS label of `package`'s origin on cluster `cluster` (merod's
/// `--cluster`): SHA-256 of `calimero.app-host.cluster.v1`, a zero byte,
/// the cluster, a zero byte and the package, unpadded lowercase base32 (52
/// characters, shaped like [`label`]). A package deployed on several clusters
/// has one such host on each, so a front that routes by hostname alone (mdma's
/// resolver, which computes the same) sends it to the right cluster; on its
/// cluster it is the package's origin, as `{label}` is.
#[must_use]
pub fn cluster_label(cluster: &str, package: &str) -> String {
    base32(&calimero_identity::sha256(
        format!("calimero.app-host.cluster.v1\0{cluster}\0{package}").as_bytes(),
    ))
}

/// The DNS label of deployment `id`'s host (`system::deployment_id`, 32
/// lowercase hex characters): SHA-256 of `calimero.app-host.deployment.v1`,
/// a zero byte and the id, unpadded lowercase base32 (52 characters, shaped
/// like a package's [`label`]; its own prefix keeps the two apart). mdma
/// computes the same to route the host to the deployment's cluster.
#[must_use]
pub fn deployment_label(id: &str) -> String {
    base32(&calimero_identity::sha256(
        format!("calimero.app-host.deployment.v1\0{id}").as_bytes(),
    ))
}

/// Unpadded lowercase RFC 4648 base32.
fn base32(digest: &[u8]) -> String {
    let mut out = String::with_capacity(digest.len().div_ceil(5) * 8);
    let (mut acc, mut bits) = (0u16, 0u8);
    for &byte in digest {
        acc = (acc << 8) | u16::from(byte);
        bits += 8;
        while bits >= 5 {
            bits -= 5;
            out.push(char::from(BASE32[usize::from((acc >> bits) & 31)]));
        }
    }
    if bits > 0 {
        out.push(char::from(BASE32[usize::from((acc << (5 - bits)) & 31)]));
    }
    out
}

/// One release's frontend, verified.
pub struct Frontend {
    /// The entry's path, relative to the frontend root.
    entry: String,
    files: BTreeMap<String, Arc<[u8]>>,
    /// Each file's SHA-256 (lowercase hex), by the same path: what
    /// `GET /packages/{package}/{version}/frontend` answers, computed once at load
    /// so a public request never hashes a release again.
    digests: BTreeMap<String, String>,
}

impl Frontend {
    /// A frontend of `entry` and `files` (paths relative to the frontend root), with
    /// each file's digest.
    fn new(entry: String, files: BTreeMap<String, Arc<[u8]>>) -> Self {
        let digests = files
            .iter()
            .map(|(p, b)| (p.clone(), hex::encode(calimero_identity::sha256(b))))
            .collect();
        Self {
            entry,
            files,
            digests,
        }
    }

    /// The entry's path, relative to the frontend root.
    pub(crate) fn entry(&self) -> &str {
        &self.entry
    }

    /// Each file's path (relative to the frontend root), SHA-256 (hex) and size, by path.
    pub(crate) fn digests(&self) -> impl Iterator<Item = (&str, &str, u64)> {
        self.digests.iter().map(|(p, d)| {
            let size = self.files.get(p).map_or(0, |b| b.len() as u64);
            (p.as_str(), d.as_str(), size)
        })
    }
}

/// `(package, version)` -> (last use, the frontend, or `None` when the release
/// ships none).
type OpenFrontends = HashMap<(String, String), (u64, Option<Arc<Frontend>>)>;

/// `(package, version)` -> the lock its load in progress holds.
type LoadingFrontends = HashMap<(String, String), Weak<tokio::sync::Mutex<()>>>;

/// Frontends opened from their `.mpk`, newest use last, and the releases known
/// to ship none. One load runs per release at a time, and at most
/// `FRONTEND_LOADS` across releases.
pub struct FrontendCache {
    open: Mutex<OpenFrontends>,
    clock: std::sync::atomic::AtomicU64,
    /// The load of each release in progress, which a second request waits on.
    loading: Mutex<LoadingFrontends>,
    loads: Semaphore,
}

impl Default for FrontendCache {
    fn default() -> Self {
        Self {
            open: Mutex::default(),
            clock: std::sync::atomic::AtomicU64::default(),
            loading: Mutex::default(),
            loads: Semaphore::new(FRONTEND_LOADS),
        }
    }
}

impl FrontendCache {
    /// The cached answer for `key`: `Some(None)` for a release known to ship
    /// no frontend.
    fn get(&self, key: &(String, String)) -> Option<Option<Arc<Frontend>>> {
        let tick = self
            .clock
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let entry = open.get_mut(key)?;
        entry.0 = tick;
        Some(entry.1.clone())
    }

    /// Remember `f` for `key`; each kind evicts its own least recently used.
    fn put(&self, key: (String, String), f: Option<Arc<Frontend>>) {
        let tick = self
            .clock
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut open = self
            .open
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let cap = if f.is_some() {
            CACHED_FRONTENDS
        } else {
            CACHED_ABSENT_FRONTENDS
        };
        let same_kind = |v: &Option<Arc<Frontend>>| v.is_some() == f.is_some();
        if open.values().filter(|v| same_kind(&v.1)).count() >= cap {
            let oldest = open
                .iter()
                .filter(|(_, v)| same_kind(&v.1))
                .min_by_key(|(_, v)| v.0)
                .map(|(k, _)| k.clone());
            if let Some(k) = oldest {
                let _gone = open.remove(&k);
            }
        }
        let _prev = open.insert(key, (tick, f));
    }

    /// The lock a load of `key` holds, shared by every request for it.
    fn load_lock(&self, key: &(String, String)) -> Arc<tokio::sync::Mutex<()>> {
        let mut loading = self
            .loading
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(lock) = loading.get(key).and_then(Weak::upgrade) {
            return lock;
        }
        loading.retain(|_, lock| lock.strong_count() > 0);
        let lock = Arc::new(tokio::sync::Mutex::new(()));
        let _prev = loading.insert(key.clone(), Arc::downgrade(&lock));
        lock
    }

    /// `key`'s frontend from the cache, else from `load`, run once however
    /// many requests ask at the same time; a failed load is not remembered.
    async fn get_or_load<F, Fut>(
        &self,
        key: (String, String),
        load: F,
    ) -> Result<Option<Arc<Frontend>>, crate::error::ApiError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Option<Arc<Frontend>>, crate::error::ApiError>>,
    {
        if let Some(f) = self.get(&key) {
            return Ok(f);
        }
        let lock = self.load_lock(&key);
        let _loading = lock.lock().await;
        if let Some(f) = self.get(&key) {
            return Ok(f);
        }
        let _permit = self
            .loads
            .acquire()
            .await
            .map_err(|_| crate::error::ApiError::internal("frontend loads closed"))?;
        let f = load().await?;
        self.put(key, f.clone());
        Ok(f)
    }
}

impl Node {
    /// The package whose origin a `Host` header (`name[:port]`) names: a
    /// package's host or a deployment's.
    #[must_use]
    pub fn app_host_package(&self, host: &str) -> Option<String> {
        self.app_host_site(host).map(|s| s.package)
    }

    /// What a `Host` header (`name[:port]`) under the apps domain serves.
    #[must_use]
    pub fn app_host_site(&self, host: &str) -> Option<Site> {
        self.sys(|s| self.app_host_site_in(s, host))
    }

    /// [`Self::app_host_site`] on the state `s`.
    #[must_use]
    pub fn app_host_site_in(&self, s: &crate::system::SystemState, host: &str) -> Option<Site> {
        let domain = self.config.apps_domain.as_deref()?;
        let (name, _port) = host_parts(host);
        let label = name.strip_suffix(domain)?.strip_suffix('.')?;
        if let Some(package) = s.packages.app_names.get(label) {
            // A node's own address may be under the domain, and stays the node's.
            if self.is_api_host(&name) {
                return None;
            }
            return s.packages.records.contains_key(package).then(|| Site {
                package: package.clone(),
                deployment: None,
            });
        }
        if label.len() != HOST_LABEL_CHARS || label.contains('.') {
            return None;
        }
        {
            let cluster = self.config.cluster.as_str();
            if let Some(p) = s
                .packages
                .records
                .keys()
                .find(|p| self::label(p) == label || cluster_label(cluster, p) == label)
            {
                return Some(Site {
                    package: p.clone(),
                    deployment: None,
                });
            }
            let d = s
                .deployments
                .records
                .values()
                .find(|d| deployment_label(&d.id) == label)?;
            Some(Site {
                package: deployment_package(d)?.to_owned(),
                deployment: Some(d.id.clone()),
            })
        }
    }

    /// What a `Host` header names when it is a custom domain: the package
    /// whose manager registered its origin served ([`served_origin_of`]).
    /// Never a name under the apps domain (those are [`Self::app_host_site`]'s)
    /// nor a node's own API host, and only on a node that serves frontends.
    #[must_use]
    pub fn served_site(&self, host: &str) -> Option<Site> {
        let domain = self.config.apps_domain.as_deref()?;
        let (name, _port) = host_parts(host);
        if crate::origins::within(&name, domain) {
            return None;
        }
        let origin = served_origin_of(host)?;
        // The state first: the node's own API requests pass here too, and
        // almost never name a served origin.
        let package = self.sys(|s| s.served_origin(&origin).map(|o| o.package.clone()))?;
        if self.is_api_host(&name) {
            return None;
        }
        Some(Site {
            package,
            deployment: None,
        })
    }

    /// Whether `name` is the host of a node's API URL (this one's or a
    /// replica's): never a frontend's.
    pub(crate) fn is_api_host(&self, name: &str) -> bool {
        self.api_origins().iter().any(|o| {
            url::Url::parse(o)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
                .is_some_and(|h| h == name)
        })
    }

    /// Deployment `id`'s host, `{deployment_label}.{apps_domain}`, where the
    /// node serves frontends.
    #[must_use]
    pub fn deployment_host(&self, id: &str) -> Option<String> {
        let domain = self.config.apps_domain.as_deref()?;
        Some(format!("{}.{domain}", deployment_label(id)))
    }

    /// The package whose frontend origin `origin` (`scheme://host[:port]`) is:
    /// `https`, or `http` on a `localhost` apps domain.
    #[must_use]
    pub fn app_origin_package(&self, origin: &str) -> Option<String> {
        self.sys(|s| self.app_origin_site_in(s, origin))
            .map(|s| s.package)
    }

    /// What the frontend origin `origin` serves on the state `s`, as
    /// [`Self::app_origin_package`] reads it.
    #[must_use]
    pub fn app_origin_site_in(&self, s: &crate::system::SystemState, origin: &str) -> Option<Site> {
        let domain = self.config.apps_domain.as_deref()?;
        let local = domain == "localhost" || domain.ends_with(".localhost");
        let host = origin
            .strip_prefix("https://")
            .or_else(|| origin.strip_prefix("http://").filter(|_| local))?;
        if host.contains('/') {
            return None;
        }
        self.app_host_site_in(s, host)
    }

    /// `package@version`'s frontend, verified; `None` when it ships none.
    pub(crate) async fn frontend(
        &self,
        package: &str,
        version: &str,
    ) -> Result<Option<Arc<Frontend>>, crate::error::ApiError> {
        // A release the fleet does not have is answered from state, never
        // cached, so made-up versions do not crowd out real ones.
        let Some(v) = self.sys(|s| {
            s.packages
                .records
                .get(package)?
                .versions
                .get(version)
                .cloned()
        }) else {
            return Ok(None);
        };
        let key = (package.to_owned(), version.to_owned());
        self.frontends
            .get_or_load(key, || async {
                let mpk = self.release_mpk(package, &v).await?;
                let (bundle, _wasm, _recipes) = crate::packages::verify(Arc::clone(&mpk)).await?;
                let Some(entry) = bundle.manifest().frontend.as_ref().map(|f| f.entry.clone())
                else {
                    return Ok(None);
                };
                let contents = bundle
                    .contents()
                    .map_err(|e| crate::error::ApiError::internal(&format!("{e:#}")))?;
                let strip = |p: &str| p.strip_prefix(FRONTEND_ROOT).unwrap_or(p).to_owned();
                Ok(Some(Arc::new(Frontend::new(
                    strip(&entry),
                    contents
                        .frontend
                        .into_iter()
                        .map(|(p, b)| (strip(&p), b))
                        .collect(),
                ))))
            })
            .await
    }

    /// Every node's API origin, for the page's `connect-src`.
    pub(crate) fn api_origins(&self) -> Vec<String> {
        let mut out: Vec<String> = self.sys(|s| {
            s.replica_nodes()
                .filter_map(|n| origin_of(&n.addr))
                .collect()
        });
        out.extend(origin_of(&self.config.public_url));
        out.sort();
        out.dedup();
        out
    }
}

/// A `Host` header's name, lowercase without a trailing dot, and its port
/// when it has a numeric one.
fn host_parts(host: &str) -> (String, Option<&str>) {
    let (name, port) = match host.rsplit_once(':') {
        Some((h, port)) if port.bytes().all(|c| c.is_ascii_digit()) => {
            (h, Some(port).filter(|p| !p.is_empty()))
        }
        _ => (host, None),
    };
    let mut name = name.to_ascii_lowercase();
    if name.ends_with('.') {
        let _dot = name.pop();
    }
    (name, port)
}

/// The origin a browser names on a page whose `Host` header is `host`, when
/// the cluster may serve a custom domain there: `https://{name}` (TLS ended in
/// front of merod, on 443), or `http://{name}:{port}` for a `localhost` name
/// (`merod local`). Anything else (another port, a bracketed address) names
/// none.
#[must_use]
pub fn served_origin_of(host: &str) -> Option<String> {
    let (name, port) = host_parts(host);
    if name.is_empty() || name.contains(['[', ']', '/', '@']) {
        return None;
    }
    let local = name == "localhost" || name.ends_with(".localhost");
    match (local, port) {
        (true, Some(port)) => Some(format!("http://{name}:{port}")),
        (false, None | Some("443")) => Some(format!("https://{name}")),
        _ => None,
    }
}

fn origin_of(url: &str) -> Option<String> {
    let u = url::Url::parse(url).ok()?;
    let origin = u.origin().ascii_serialization();
    (origin != "null").then_some(origin)
}

/// The outermost layer: a request for an app's origin is answered here and
/// never reaches the node's routes, CORS or the sealed channel.
pub async fn layer(State(node): State<Arc<Node>>, req: Request, next: Next) -> Response {
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .map(str::to_owned);
    let Some(host) = host else {
        return next.run(req).await;
    };
    if node.config.apps_domain.is_none() {
        return next.run(req).await;
    }
    let site = node
        .app_host_site(&host)
        .or_else(|| node.served_site(&host));
    match site {
        Some(site) => {
            // The page's bytes, under whoever the request names (`usage::egress`).
            let payer = crate::usage::egress::frontend_payer(
                &node,
                &site.package,
                site.deployment.as_deref(),
                req.uri().path(),
                req.uri().query().unwrap_or_default(),
            );
            let response = serve(&node, &site, req).await;
            match payer {
                Some((key, billed)) => {
                    let bytes = node.usage.egress(
                        &key,
                        &billed,
                        crate::usage::egress::Via::Frontend,
                        response.status().as_u16(),
                    );
                    crate::usage::egress::counted(response, bytes)
                }
                None => response,
            }
        }
        None if looks_like_app_host(&node, &host) => StatusCode::NOT_FOUND.into_response(),
        None => next.run(req).await,
    }
}

/// A host under the apps domain that is no package's: answered 404 here, so
/// it never reaches the node's routes either. A node's own API host may be
/// under it, and is the node's.
fn looks_like_app_host(node: &Node, host: &str) -> bool {
    let Some(domain) = node.config.apps_domain.as_deref() else {
        return false;
    };
    let (name, _port) = host_parts(host);
    name.strip_suffix(domain)
        .is_some_and(|rest| rest.ends_with('.'))
        && !node.is_api_host(&name)
}

/// The package's well-known file ([`WELL_KNOWN`]), as the module's doc lists its fields.
fn well_known(
    node: &Node,
    package: &str,
    own: Option<&str>,
    versions: &[String],
) -> serde_json::Value {
    let mut deployments: Vec<serde_json::Value> = node.sys(|s| {
        s.deployments
            .records
            .values()
            .flat_map(|d| {
                d.apps
                    .iter()
                    .filter(|(_, o)| o.package == package)
                    .map(move |(app, o)| {
                        serde_json::json!({
                            "id": d.id, "name": d.name, "app": app, "version": o.version,
                        })
                    })
            })
            .collect()
    });
    // A deployment's host names its own deployment first.
    deployments.sort_by_key(|d| own.is_none_or(|own| d["id"] != own));
    let mut body = serde_json::json!({
        "package": package,
        "cluster": node.config.cluster,
        "deployment": own,
        "versions": versions,
        "deployments": deployments,
        "api": node.api_origins(),
    });
    // The pages each release marks as ones other websites may frame
    // (`PackageVersion::frontend_embed`), left out while none marks any.
    let embed: serde_json::Map<String, serde_json::Value> = node.sys(|s| {
        s.packages
            .records
            .get(package)
            .into_iter()
            .flat_map(|p| p.versions.values())
            .filter(|v| !v.frontend_embed.is_empty())
            .map(|v| (v.version.clone(), serde_json::json!(v.frontend_embed)))
            .collect()
    });
    if !embed.is_empty() {
        body["embed"] = serde_json::Value::Object(embed);
    }
    body
}

/// A well-known file's response: never cached, as it changes with the cluster's state.
fn well_known_response(body: serde_json::Value) -> Response {
    (
        [
            (header::CONTENT_TYPE, "application/json"),
            (header::CACHE_CONTROL, "no-cache"),
        ],
        body.to_string(),
    )
        .into_response()
}

async fn serve(node: &Node, site: &Site, req: Request) -> Response {
    let package = site.package.as_str();
    let own = site.deployment.as_deref();
    if req.method() != Method::GET && req.method() != Method::HEAD {
        return StatusCode::NOT_FOUND.into_response();
    }
    let path = req.uri().path().to_owned();
    let head = req.method() == Method::HEAD;
    let host = req
        .headers()
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .unwrap_or_default()
        .to_owned();
    let wants_html = req
        .headers()
        .get(header::ACCEPT)
        .and_then(|a| a.to_str().ok())
        .is_some_and(|a| a.contains("text/html"));
    let versions: Vec<String> = node.sys(|s| {
        let mut v: Vec<String> = s
            .packages
            .records
            .get(package)
            .map(|p| p.versions.keys().cloned().collect())
            .unwrap_or_default();
        v.sort_by(|a, b| compare_versions(a, b));
        v
    });
    if path == WELL_KNOWN {
        return well_known_response(well_known(node, package, own, &versions));
    }
    let Some(latest) = versions.last() else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let rest = path.trim_start_matches('/');
    let redirect = if let (Some(id), "") = (own, rest) {
        // A deployment's host opens where `/d/{deployment}/` does.
        Some(pinned(node, |s| offered_release(s, package, &format!("{id}/"))).await)
    } else if rest.is_empty() {
        Some(Ok(Some(format!("/{latest}/"))))
    } else if let Some(tail) = rest.strip_prefix("app/") {
        if let Some(served) =
            serve_instance(node, site, &versions, (head, &host), tail, wants_html).await
        {
            return served;
        }
        Some(pinned(node, |s| instance_release(s, node, package, tail)).await)
    } else if let Some(tail) = rest.strip_prefix("d/") {
        // A deployment's host knows its own deployment only.
        let mine = own.is_none_or(|id| tail.split('/').next() == Some(id));
        if mine {
            Some(pinned(node, |s| offered_release(s, package, tail)).await)
        } else {
            Some(Ok(None))
        }
    } else {
        None
    };
    match redirect {
        Some(Ok(Some(location))) => {
            let query = req.uri().query().unwrap_or_default();
            if query.len() > MAX_REDIRECT_QUERY_BYTES {
                return StatusCode::URI_TOO_LONG.into_response();
            }
            let location = with_query(location, query);
            return (StatusCode::FOUND, [(header::LOCATION, location)]).into_response();
        }
        Some(Ok(None)) => return StatusCode::NOT_FOUND.into_response(),
        Some(Err(e)) => return e.into_response(),
        None => {}
    }
    let (version, file) = rest.split_once('/').unwrap_or((rest, ""));
    if !versions.iter().any(|v| v == version) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (connect, embed) = release_lists(node, package, version);
    let frontend = match node.frontend(package, version).await {
        Ok(Some(f)) => f,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(e) => return e.into_response(),
    };
    let Some((name, entry_served)) = resolve(&frontend, file, wants_html) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // This is the package's route (`/{version}/{path}`), which no other website frames.
    let framers = frame_ancestors(None, &embed, &name);
    let caching = if entry_served {
        Caching::Entry
    } else {
        Caching::Release
    };
    file_response(
        node,
        (head, &host),
        &frontend,
        &name,
        &connect,
        framers,
        caching,
    )
}

/// The origins and pages the installed release `version` of `package` recorded from its
/// signed manifest (`PackageVersion::frontend_connect`, `frontend_embed`), the same lists
/// every node's update check reads.
fn release_lists(node: &Node, package: &str, version: &str) -> (Vec<String>, Vec<String>) {
    node.sys(|s| {
        s.packages
            .records
            .get(package)?
            .versions
            .get(version)
            .map(|v| (v.frontend_connect.clone(), v.frontend_embed.clone()))
    })
    .unwrap_or_default()
}

/// How a served file may be cached.
#[derive(Clone, Copy)]
enum Caching {
    /// A release's own file on the package's route, whose URL names its release: for a year.
    Release,
    /// The entry standing in for a client route: revalidated, and varying with `Accept`.
    Entry,
    /// A file on an instance's route, whose URL names no release and whose framing its
    /// owner may change: revalidated (and varying with `Accept` for the entry).
    Instance { entry_served: bool },
}

/// The frontend file `name` of `frontend` for a request (`head`: no body) to `Host` `host`,
/// under the page's policy ([`page_csp`]) with `connect` and the websites that may frame it
/// (`framers`).
fn file_response(
    node: &Node,
    (head, host): (bool, &str),
    frontend: &Frontend,
    name: &str,
    connect: &[String],
    framers: &[String],
    caching: Caching,
) -> Response {
    let Some(bytes) = frontend.files.get(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(mime) = mime_type(name) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let csp = page_csp(
        attestation_mirror(host),
        &node.api_origins(),
        connect,
        framers,
    );
    let mut resp = if head {
        Response::new(Body::empty())
    } else {
        Response::new(Body::from(bytes.to_vec()))
    };
    let h = resp.headers_mut();
    let set = |h: &mut axum::http::HeaderMap, k: header::HeaderName, v: &str| {
        if let Ok(v) = HeaderValue::from_str(v) {
            let _prev = h.insert(k, v);
        }
    };
    set(h, header::CONTENT_TYPE, mime);
    set(h, header::CONTENT_SECURITY_POLICY, &csp);
    set(h, header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    set(h, header::REFERRER_POLICY, "no-referrer");
    match caching {
        Caching::Release => set(h, header::CACHE_CONTROL, IMMUTABLE),
        Caching::Entry | Caching::Instance { entry_served: true } => {
            set(h, header::CACHE_CONTROL, "no-cache");
            set(h, header::VARY, "Accept");
        }
        Caching::Instance {
            entry_served: false,
        } => set(h, header::CACHE_CONTROL, "no-cache"),
    }
    resp
}

/// Where an instance's pages may be framed: the release it runs (`version`), the pages that
/// release marks (`embed`) and the origins it connects to (`connect`), and the websites its
/// owner named (`sites`), never empty.
struct InstanceFraming {
    version: String,
    connect: Vec<String>,
    embed: Vec<String>,
    sites: Vec<String>,
}

/// Instance `app` of `package`'s framing ([`InstanceFraming`]): `None` unless all three
/// parties agree that some page of it may be framed: the release it runs marks pages
/// (`frontend.embed`), its owner named websites (`AppRecord::embed_sites`) and its
/// organization allows embedding (`Org::allow_embedding`, read from the organization's own
/// shard)
/// ([Pages other websites may frame](https://calimero-network.github.io/core/build/guides/frontends/#pages-other-websites-may-frame)).
fn instance_framing(node: &Node, package: &str, app: &str) -> Option<InstanceFraming> {
    let (version, sites, org) = node.sys(|s| {
        let a = s.apps.records.get(&node.canonical_app_id(app))?;
        if a.embed_sites.is_empty() {
            return None;
        }
        let version = instance_version(s, a, package)?;
        Some((version, a.embed_sites.clone(), a.org.clone()))
    })?;
    let (connect, embed) = release_lists(node, package, &version);
    let allowed = node.sys_org(&org, |s| {
        s.orgs.records.get(&org).is_some_and(|o| o.allow_embedding)
    });
    (allowed && !embed.is_empty()).then_some(InstanceFraming {
        version,
        connect,
        embed,
        sites,
    })
}

/// What an instance's route (`/app/{app}/{file}`, `tail` being `{app}/{file}`) answers itself
/// rather than redirecting to the release it runs: its well-known file (the package's, with
/// `app` and the websites that may frame its pages, `embedSites`, left out while none may),
/// and a file its release marks for framing while websites may frame it, served at this URL
/// with `frame-ancestors 'self' <the owner's websites>`: the browser checks the policy of the
/// response it frames, which a redirect would leave on the package's route. `None` for
/// everything else, which redirects as it always did: an unmarked file a framed page loads
/// (`assets/app.js`) reaches its release that way, as a redirect of a subresource is
/// followed, while an unmarked page navigated to inside the frame lands on the package's
/// route and is refused there.
async fn serve_instance(
    node: &Node,
    site: &Site,
    versions: &[String],
    request: (bool, &str),
    tail: &str,
    wants_html: bool,
) -> Option<Response> {
    let package = site.package.as_str();
    let (app, file) = tail.split_once('/').unwrap_or((tail, ""));
    if file == WELL_KNOWN.trim_start_matches('/') {
        let id = node.canonical_app_id(app);
        let runs = node.sys(|s| {
            s.apps
                .records
                .get(&id)
                .and_then(|a| instance_version(s, a, package))
        });
        runs?;
        let mut body = well_known(node, package, site.deployment.as_deref(), versions);
        body["app"] = serde_json::json!(id);
        if let Some(framing) = instance_framing(node, package, app) {
            body["embedSites"] = serde_json::json!(framing.sites);
        }
        return Some(well_known_response(body));
    }
    let framing = instance_framing(node, package, app)?;
    let frontend = node.frontend(package, &framing.version).await.ok()??;
    let (name, entry_served) = resolve(&frontend, file, wants_html)?;
    let framers = frame_ancestors(Some(&framing.sites), &framing.embed, &name);
    if framers.is_empty() {
        return None;
    }
    Some(file_response(
        node,
        request,
        &frontend,
        &name,
        &framing.connect,
        framers,
        Caching::Instance { entry_served },
    ))
}

/// Where a pinned path (`/app/...`, `/d/...`) redirects, from this node's
/// state, or, when that names nothing, from state caught up with the log.
async fn pinned(
    node: &Node,
    find: impl Fn(&SystemState) -> Option<String>,
) -> Result<Option<String>, ApiError> {
    if let Some(found) = node.sys(&find) {
        return Ok(Some(found));
    }
    crate::node::require_caught_up(node.sys_fresh().await)?;
    Ok(node.sys(&find))
}

/// `location` with the request's `query` appended (after a query of its
/// own); an empty one adds nothing.
fn with_query(location: String, query: &str) -> String {
    if query.is_empty() {
        return location;
    }
    let sep = if location.contains('?') { '&' } else { '?' };
    format!("{location}{sep}{query}")
}

/// `{app}/{tail}`: `/{version}/{tail}` of the release of `package` that
/// instance runs (`AppRecord::release`): its frontend works with that
/// release's backend only, so never simply the newest. A record from before
/// names none: then the newest release shipping the WASM it runs (releases
/// may share one).
fn instance_release(s: &SystemState, node: &Node, package: &str, rest: &str) -> Option<String> {
    let (app, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let a = s.apps.records.get(&node.canonical_app_id(app))?;
    let version = instance_version(s, a, package)?;
    Some(format!("/{version}/{tail}"))
}

/// The installed release of `package` instance `a` runs, as [`instance_release`] finds it.
fn instance_version(s: &SystemState, a: &AppRecord, package: &str) -> Option<String> {
    if let Some(r) = &a.release {
        let installed = s
            .packages
            .records
            .get(package)
            .is_some_and(|p| p.versions.contains_key(&r.version));
        return (r.package == package && installed).then(|| r.version.clone());
    }
    s.packages
        .records
        .get(package)?
        .versions
        .values()
        .filter(|v| v.app_parts().values().any(|h| *h == a.bundle))
        .map(|v| v.version.clone())
        .max_by(|a, b| compare_versions(a, b))
}

/// `{deployment}/{tail}`: `/{version}/{tail}?deployment={id}`, the installed
/// release of `package` the deployment offers (the newest of several).
fn offered_release(s: &SystemState, package: &str, rest: &str) -> Option<String> {
    let (id, tail) = rest.split_once('/').unwrap_or((rest, ""));
    let d = s.deployments.records.get(id)?;
    let version = d
        .apps
        .values()
        .filter(|o| o.package == package && s.offered_release(o).is_some())
        .map(|o| o.version.as_str())
        .max_by(|a, b| compare_versions(a, b))?;
    Some(format!("/{version}/{tail}?deployment={}", d.id))
}

/// Which file `file` (the path after `/{version}/`) answers with, and
/// whether it is the entry standing in for a client route.
fn resolve(f: &Frontend, file: &str, wants_html: bool) -> Option<(String, bool)> {
    if file.is_empty() {
        return Some((f.entry.clone(), false));
    }
    if f.files.contains_key(file) {
        return Some((file.to_owned(), false));
    }
    if file.ends_with('/') {
        let index = format!("{file}index.html");
        if f.files.contains_key(&index) {
            return Some((index, false));
        }
    }
    let last = file.rsplit('/').next().unwrap_or(file);
    if wants_html && !last.contains('.') {
        return Some((f.entry.clone(), true));
    }
    let segments: Vec<&str> = file.split('/').collect();
    for drop in 1..segments.len().min(MAX_STRIPPED_SEGMENTS + 1) {
        let tail = segments[drop..].join("/");
        if f.files.contains_key(&tail) {
            return Some((tail, false));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site() -> Frontend {
        Frontend::new(
            "index.html".into(),
            [
                ("index.html".to_owned(), Arc::from(&b"<html>"[..])),
                ("assets/app.js".to_owned(), Arc::from(&b"js"[..])),
            ]
            .into_iter()
            .collect(),
        )
    }

    /// A release that ships no frontend is loaded once, however many requests
    /// ask for it at once or after: the answer is remembered.
    #[tokio::test]
    async fn a_release_without_a_frontend_is_loaded_once() {
        let cache = FrontendCache::default();
        let loads = std::sync::atomic::AtomicUsize::new(0);
        let key = ("kv".to_owned(), "1.0.0".to_owned());
        let ask = || {
            cache.get_or_load(key.clone(), || async {
                let _n = loads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
                Ok(None)
            })
        };
        let answers = futures_util::future::join_all((0..16).map(|_| ask())).await;
        assert!(answers.iter().all(|a| matches!(a, Ok(None))));
        assert!(matches!(ask().await, Ok(None)));
        assert_eq!(loads.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    /// Loads of different releases run at most `FRONTEND_LOADS` at a time.
    #[tokio::test]
    async fn frontend_loads_are_bounded_node_wide() {
        let cache = FrontendCache::default();
        let running = std::sync::atomic::AtomicUsize::new(0);
        let most = std::sync::atomic::AtomicUsize::new(0);
        let answers = futures_util::future::join_all((0..16).map(|i| {
            cache.get_or_load(("kv".to_owned(), format!("1.0.{i}")), || async {
                let now = running.fetch_add(1, std::sync::atomic::Ordering::SeqCst) + 1;
                let _prev = most.fetch_max(now, std::sync::atomic::Ordering::SeqCst);
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
                let _prev = running.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
                Ok(Some(Arc::new(site())))
            })
        }))
        .await;
        assert!(answers.iter().all(|a| matches!(a, Ok(Some(_)))));
        assert_eq!(
            most.load(std::sync::atomic::Ordering::SeqCst),
            FRONTEND_LOADS
        );
    }

    /// A served page verifies the node before it signs anyone in, and on a TDX
    /// node that means fetching the release's signed measurements and Intel's
    /// collateral from the attestation mirror. Without the mirror in
    /// `connect-src` the browser blocks both and no one can sign in (Safari:
    /// "Load failed"); `merod local`'s mock quotes never fetch, so no e2e test
    /// saw it.
    #[test]
    fn a_served_page_may_reach_the_cluster_and_the_attestation_mirror() {
        let origins = vec![
            "https://n1.example.com".to_owned(),
            "https://n2.example.com".to_owned(),
        ];
        let csp = page_csp(ATTESTATION_MIRROR, &origins, &[], &[]);
        let connect = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("connect-src "))
            .expect("a connect-src directive");
        let sources: Vec<&str> = connect.split_whitespace().skip(1).collect();
        assert_eq!(
            sources,
            [
                "'self'",
                ATTESTATION_MIRROR,
                "https://n1.example.com",
                "https://n2.example.com"
            ],
            "{csp}"
        );
        assert!(csp.starts_with("default-src 'self';"), "{csp}");
    }

    /// A page plays audio and video it holds in memory (a recording fetched
    /// from the node's blobs, a file the person picked) through a `blob:` URL,
    /// and short sounds its build inlined as `data:` URLs. Without `media-src`
    /// the browser falls back to `default-src 'self'` and refuses both.
    #[test]
    fn a_served_page_may_play_media_it_holds() {
        let csp = page_csp(ATTESTATION_MIRROR, &[], &[], &[]);
        let media = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("media-src "))
            .expect("a media-src directive");
        assert_eq!(media, "media-src 'self' data: blob:", "{csp}");
    }

    /// A release's page reaches the origins its signed manifest declares
    /// (`frontend.connect`), after the cluster's, and only well-formed ones: a
    /// value that is not an origin never reaches the header, so it cannot add a
    /// directive.
    #[test]
    fn a_page_connects_to_what_its_release_declares_and_nothing_else() {
        let declared = vec![
            "https://models.example.com".to_owned(),
            "https://*.cdn.example.net".to_owned(),
            "https://evil.example; script-src *".to_owned(),
        ];
        let csp = page_csp(
            ATTESTATION_MIRROR,
            &["https://n1.example.com".to_owned()],
            &declared,
            &[],
        );
        let connect = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("connect-src "))
            .expect("a connect-src directive");
        assert_eq!(
            connect.split_whitespace().skip(1).collect::<Vec<_>>(),
            [
                "'self'",
                ATTESTATION_MIRROR,
                "https://n1.example.com",
                "https://models.example.com",
                "https://*.cdn.example.net"
            ],
            "{csp}"
        );
        assert!(!csp.contains("evil"), "{csp}");
        assert_eq!(csp.matches("script-src").count(), 1, "{csp}");
        // A release that declares nothing is served exactly as before.
        assert_eq!(page_csp(ATTESTATION_MIRROR, &[], &[], &[]), V1_CSP);
    }

    /// v1's policy as served with no cluster origins, byte for byte.
    const V1_CSP: &str = "default-src 'self'; script-src 'self' 'wasm-unsafe-eval'; img-src 'self' data: blob:; media-src 'self' data: blob:; font-src 'self' data:; style-src 'self' 'unsafe-inline'; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'self'; connect-src 'self' https://cloud.calimero.network ";

    /// A page the release marks for framing is framed, on an instance's route, by the
    /// websites its owner named, and only well-formed ones; any other page, the package's
    /// own route and an instance whose owner named none keep v1's `frame-ancestors 'self'`.
    #[test]
    fn only_a_marked_page_on_an_instance_route_is_framed_by_its_owners_sites() {
        let embed = ["widget/*".to_owned(), "book.html".to_owned()];
        let sites = [
            "https://shop.example.com".to_owned(),
            "https://evil.example; script-src *".to_owned(),
        ];
        let framed = |instance: Option<&[String]>, file: &str| {
            page_csp(
                ATTESTATION_MIRROR,
                &[],
                &[],
                frame_ancestors(instance, &embed, file),
            )
        };
        let csp = framed(Some(&sites), "widget/index.html");
        let ancestors = csp
            .split(';')
            .map(str::trim)
            .find(|d| d.starts_with("frame-ancestors "))
            .expect("a frame-ancestors directive");
        assert_eq!(
            ancestors, "frame-ancestors 'self' https://shop.example.com",
            "{csp}"
        );
        assert!(!csp.contains("evil"), "{csp}");
        assert_eq!(
            csp,
            V1_CSP.replace(
                "frame-ancestors 'self';",
                "frame-ancestors 'self' https://shop.example.com;"
            )
        );
        assert_eq!(framed(Some(&sites), "book.html"), csp);
        // Not marked, the package's route, or no websites named: v1's policy.
        assert_eq!(framed(Some(&sites), "index.html"), V1_CSP);
        assert_eq!(framed(Some(&sites), "widgets/index.html"), V1_CSP);
        assert_eq!(framed(None, "widget/index.html"), V1_CSP);
        assert_eq!(framed(Some(&[]), "widget/index.html"), V1_CSP);
    }

    /// mero-js on a page under staging's apps domain fetches staging's mirror
    /// (`cloudEnvironment`), so that page's `connect-src` names staging's: with
    /// production's there, the browser blocked every staging page's release
    /// fetch and the page never got past checking its node. Any other host,
    /// including one that only contains staging's domain, keeps production's.
    #[test]
    fn a_page_attests_against_its_own_clouds_mirror() {
        let staging = [
            "kv.apps.relay.staging.cloud.calimero.network",
            "Kv.Apps.Relay.Staging.Cloud.Calimero.Network.:443",
            "abc.def.apps.relay.staging.cloud.calimero.network",
        ];
        for host in staging {
            assert_eq!(
                attestation_mirror(host),
                STAGING_ATTESTATION_MIRROR,
                "{host}"
            );
        }
        let production = [
            "kv.apps.calimero.network",
            "apps.relay.staging.cloud.calimero.network",
            "kv.evilapps.relay.staging.cloud.calimero.network",
            "kv.apps.relay.staging.cloud.calimero.network.example.com",
            "localhost:2428",
            "",
        ];
        for host in production {
            assert_eq!(attestation_mirror(host), ATTESTATION_MIRROR, "{host}");
        }
    }

    /// The mirrors here are copies of mero-js's: if the two drift, a page's
    /// client fetches a mirror its `connect-src` refuses and never verifies
    /// its node.
    #[test]
    fn the_mirrors_match_mero_js() {
        let directory = include_str!("../../../sdks/clients/mero-js/src/runtime/directory.ts");
        let release = include_str!("../../../sdks/clients/mero-js/src/sealed/release.ts");
        for line in [
            format!("cloudUrl: '{STAGING_ATTESTATION_MIRROR}'"),
            format!("appsDomain: '{STAGING_APPS_DOMAIN}'"),
            "cloudUrl: DEFAULT_RELEASE_MIRROR".to_owned(),
        ] {
            assert!(directory.contains(&line), "directory.ts lacks `{line}`");
        }
        let production = format!("export const DEFAULT_RELEASE_MIRROR = '{ATTESTATION_MIRROR}';");
        assert!(
            release.contains(&production),
            "release.ts lacks `{production}`"
        );
    }

    #[test]
    fn files_client_routes_and_relative_tails_resolve_like_v1() {
        let f = site();
        assert_eq!(resolve(&f, "", false), Some(("index.html".into(), false)));
        assert_eq!(
            resolve(&f, "assets/app.js", false),
            Some(("assets/app.js".into(), false))
        );
        // A single-page app's route, reloaded.
        assert_eq!(
            resolve(&f, "docs/42", true),
            Some(("index.html".into(), true))
        );
        assert_eq!(
            resolve(&f, "docs/42", false),
            None,
            "not for a non-HTML request"
        );
        // A deep link's relative asset.
        assert_eq!(
            resolve(&f, "docs/42/assets/app.js", false),
            Some(("assets/app.js".into(), false))
        );
        assert_eq!(resolve(&f, "missing.js", true), None);
    }

    /// A multi-page frontend's directory serves its own `index.html`; an
    /// entry that redirects to `console/` would otherwise get itself back and
    /// loop (`console/console/...`).
    #[test]
    fn a_directory_path_serves_its_own_index() {
        let f = Frontend::new(
            "index.html".into(),
            [
                ("index.html".to_owned(), Arc::from(&b"<html>"[..])),
                ("console/index.html".to_owned(), Arc::from(&b"<html>"[..])),
            ]
            .into_iter()
            .collect(),
        );
        assert_eq!(
            resolve(&f, "console/", true),
            Some(("console/index.html".into(), false))
        );
        assert_eq!(
            resolve(&f, "console/", false),
            Some(("console/index.html".into(), false))
        );
        // A directory with no index of its own is still a client route.
        assert_eq!(
            resolve(&f, "docs/", true),
            Some(("index.html".into(), true))
        );
    }

    #[test]
    fn labels_are_v1_shaped_and_per_package() {
        let a = label("com.calimero.kv");
        assert_eq!(a.len(), 52);
        assert!(a.bytes().all(|c| BASE32.contains(&c)));
        assert_ne!(a, label("com.calimero.chat"));
        assert_eq!(a, "7pysax5oylhat255idekdoknnceibzxygvjbceej2umvlmpwx2aa");
    }

    /// A custom domain's `Host` maps to the one origin a browser on it names:
    /// `https` on 443 (the port is never sent there), `http` with its port on
    /// a `localhost` name; anything else to none, so a request on another
    /// port never reaches a custom domain's site.
    #[test]
    fn a_custom_domains_host_names_one_origin() {
        for (host, origin) in [
            ("kv.example.com", Some("https://kv.example.com")),
            ("KV.Example.com.", Some("https://kv.example.com")),
            ("kv.example.com:443", Some("https://kv.example.com")),
            ("kv.example.com:8443", None),
            ("kv.localhost:2501", Some("http://kv.localhost:2501")),
            ("kv.localhost", None),
            ("[::1]:443", None),
            ("", None),
        ] {
            assert_eq!(served_origin_of(host).as_deref(), origin, "{host}");
        }
        assert_eq!(
            host_parts("Kv.Example.com.:2501"),
            ("kv.example.com".to_owned(), Some("2501"))
        );
        assert_eq!(
            host_parts("kv.example.com:"),
            ("kv.example.com".to_owned(), None)
        );
    }

    /// The value mdma's resolver pins too, computed once with Python's
    /// `hashlib` and `base64`.
    #[test]
    fn cluster_labels_match_the_resolvers_vector() {
        let c = cluster_label("eu-shared-1", "com.calimero.kv");
        assert_eq!(c, "zqcnu7vlgoxqnu6ar6awxsbcclqru6ry4ygt3bou7tqpimvx25va");
        assert_ne!(c, cluster_label("eu-shared-2", "com.calimero.kv"));
        assert_ne!(c, label("com.calimero.kv"));
    }

    /// The value mdma computes too (its resolver routes the host).
    #[test]
    fn deployment_labels_are_shaped_like_package_labels_and_apart_from_them() {
        let id = "0123456789abcdef0123456789abcdef";
        let d = deployment_label(id);
        assert_eq!(d, "lprfchrsznkwfwiu7gfovvcywyujxdza3rentyjkivnw6cxescca");
        assert_eq!(d.len(), 52);
        assert_ne!(d, label(id), "domain-separated from a package of that name");
        assert_ne!(d, deployment_label("fedcba9876543210fedcba9876543210"));
    }
}
