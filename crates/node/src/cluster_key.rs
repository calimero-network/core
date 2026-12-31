//! The cluster key K_c: what the cluster's data is sealed under, the same on
//! every node of the cluster whatever mero-tee release it runs.
//!
//! K_r (`kms.rs`) comes from the mero-kms of the node's own release, and each
//! release has a KMS cluster with a root of its own, so K_r changes at every
//! release upgrade (mero-tee `docs/design/gcp-tdx-kms.md`, "Lifecycle"). What
//! nodes share or keep across releases is therefore keyed by K_c, never by K_r:
//! the store and its snapshots (streamed to peers as sealed), backups, the
//! app's TEE and member keys (`backup::tee_key`, `backup::member_key`), the
//! component cache's MAC and the peers' cluster secret.
//!
//! - The founding node (`--bootstrap`) makes a new K_c. A
//!   node founding a cluster again from its backups (`--restore-from`) takes the
//!   cluster's own K_c from the copy kept there for its release
//!   (`backup::cluster_key_from`).
//! - A node founds a cluster only on an empty data directory, with the K_c it
//!   takes there ([`ClusterKey::founds`]). With `--bootstrap` on any other one it
//!   starts only if the system group in its store is formed, so a node that was
//!   given K_c founds nothing. How it founds is a row in its store ([`Founding`]),
//!   which says where its K_c came from, whatever options a later start has:
//!   only a node that made K_c for a new cluster writes a genesis.
//! - Every node keeps K_c wrapped under its own K_r ([`FILE`] in the data
//!   directory) and unwraps it at each start; a K_r that does not open it (the
//!   same disk booted on another release's KMS) stops the node.
//! - A node starting on an empty data directory without `--bootstrap` serves
//!   only `/health`, `/attestation` and the delivery route meanwhile, and asks
//!   its `--peers` for K_c (`POST /internal/cluster-key`, [`Request`]). A peer
//!   never answers with the key: it delivers it ([`deliver`]) to the address
//!   the cluster has for that node id ([`recipient_addr`]: registered with
//!   `/ops/nodes`, else in the system group's membership; the peer's own
//!   `--peers` only before genesis, while the founding nodes ask the founder),
//!   inside a sealed channel to the key the TD there
//!   attests under the peer policy. So the key reaches only a genuine TD at an
//!   address the operator chose, which is the bar mero-kms's shared disk
//!   identity sets for K_r, and only if the release it attests may hold every
//!   app's data (`Node::may_give_cluster_key`), since K_c opens all of it;
//!   before genesis, only if it is the peer's own release. The delivery carries
//!   the request's random token, which travelled only inside the sealed channel
//!   to an attested peer, so the waiting node takes K_c from that peer alone.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::extract::{Query, State};
use axum::http::StatusCode;
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine as _;
use eyre::{bail, WrapErr};
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_256_GCM, NONCE_LEN};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tracing::{info, warn};

use crate::attest::{report_data, AttestationDoc, HttpAttestor, Quoter};
use crate::error::ApiError;
use crate::system::SystemState;
use crate::types::NodeRole;
use crate::Config;

/// The file in the data directory that holds K_c wrapped under K_r.
pub const FILE: &str = "cluster-key";

/// How long a new node keeps asking its peers for K_c before it gives up.
pub const WAIT: Duration = Duration::from_secs(600);

/// The pause between two rounds over the peers.
const RETRY: Duration = Duration::from_secs(1);

const MAGIC: &[u8] = b"calimero.cluster-key.v1\n";

/// What the key K_c is wrapped with on disk is derived from K_r with.
const WRAP_LABEL: &[u8] = b"calimero.cluster-key.wrap.v1";

/// The AES-256-GCM key a secret is wrapped with on disk: HMAC-SHA256(K_r, `label`).
fn wrap_key(storage_key: &[u8; 32], label: &[u8]) -> LessSafeKey {
    let tag = crate::backup::tag(storage_key, label);
    // SAFETY: an HMAC-SHA256 tag is 32 bytes, an AES-256 key.
    LessSafeKey::new(UnboundKey::new(&AES_256_GCM, &tag).expect("a 32-byte key"))
}

/// Why a wrapped secret did not open ([`open_secret`]).
#[derive(Debug, thiserror::Error)]
pub enum Unwrap {
    #[error("not the expected file")]
    Format,
    #[error("the file is truncated")]
    Truncated,
    #[error("another storage key wrapped it")]
    WrongKey,
    #[error("the file holds no 32-byte key")]
    Size,
}

/// `magic || nonce || AES-256-GCM(wrap_key(K_r, label), secret)`, `magic` as
/// the AAD: a secret this node keeps on disk that only its K_r opens (K_c
/// here, the signing key in `signing_key`).
pub fn seal_secret(
    storage_key: &[u8; 32],
    label: &[u8],
    magic: &[u8],
    secret: &[u8; 32],
) -> eyre::Result<Vec<u8>> {
    let nonce: [u8; NONCE_LEN] = calimero_identity::random();
    let mut sealed = secret.to_vec();
    wrap_key(storage_key, label)
        .seal_in_place_append_tag(
            Nonce::assume_unique_for_key(nonce),
            Aad::from(magic),
            &mut sealed,
        )
        .map_err(|_| eyre::eyre!("cannot wrap a key"))?;
    let mut out = magic.to_vec();
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&sealed);
    Ok(out)
}

/// Open what [`seal_secret`] wrote with the same K_r, label and magic.
pub fn open_secret(
    storage_key: &[u8; 32],
    label: &[u8],
    magic: &[u8],
    bytes: &[u8],
) -> Result<[u8; 32], Unwrap> {
    let rest = bytes.strip_prefix(magic).ok_or(Unwrap::Format)?;
    if rest.len() < NONCE_LEN {
        return Err(Unwrap::Truncated);
    }
    let (nonce, sealed) = rest.split_at(NONCE_LEN);
    let mut sealed = sealed.to_vec();
    let nonce = Nonce::try_assume_unique_for_key(nonce).map_err(|_| Unwrap::Truncated)?;
    let plain = wrap_key(storage_key, label)
        .open_in_place(nonce, Aad::from(magic), &mut sealed)
        .map_err(|_| Unwrap::WrongKey)?;
    plain.try_into().map_err(|_| Unwrap::Size)
}

/// Write `bytes` to `dir/file`, readable by this user only, all at once
/// (a temporary file renamed over it).
#[expect(clippy::disallowed_methods, reason = "a key")]
pub fn write_secret(dir: &Path, file: &str, bytes: &[u8]) -> eyre::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = dir.join(file);
    let tmp = dir.join(format!("{file}.tmp"));
    std::fs::write(&tmp, bytes).wrap_err_with(|| format!("cannot write {}", tmp.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600))?;
    }
    std::fs::File::open(&tmp)?.sync_all()?;
    std::fs::rename(&tmp, &path)?;
    // The rename is durable with its directory, not with the file.
    #[cfg(unix)]
    std::fs::File::open(dir)?.sync_all()?;
    Ok(())
}

/// `MAGIC || nonce || AES-256-GCM(wrap_key(K_r), K_c)`.
pub fn wrap(storage_key: &[u8; 32], cluster_key: &[u8; 32]) -> eyre::Result<Vec<u8>> {
    seal_secret(storage_key, WRAP_LABEL, MAGIC, cluster_key)
}

/// Open what [`wrap`] wrote with the same K_r.
pub fn unwrap(storage_key: &[u8; 32], bytes: &[u8]) -> eyre::Result<[u8; 32]> {
    open_secret(storage_key, WRAP_LABEL, MAGIC, bytes).map_err(|e| match e {
        Unwrap::Format => eyre::eyre!("not a cluster key file"),
        Unwrap::Truncated => eyre::eyre!("the cluster key file is truncated"),
        Unwrap::Size => eyre::eyre!("the cluster key file holds no 32-byte key"),
        Unwrap::WrongKey => eyre::eyre!(
            "this node's storage key does not open its cluster key: the data directory \
             was written on another mero-tee release (whose mero-kms gave another key). \
             A node does not move to a new release in place; start a new node on it and \
             let it join"
        ),
    })
}

/// K_c from `dir`, if this node has one.
pub fn load(dir: &Path, storage_key: &[u8; 32]) -> eyre::Result<Option<[u8; 32]>> {
    let path = dir.join(FILE);
    match std::fs::read(&path) {
        Ok(bytes) => unwrap(storage_key, &bytes).map(Some),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).wrap_err_with(|| format!("cannot read {}", path.display())),
    }
}

fn save(dir: &Path, storage_key: &[u8; 32], cluster_key: &[u8; 32]) -> eyre::Result<()> {
    write_secret(dir, FILE, &wrap(storage_key, cluster_key)?)
}

/// Why a data directory with a store and no [`FILE`] is refused.
pub(crate) fn missing(dir: &Path) -> eyre::Report {
    eyre::eyre!(
        "{0} holds a store and no cluster key to open it with: put {0}/{FILE} back from a copy of \
         this directory. A node of a cluster with other nodes can be replaced by a new one \
         instead; on a cluster's only node this store is the one copy of its data, so keep it",
        dir.display()
    )
}

/// The node row that holds [`Founding`].
pub(crate) const FOUNDING_ROW: &str = "founding";

/// How this node founds its cluster, written before it forms the system group. A node without
/// the row founds none, whatever its flags.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Founding {
    /// Under a key it made: it writes the genesis.
    New,
    /// Under the key kept with the backups it takes the state from. Nobody joins before that.
    Restoring,
    /// Under a key it made, for the state the operator recovers. Nobody joins before that.
    Recovering,
    /// The genesis or the restored state is in place.
    Founded,
}

/// This node's K_c ([`resolve`]).
#[derive(Clone, Copy)]
pub struct ClusterKey {
    pub key: [u8; 32],
    /// How the start that took it, on an empty data directory, founds a cluster with it.
    pub founds: Option<Founding>,
}

impl ClusterKey {
    /// How a node with `--bootstrap` whose system group is not formed founds its cluster; an
    /// error when it [founds](Self::founds) none.
    pub(crate) fn how_it_founds(&self, dir: &Path) -> eyre::Result<Founding> {
        self.founds.ok_or_else(|| {
            eyre::eyre!(
                "--bootstrap founds a cluster on an empty data directory only, and {} holds a \
                 cluster key already, with no system group formed under it: start this node \
                 without --bootstrap to join the cluster that gave it the key, or on an empty \
                 data directory to found a new cluster. If mero-kms has seen this node id, found \
                 it with --accept-rollback this once, or under a new node id",
                dir.display()
            )
        })
    }
}

/// This node's K_c and the listener it serves on: unwrapped from its data
/// directory, or on an empty one made (a founder), taken from the backups it founds
/// a cluster again from, or delivered by a peer (a new node, which serves
/// `waiting_router` on `listener` meanwhile).
pub async fn resolve(
    config: &Config,
    listener: TcpListener,
) -> eyre::Result<(ClusterKey, TcpListener)> {
    // A founder keeps --restore-from until every app is restored, so on a later start too.
    if let (Some(from), Some(to)) = (&config.restore_from, &config.backup_dir) {
        if same_dir(from, to) {
            bail!(
                "--backup-dir {} is the directory of --restore-from: back this cluster up into a \
                 new directory",
                to.display()
            );
        }
    }
    if let Some(key) = load(&config.data_dir, &config.storage_key)? {
        return Ok((ClusterKey { key, founds: None }, listener));
    }
    if calimero_log::store::store_path(&config.data_dir).exists() {
        return Err(missing(&config.data_dir));
    }
    // What refuses this start is asked before a key is taken: with one, a founder does not start again.
    if let Some(counter) = &config.rollback {
        crate::rollback::check_empty(config.node_id, counter.grant(), config.accept_rollback)?;
    }
    // Two layers of configuration may each name one.
    if config.restore_from.is_some() && config.recover_from.is_some() {
        bail!("--restore-from and --recover-from found a cluster again each from its own source: give one, not both");
    }
    if let Some(dir) = config.recovery_dir.as_ref().filter(|_| config.bootstrap) {
        if crate::recovery_disk::in_use(dir)? {
            bail!(
                "--recovery-dir {} holds recovery files already: found a cluster with an empty \
                 recovery directory of its own",
                dir.display()
            );
        }
    }
    let (key, founds, listener) = match (&config.restore_from, &config.recover_from) {
        (Some(_), _) if !config.bootstrap => {
            bail!("--restore-from founds a cluster again: it needs --bootstrap")
        }
        (_, Some(_)) if !config.bootstrap => bail!(
            "--recover-from founds a cluster again: it needs --bootstrap and an empty data directory"
        ),
        // Founding the cluster again: its own K_c, from a copy this node's K_r opens.
        (Some(dir), _) => {
            let key = crate::backup::cluster_key_from(dir, &config.storage_key)?;
            (key, Some(Founding::Restoring), listener)
        }
        // Founding again from a recovery disk: a new K_c (the founder's, as at any
        // founding), as every mero-kms the old cluster used may be gone.
        (None, Some(_)) => (
            calimero_identity::random(),
            Some(Founding::Recovering),
            listener,
        ),
        (None, None) if config.bootstrap => {
            (calimero_identity::random(), Some(Founding::New), listener)
        }
        (None, None) => {
            let (key, listener) = receive(config, listener).await?;
            (key, None, listener)
        }
    };
    save(&config.data_dir, &config.storage_key, &key)?;
    Ok((ClusterKey { key, founds }, listener))
}

/// Whether `a` and `b` are one directory, however each is written.
fn same_dir(a: &Path, b: &Path) -> bool {
    matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// `POST /internal/cluster-key`: node `node` of `cluster` asks for K_c. The
/// peer delivers it to the node's own address ([`Delivery`]), never in its
/// answer, so asking under another node's id gets the asker nothing.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub cluster: String,
    pub node: u64,
    /// Echoed in the delivery, which the asker takes only with it. Hex.
    pub token: String,
}

/// `POST /internal/cluster-key/deliver` on a node waiting for K_c, inside a
/// sealed channel to the key its quote attests.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Delivery {
    /// The token of the request this answers, hex.
    pub token: String,
    /// K_c, hex.
    pub key: String,
}

/// What the router of a node waiting for K_c holds.
struct Waiting {
    node: u64,
    release: crate::attest::Release,
    mode: crate::attest::Mode,
    cluster: String,
    transport: Arc<calimero_sealed::SealedTransport>,
    /// Makes this node's quotes, off the async workers and one at a time.
    quoter: Quoter,
    token: [u8; 32],
    key: Mutex<Option<oneshot::Sender<[u8; 32]>>>,
}

/// What a node serves while it waits for K_c: `/health` (so a manager that
/// waits for it before registering the node does not wait forever),
/// `/attestation` (so the peer delivering K_c can attest this TD's sealed
/// key), and the delivery itself.
fn waiting_router(w: &Arc<Waiting>) -> Router {
    Router::new()
        .route("/health", get(waiting_health))
        .route("/attestation", get(waiting_attestation))
        .route("/internal/cluster-key/deliver", post(take_delivery))
        .with_state(Arc::clone(w))
}

async fn waiting_health(State(w): State<Arc<Waiting>>) -> Json<serde_json::Value> {
    Json(json!({
        "ok": true,
        "node": w.node,
        "systemLeader": null,
        "release": w.release.version,
        "waiting": "the cluster key: register this node (/ops/nodes) and have its release approved",
    }))
}

#[derive(Deserialize)]
struct NonceQuery {
    nonce: String,
}

async fn waiting_attestation(
    State(w): State<Arc<Waiting>>,
    Query(q): Query<NonceQuery>,
) -> Result<Json<AttestationDoc>, ApiError> {
    let nonce: [u8; 32] = hex::decode(&q.nonce)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| ApiError::bad_request("BAD_NONCE", "nonce must be 32 bytes hex"))?;
    let transport_key = w.transport.public_key();
    let q = w
        .quoter
        .quote(report_data(&nonce, &[0; 32], &transport_key))
        .await?;
    Ok(Json(AttestationDoc {
        quote: base64::engine::general_purpose::STANDARD.encode(q),
        transport_key: hex::encode(transport_key),
        app_hash: hex::encode([0; 32]),
        nonce: hex::encode(nonce),
        release: w.release.clone(),
        cluster: w.cluster.clone(),
        node: w.node,
        mock: w.mode == crate::attest::Mode::Mock,
        receipt_key: None,
        governance: None,
        kms: None,
        job_key: None,
        cluster_identity: None,
        slots: None,
        interval: None,
        scratch: None,
    }))
}

async fn take_delivery(State(w): State<Arc<Waiting>>, Json(d): Json<Delivery>) -> StatusCode {
    let token = hex::decode(&d.token).unwrap_or_default();
    let same = token.len() == w.token.len()
        && token
            .iter()
            .zip(w.token)
            .fold(0_u8, |acc, (x, y)| acc | (x ^ y))
            == 0;
    if !same {
        return StatusCode::FORBIDDEN;
    }
    let Some(key) = hex::decode(&d.key)
        .ok()
        .and_then(|k| <[u8; 32]>::try_from(k).ok())
    else {
        return StatusCode::BAD_REQUEST;
    };
    let sender = w.key.lock().ok().and_then(|mut s| s.take());
    match sender.map(|s| s.send(key)) {
        Some(Ok(())) => StatusCode::OK,
        _ => StatusCode::CONFLICT,
    }
}

/// Serve [`waiting_router`] on `listener` and ask the peers, in turn, until
/// one delivers K_c or [`WAIT`] passes; then hand the listener back, its address kept throughout.
async fn receive(config: &Config, listener: TcpListener) -> eyre::Result<([u8; 32], TcpListener)> {
    let peers: Vec<&String> = config
        .peers
        .iter()
        .filter(|(id, _)| **id != config.node_id)
        .map(|(_, url)| url)
        .collect();
    if peers.is_empty() {
        bail!(
            "this node is new and has no peer to take the cluster key from: pass --peers, or \
             --bootstrap to found a cluster"
        );
    }
    let addr = listener.local_addr()?;
    // The server drops its listener before its open requests end: this one keeps the address.
    let served = listener.into_std()?;
    let kept = served.try_clone()?;
    let listener = TcpListener::from_std(served)?;
    let (tx, mut rx) = oneshot::channel();
    let token: [u8; 32] = calimero_identity::random();
    let waiting = Arc::new(Waiting {
        node: config.node_id,
        release: config.attested_release(),
        mode: config.attestation,
        cluster: config.cluster.clone(),
        transport: Arc::new(calimero_sealed::SealedTransport::generate(
            &calimero_sealed::SealedOptions {
                required: config.sealed_required,
                unsealed_paths: vec!["/attestation".into(), "/health".into()],
                handshakes_per_second: None,
                // No K_c yet: this listener is how the node receives it.
                peer_proof: None,
            },
        )),
        quoter: Quoter::new(config.attestation),
        token,
        key: Mutex::new(Some(tx)),
    });
    let stop = tokio_util::sync::CancellationToken::new();
    let server = {
        let stop = stop.clone();
        // The sealed envelope wraps the router from outside, as in `run`.
        let app = tower::Layer::layer(
            &axum::middleware::from_fn_with_state(
                Arc::clone(&waiting.transport),
                calimero_sealed::intercept,
            ),
            waiting_router(&waiting),
        );
        let svc = axum::ServiceExt::<axum::extract::Request>::into_make_service(app);
        tokio::spawn(async move {
            axum::serve(listener, svc)
                .with_graceful_shutdown(async move { stop.cancelled().await })
                .await
        })
    };
    info!(%addr, "waiting for a peer to deliver the cluster key");
    let http = crate::peer_tls::peer_client(&config.tls_extra_roots)
        .timeout(Duration::from_secs(30))
        .build()?;
    let request = Request {
        cluster: config.cluster.clone(),
        node: config.node_id,
        token: hex::encode(token),
    };
    let deadline = tokio::time::Instant::now() + WAIT;
    let key = 'asking: loop {
        for url in &peers {
            match ask(config, &http, url, &request).await {
                Ok(()) => {}
                Err(e) => warn!(peer = %url, error = %format!("{e:#}"), "no cluster key yet"),
            }
            if let Ok(k) = rx.try_recv() {
                info!(peer = %url, "a peer delivered the cluster key");
                break 'asking Ok(k);
            }
        }
        if tokio::time::Instant::now() >= deadline {
            break Err(eyre::eyre!(
                "no peer delivered the cluster key within {WAIT:?}; is this node registered \
                 (/ops/nodes) under its --public-url, and its release approved?"
            ));
        }
        tokio::time::sleep(RETRY).await;
    };
    stop.cancel();
    let _served = server.await;
    Ok((key?, TcpListener::from_std(kept)?))
}

/// One request to one peer, over a sealed channel to its attested key.
async fn ask(
    config: &Config,
    http: &reqwest::Client,
    url: &str,
    request: &Request,
) -> eyre::Result<()> {
    let base: url::Url = url.parse()?;
    let peer = calimero_sealed::client::SealedTransport::attested(
        base.clone(),
        http.clone(),
        Arc::new(HttpAttestor {
            policy: config.peer_policy(),
            seen_release: Arc::default(),
        }),
    );
    let req = http
        .post(calimero_sealed::client::resolve_path(
            &base,
            "internal/cluster-key",
        )?)
        .json(request)
        .build()?;
    let resp = peer.execute(req).await?;
    let status = resp.status();
    if !status.is_success() {
        // The peer's error code, not its message: this error is logged, and the
        // operator's log carries no peer's words (`crate::log_safe`).
        let code = resp
            .json::<crate::error::ApiError>()
            .await
            .map_or_else(|_| "an unreadable body".to_owned(), |e| e.code);
        bail!("{url} answered {status}: {code}");
    }
    Ok(())
}

/// Whether this node knows no genesis and no account: the cluster is being
/// founded, or this node has not applied the system group yet.
#[must_use]
pub fn is_being_founded(state: &SystemState) -> bool {
    state.governance.is_none() && state.accounts.records.is_empty()
}

/// Where K_c may go for node `id`: the address the directory registers for
/// that replica node, else the one the system group's membership holds
/// (`member`, decided by the log). A node's own `--peers` (`peers`) name a
/// recipient only before genesis, while the founding nodes ask the founder
/// for the key; genesis registers them, and after it an id only `--peers`
/// names is no node of the cluster, whatever address the host put there.
/// None for a removed node or a job node.
pub fn recipient_addr(
    state: &SystemState,
    member: Option<String>,
    peers: &BTreeMap<u64, String>,
    id: u64,
) -> Option<String> {
    if state.fleet.removed_nodes.contains(&id) {
        return None;
    }
    match state.fleet.nodes.get(&id) {
        Some(n) if n.role == NodeRole::Job => None,
        Some(n) => Some(n.addr.clone()),
        None if is_being_founded(state) => member.or_else(|| peers.get(&id).cloned()),
        None => member,
    }
}

/// The TD at an address K_c may go to, attested ([`attest_recipient`]).
#[derive(Debug)]
pub struct Recipient {
    base: url::Url,
    transport_key: [u8; 32],
    /// The mero-tee release its verified attestation names.
    pub release: String,
}

/// On a peer: attest the TD at `addr` under this node's peer policy, before
/// anything is sent to it.
pub async fn attest_recipient(
    config: &Config,
    http: &reqwest::Client,
    addr: &str,
) -> eyre::Result<Recipient> {
    let base: url::Url = addr.parse()?;
    let attestor = HttpAttestor {
        policy: config.peer_policy(),
        seen_release: Arc::default(),
    };
    let transport_key =
        calimero_sealed::client::Attest::attest_transport_key(&attestor, http, &base).await?;
    let release = attestor
        .seen_release
        .lock()
        .ok()
        .and_then(|seen| seen.clone())
        .ok_or_else(|| eyre::eyre!("the attestation of {addr} names no release"))?;
    Ok(Recipient {
        base,
        transport_key,
        release,
    })
}

/// On a peer: deliver K_c to `to`, sealed to the key it attested. Only that TD
/// can read it.
pub async fn deliver(
    http: &reqwest::Client,
    to: &Recipient,
    token: &str,
    cluster_key: &[u8; 32],
) -> eyre::Result<()> {
    // A channel of its own: the TD serves its waiting key now and another one
    // once it runs, so this one is not kept. Sealed to the attested key alone,
    // so a TD that takes the address meanwhile cannot read what is sent.
    let peer = calimero_sealed::client::SealedTransport::with_key(
        to.base.clone(),
        http.clone(),
        to.transport_key,
    );
    let body = Delivery {
        token: token.to_owned(),
        key: hex::encode(cluster_key),
    };
    let req = http
        .post(calimero_sealed::client::resolve_path(
            &to.base,
            "internal/cluster-key/deliver",
        )?)
        .json(&body)
        .build()?;
    let resp = peer.execute(req).await?;
    let status = resp.status();
    if !status.is_success() {
        bail!("{} did not take the cluster key: {status}", to.base);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Before genesis the founder delivers to its `--peers`; after it, only to
    /// registered nodes and system members, never to an id `--peers` alone names.
    #[test]
    fn the_cluster_key_goes_to_peers_only_while_the_cluster_is_founded() {
        let peers: BTreeMap<u64, String> = [
            (2, "http://two/".to_owned()),
            (9, "http://nine/".to_owned()),
        ]
        .into();
        let mut s = SystemState::default();
        assert_eq!(
            recipient_addr(&s, None, &peers, 2).as_deref(),
            Some("http://two/")
        );
        assert_eq!(recipient_addr(&s, None, &peers, 7), None);

        *s.governance = Some(crate::system::Governance::default());
        let _prev = s.fleet.nodes.insert(
            2,
            crate::types::NodeRecord {
                id: 2,
                addr: "http://registered-two/".into(),
                zone: String::new(),
                role: NodeRole::Replica,
                pool: String::new(),
                slots: 0,
            },
        );
        assert_eq!(
            recipient_addr(&s, None, &peers, 2).as_deref(),
            Some("http://registered-two/")
        );
        assert_eq!(recipient_addr(&s, None, &peers, 9), None);
        // A member the log admitted (a genesis from before registered peers).
        assert_eq!(
            recipient_addr(&s, Some("http://member-nine/".into()), &peers, 9).as_deref(),
            Some("http://member-nine/")
        );
        let _new = s.fleet.removed_nodes.insert(2);
        assert_eq!(recipient_addr(&s, None, &peers, 2), None);
        let _prev = s.fleet.nodes.insert(
            3,
            crate::types::NodeRecord {
                id: 3,
                addr: "http://job/".into(),
                zone: String::new(),
                role: NodeRole::Job,
                pool: String::new(),
                slots: 0,
            },
        );
        assert_eq!(recipient_addr(&s, None, &peers, 3), None);
    }

    #[test]
    fn a_wrapped_key_file_from_an_earlier_build_opens() {
        const KNOWN: &str = "63616c696d65726f2e636c75737465722d6b65792e76310a030303030303030303030303085811764fae8dab8e7c66a44911cb96e58fa1f2f396c6bb0ae8eaa54e6e1ab71b17cb4cbda38af41bd0b2a12d58db26";
        assert_eq!(
            unwrap(&[1; 32], &hex::decode(KNOWN).unwrap()).unwrap(),
            [7; 32]
        );
    }

    #[test]
    fn a_wrapped_key_opens_only_with_the_key_that_wrapped_it() {
        let k_c = [7; 32];
        let wrapped = wrap(&[1; 32], &k_c).unwrap();
        assert_eq!(unwrap(&[1; 32], &wrapped).unwrap(), k_c);
        let e = unwrap(&[2; 32], &wrapped).unwrap_err();
        assert!(e.to_string().contains("another mero-tee release"), "{e}");
        assert!(unwrap(&[1; 32], &wrapped[..MAGIC.len() + 4]).is_err());
    }
}
