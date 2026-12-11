//! The leader's side of a job node: attesting it and asking what it is running.
//!
//! Spec: [The leader's side](https://calimero-network.github.io/core/protocol/compute-actions/#the-leaders-side),
//! [Job channels](https://calimero-network.github.io/core/protocol/compute-actions/#job-channels)
//!
//! [`JobNodes`] owns this node's state for job nodes: the attestations it remembers, whether
//! every replica was lately at this release, and the places for transfers and control
//! requests. Each lock is private and each operation takes it for one step. Attesting a node,
//! the directory, the replicas' releases and the requests themselves need the system state,
//! the configuration and HTTP, so they stay [`Node`] methods ([`Node::job_attestation`],
//! [`Node::replicas_take_logs`], [`Node::job_call`], [`Node::job_transfer`]), which call in here.

use std::cmp::Ordering;
use std::collections::{BTreeSet, HashMap};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use calimero_log::NodeId;
use calimero_sealed::client::{resolve_path, SealedTransport};
use calimero_tee_release::compare_release_versions;
use futures_util::future::join_all;
use reqwest::Method;
use serde::Deserialize;
use url::Url;

use super::Node;
use crate::api::PLACEMENT_RELEASE_WAIT;
use crate::attest::{verify_job_key, AttestationDoc, VerifierUnavailable};
use crate::error::ApiError;
use crate::job_node::CANCEL_WAIT;
use crate::job_wire::{self, Assignment};
use crate::system::SystemCmd;
use crate::types::AppRecord;

/// How long an attested job node is trusted before it is attested again.
const JOB_ATTEST_TTL: Duration = Duration::from_secs(60);

/// The most a job node's answer to the leader may weigh (an attestation, a load report).
const MAX_JOB_RESPONSE_BYTES: usize = 64 * 1024;

/// The most a run's status may weigh: a signed report with its result and outputs.
pub(crate) const MAX_JOB_STATUS_BYTES: usize = 1024 * 1024;

/// How long a look at the replicas' releases answers [`Node::replicas_take_logs`]: the check asks each one.
const REPLICAS_CURRENT_TTL: Duration = Duration::from_secs(5);

/// A flag and when it was set; it answers only while fresh, so an unknown value is no answer.
#[derive(Default)]
struct TtlFlag(std::sync::Mutex<Option<(std::time::Instant, bool)>>);

impl TtlFlag {
    fn get(&self, ttl: Duration) -> Option<bool> {
        let slot = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        slot.filter(|(at, _)| at.elapsed() < ttl).map(|(_, v)| v)
    }

    fn set(&self, value: bool) {
        *self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((std::time::Instant::now(), value));
    }
}

/// How many transfers to job nodes one node has under way at once.
pub const MAX_INFLIGHT_JOB_OPS: usize = 8;

/// How many control requests to job nodes one node has under way at once, apart from transfers.
const MAX_INFLIGHT_JOB_CONTROL: usize = 32;

/// This node's state for job nodes: what it remembers of them and the places for requests to them.
pub(super) struct JobNodes {
    /// Job nodes this node attested, with when and the directory epoch it was made for
    /// ([`Node::attest_job`]).
    attested: Mutex<HashMap<NodeId, (Instant, u64, JobPeer)>>,
    /// Job nodes whose admission is under way, so a tick starts one at a time per node.
    admitting: Mutex<std::collections::HashSet<NodeId>>,
    /// Whether every replica was lately at this release: what [`Node::replicas_take_logs`] answers.
    replicas_current: TtlFlag,
    /// Bounds the transfers to job nodes under way at once.
    ops: tokio::sync::Semaphore,
    /// Bounds the control requests to job nodes, so no transfer starves them.
    control: tokio::sync::Semaphore,
}

impl Default for JobNodes {
    fn default() -> Self {
        Self {
            attested: Mutex::new(HashMap::new()),
            admitting: Mutex::new(std::collections::HashSet::new()),
            replicas_current: TtlFlag::default(),
            ops: tokio::sync::Semaphore::new(MAX_INFLIGHT_JOB_OPS),
            control: tokio::sync::Semaphore::new(MAX_INFLIGHT_JOB_CONTROL),
        }
    }
}

impl JobNodes {
    /// The attestation of job node `id` kept within [`JOB_ATTEST_TTL`], if it was made for
    /// directory `epoch` and address `url`.
    fn remembered(&self, id: NodeId, epoch: u64, url: &str) -> eyre::Result<Option<JobPeer>> {
        Ok(self
            .attested
            .lock()
            .map_err(|e| eyre::eyre!("{e}"))?
            .get(&id)
            .filter(|(at, kept, p)| at.elapsed() < JOB_ATTEST_TTL && *kept == epoch && p.url == url)
            .map(|(_, _, p)| p.clone()))
    }

    /// Remember `peer`, attested now for directory `epoch`.
    fn remember(&self, id: NodeId, epoch: u64, peer: JobPeer) -> eyre::Result<()> {
        let _prev = self
            .attested
            .lock()
            .map_err(|e| eyre::eyre!("{e}"))?
            .insert(id, (Instant::now(), epoch, peer));
        Ok(())
    }

    /// Drop what is remembered of job node `id`.
    fn forget(&self, id: NodeId) {
        if let Ok(mut peers) = self.attested.lock() {
            let _gone = peers.remove(&id);
        }
    }

    /// What [`Node::replicas_take_logs`] last found, while fresh.
    fn replicas_current(&self) -> Option<bool> {
        self.replicas_current.get(REPLICAS_CURRENT_TTL)
    }

    /// Note what [`Node::replicas_take_logs`] found.
    fn set_replicas_current(&self, current: bool) {
        self.replicas_current.set(current);
    }

    /// Wait for a place among the control requests under way.
    async fn control_permit(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, tokio::sync::AcquireError> {
        self.control.acquire().await
    }

    /// Wait for a place among the transfers under way.
    async fn op_permit(
        &self,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, tokio::sync::AcquireError> {
        self.ops.acquire().await
    }

    /// Leaves only `leave` places for transfers. Tests only.
    #[cfg(feature = "testing")]
    pub(super) fn limit_ops(&self, leave: usize) {
        let held = self.ops.available_permits().saturating_sub(leave);
        let _forgotten = self.ops.forget_permits(held);
    }

    /// Leaves only `leave` places for control requests, taking back those in flight too. Tests only.
    #[cfg(feature = "testing")]
    pub(super) async fn limit_control(&self, leave: usize) {
        let take = MAX_INFLIGHT_JOB_CONTROL.saturating_sub(leave);
        let Ok(take) = u32::try_from(take) else {
            return;
        };
        if take > 0 {
            if let Ok(permits) = self.control.acquire_many(take).await {
                permits.forget();
            }
        }
    }
}

/// This node's own queue for control requests was full: nothing is known of the job node.
#[derive(Debug, thiserror::Error)]
#[error("no free place for a control request to a job node")]
pub(crate) struct BusyHere;

/// Whether `e` is [`BusyHere`].
pub(crate) fn busy_here(e: &eyre::Report) -> bool {
    e.downcast_ref::<BusyHere>().is_some()
}

/// A job node did not answer in time.
#[derive(Debug)]
pub(crate) struct TimedOut(NodeId);

impl std::fmt::Display for TimedOut {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "job node {} did not answer in time", self.0)
    }
}

impl std::error::Error for TimedOut {}

/// Whether `e` is [`TimedOut`].
pub(crate) fn timed_out(e: &eyre::Report) -> bool {
    e.downcast_ref::<TimedOut>().is_some()
}

/// Why a job node is not attested: the callers that act on the kind match it, never its text.
#[derive(Debug, thiserror::Error)]
pub(crate) enum JobAttestError {
    #[error("node {0} is not a registered job node")]
    NotRegistered(NodeId),
    #[error("this node's directory could not be brought up to date")]
    Stale,
    /// The request failed: no answer or a non-2xx status.
    #[error("{0}")]
    Unreachable(String),
    /// The node answered and what it showed does not pass.
    #[error("{0}")]
    Refused(String),
}

/// A failed verification: unreachable when it could not reach a service it needs, else refused.
fn verification_failure(e: eyre::Report) -> JobAttestError {
    if e.chain().any(|c| c.is::<VerifierUnavailable>()) {
        return JobAttestError::Unreachable(format!(
            "verification could not reach a service it needs: {e:#}"
        ));
    }
    JobAttestError::Refused(format!("{e:#}"))
}

/// What a job node with no room answers.
const BUSY_STATUS: u16 = 503;

/// How long a status poll, delete, load or output-key request to a job node may take, its wait for a place included: a frozen node cannot stall a round.
pub const JOB_CONTROL_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a delete may take: the job node waits up to [`CANCEL_WAIT`] for the run to stop before it answers.
pub const JOB_DELETE_TIMEOUT: Duration =
    Duration::from_secs(CANCEL_WAIT.as_secs() + JOB_CONTROL_TIMEOUT.as_secs());

/// How long an attestation fetch from a job node may take: quote generation can be slow.
const JOB_ATTEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How long a request to a job node that moves a component or a file may take.
const JOB_TRANSFER_TIMEOUT: Duration = Duration::from_secs(300);

/// What a job node answered: its status, and its body read up to the caller's limit.
pub(crate) struct JobAnswer {
    pub status: u16,
    pub body: Vec<u8>,
}

impl JobAnswer {
    /// The body as JSON.
    pub fn json<T: serde::de::DeserializeOwned>(&self) -> eyre::Result<T> {
        Ok(serde_json::from_slice(&self.body)?)
    }

    /// The `error` code of a refusal.
    pub fn code(&self) -> Option<String> {
        let refusal: crate::error::ApiError = self.json().ok()?;
        Some(refusal.code)
    }
}

/// A job node's answer was larger than the leader reads.
#[derive(Debug, thiserror::Error)]
#[error("the job node's answer is larger than {0} bytes")]
pub(crate) struct AnswerTooLarge(pub usize);

/// What a job node answered, refused past `max` bytes before it is held whole.
async fn bounded_body(mut response: reqwest::Response, max: usize) -> eyre::Result<Vec<u8>> {
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if body.len() + chunk.len() > max {
            return Err(AnswerTooLarge(max).into());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

/// A job node whose transport and job signing keys one quote bound.
#[derive(Clone, Debug)]
pub struct JobPeer {
    pub id: NodeId,
    pub url: String,
    pub transport_key: [u8; 32],
    pub job_key: [u8; 32],
    /// The mero-tee release its attestation named.
    pub release: String,
    /// The attestation it was admitted on, which a job receipt carries for its job key.
    pub doc: AttestationDoc,
    /// The sealed channel pinned to `transport_key`.
    pub channel: Arc<SealedTransport>,
}

#[derive(Deserialize)]
struct Load {
    running: usize,
    capacity: usize,
}

impl Node {
    /// Attest job node `id` and check that its release may run `app`'s work and is not retired
    /// (on every call; the attestation itself is kept, see `job_attestation`).
    pub async fn attest_job(&self, id: NodeId, app: &AppRecord) -> eyre::Result<JobPeer> {
        let peer = self.job_attestation(id).await?;
        if !self.sys(|s| s.release_may_hold(app, Some(&peer.release))) {
            eyre::bail!(
                "job node {id} runs release {}, which is not approved for this app",
                peer.release
            );
        }
        self.check_not_retired(&peer)?;
        Ok(peer)
    }

    /// Refuses `peer` when its release is past an operator's deadline.
    pub(crate) fn check_not_retired(&self, peer: &JobPeer) -> Result<(), JobAttestError> {
        let now = self.clock.now_ms() / 1000;
        if self.sys(|s| s.retired(&peer.release, now)) {
            return Err(JobAttestError::Refused(format!(
                "job node {} runs release {}, which is retired by a deadline",
                peer.id, peer.release
            )));
        }
        Ok(())
    }

    /// Job node `id` as its attestation shows it, kept for [`JOB_ATTEST_TTL`]
    /// and only while the directory still holds the registration it was made for.
    pub(crate) async fn job_attestation(&self, id: NodeId) -> eyre::Result<JobPeer> {
        if !self.sys_fresh().await {
            return Err(JobAttestError::Stale.into());
        }
        let (url, epoch) = self
            .sys(|s| {
                let url = s.job_nodes().find(|n| n.id == id)?.addr.clone();
                Some((url, s.fleet.node_epoch.get(&id).copied().unwrap_or(0)))
            })
            .ok_or(JobAttestError::NotRegistered(id))?;
        let peer = match self.jobs.remembered(id, epoch, &url)? {
            Some(p) => p,
            None => {
                let peer = self.fetch_job_attestation(id, &url).await?;
                self.jobs.remember(id, epoch, peer.clone())?;
                peer
            }
        };
        self.record_job_slots(&peer, epoch).await;
        Ok(peer)
    }

    /// The leader attests each job node that has not reported its slots, so one is admitted
    /// without waiting for a poll of `/ops/job-nodes/{id}/attestation`.
    pub(crate) fn admit_job_nodes(self: &Arc<Self>) {
        if !self.system.status().is_leader {
            return;
        }
        for id in self.sys(|s| {
            s.job_nodes()
                .filter(|n| n.slots == 0)
                .map(|n| n.id)
                .collect::<Vec<_>>()
        }) {
            if !self.jobs.admitting.lock().is_ok_and(|mut a| a.insert(id)) {
                continue;
            }
            let node = Arc::clone(self);
            drop(tokio::spawn(async move {
                let _admitted = node.job_attestation(id).await;
                if let Ok(mut a) = node.jobs.admitting.lock() {
                    let _was = a.remove(&id);
                }
            }));
        }
    }

    /// The leader logs the slots `peer`'s verified attestation reported, once its record differs;
    /// a write that does not land is tried again on the next attestation.
    async fn record_job_slots(&self, peer: &JobPeer, epoch: u64) {
        let Some(slots) = peer.doc.slots else { return };
        let recorded = self.sys(|s| s.job_nodes().find(|n| n.id == peer.id).map(|n| n.slots));
        if recorded == Some(slots) || !self.system.status().is_leader {
            return;
        }
        let cmd = SystemCmd::SetJobNodeSlots {
            id: peer.id,
            epoch,
            slots,
        };
        if let Err(e) = self.sys_write(&cmd).await {
            tracing::debug!(node = peer.id, error = %e.message, "job node slots not yet recorded");
        }
    }

    /// The cluster's identity key (public half): what a job node is started with to take this
    /// cluster's work.
    #[must_use]
    pub fn cluster_identity(&self) -> [u8; 32] {
        crate::backup::cluster_identity_key(&self.cluster_key)
            .verifying_key()
            .to_bytes()
    }

    /// The cluster identity's signature (hex) over `assignment`.
    pub fn sign_assignment(&self, assignment: &Assignment) -> eyre::Result<String> {
        job_wire::sign_assignment(
            &crate::backup::cluster_identity_key(&self.cluster_key),
            assignment,
        )
    }

    /// The cluster identity's signature (hex) that lets a job node take the component `hash`.
    pub fn sign_bundle(&self, hash: &str) -> eyre::Result<String> {
        job_wire::sign_bundle(
            &crate::backup::cluster_identity_key(&self.cluster_key),
            hash,
        )
    }

    /// The signature that lets this node ask a job node of its cluster for its load.
    pub fn sign_load(&self, node: NodeId) -> String {
        job_wire::sign_load(
            &crate::backup::cluster_identity_key(&self.cluster_key),
            node,
        )
    }

    /// Drops what is kept for job node `id`: every failure of a channel to it goes through here.
    pub(crate) fn forget_job(&self, id: NodeId) {
        self.jobs.forget(id);
    }

    async fn fetch_job_attestation(&self, id: NodeId, url: &str) -> eyre::Result<JobPeer> {
        let nonce: [u8; 32] = calimero_identity::random();
        let doc = self.fetch_attestation_doc(url, &nonce).await?;
        if doc.cluster != self.config.cluster || doc.node != id {
            return Err(JobAttestError::Refused(format!(
                "job node {id} attests as node {} of cluster {}",
                doc.node, doc.cluster
            ))
            .into());
        }
        let (transport_key, job_key) = verify_job_key(&doc, &nonce, &self.config.peer_policy())
            .await
            .map_err(verification_failure)?;
        // The quote binds the identity the job node takes work from: not this cluster's, no work.
        if doc.cluster_identity.as_deref() != Some(hex::encode(self.cluster_identity()).as_str()) {
            return Err(JobAttestError::Refused(format!(
                "job node {id} takes work from another cluster"
            ))
            .into());
        }
        // A run's files go to the job node only where the host cannot read them: on a disk the TD
        // encrypts with a key from mero-kms, in its memory, or sealed under a key in its memory. A
        // development (mock) node may keep them anywhere.
        if !crate::attest::job_scratch_protected(&doc) && (!doc.mock || self.strict_job_scratch()) {
            crate::metrics::job_scratch_refused();
            return Err(JobAttestError::Refused(format!(
                "job node {id} keeps run files in the clear on a disk no mero-kms key encrypts: \
                 it must keep them on its mero-kms disk (--kms-disk-evidence), in memory, or \
                 sealed"
            ))
            .into());
        }
        Ok(JobPeer {
            id,
            url: url.to_owned(),
            transport_key,
            job_key,
            release: doc.release.version.clone(),
            doc,
            channel: Arc::new(SealedTransport::with_key(
                url.parse()?,
                // No total timeout: `within` bounds every job call.
                crate::peer_tls::peer_client(&self.config.tls_extra_roots).build()?,
                transport_key,
            )),
        })
    }

    /// The document a job node answers to `nonce` for `purpose=jobs`: a 400, a 404 or an
    /// unreadable 2xx is refused; no answer or any other status is unreachable.
    async fn fetch_attestation_doc(
        &self,
        url: &str,
        nonce: &[u8; 32],
    ) -> Result<AttestationDoc, JobAttestError> {
        let unreachable = |e: &dyn std::fmt::Display| JobAttestError::Unreachable(format!("{e:#}"));
        let mut at = resolve_path(
            &url.parse::<Url>().map_err(|e| unreachable(&e))?,
            "attestation",
        )
        .map_err(|e| unreachable(&e))?;
        let _q = at
            .query_pairs_mut()
            .append_pair("nonce", &hex::encode(nonce))
            .append_pair("purpose", "jobs");
        let response = self
            .http
            .get(at)
            .timeout(JOB_ATTEST_TIMEOUT)
            .send()
            .await
            .map_err(|e| unreachable(&e))?;
        let status = response.status();
        if matches!(status.as_u16(), 400 | 404) {
            return Err(JobAttestError::Refused(format!(
                "the job node answers {status} to an attestation for jobs"
            )));
        }
        if !status.is_success() {
            return Err(unreachable(&format!("the job node answers {status}")));
        }
        let body = match bounded_body(response, MAX_JOB_RESPONSE_BYTES).await {
            Ok(body) => body,
            Err(e) if e.is::<AnswerTooLarge>() => {
                return Err(JobAttestError::Refused(e.to_string()))
            }
            Err(e) => return Err(unreachable(&e)),
        };
        serde_json::from_slice(&body)
            .map_err(|e| JobAttestError::Refused(format!("the attestation does not decode: {e}")))
    }

    /// How many runs `peer` has and how many it takes, asked over a sealed
    /// channel to the transport key its attestation bound.
    pub async fn job_load(&self, peer: &JobPeer) -> eyre::Result<(usize, usize)> {
        let asked = self
            .job_call(
                peer,
                Method::GET,
                "job/load",
                &[(job_wire::LOAD_SIGNATURE_HEADER, &self.sign_load(peer.id))],
                Vec::new(),
                MAX_JOB_RESPONSE_BYTES,
            )
            .await
            .and_then(|answer| {
                let load: Load = answer.json()?;
                Ok((load.running, load.capacity))
            });
        if asked.as_ref().is_err_and(|e| !busy_here(e)) {
            self.forget_job(peer.id);
        }
        asked
    }

    /// A control request to `peer`'s `path` over its sealed channel, its body read up to `max`
    /// bytes, within [`JOB_CONTROL_TIMEOUT`]. A failed request or a 5xx drops what is kept of the node.
    pub(crate) async fn job_call(
        &self,
        peer: &JobPeer,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        max: usize,
    ) -> eyre::Result<JobAnswer> {
        self.job_call_within(JOB_CONTROL_TIMEOUT, peer, method, path, headers, body, max)
            .await
    }

    /// [`Self::job_call`] with `timeout` for the request itself.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn job_call_within(
        &self,
        timeout: Duration,
        peer: &JobPeer,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        max: usize,
    ) -> eyre::Result<JobAnswer> {
        let waited = tokio::time::timeout(JOB_CONTROL_TIMEOUT, self.jobs.control_permit()).await;
        let Ok(slot) = waited else {
            return Err(BusyHere.into());
        };
        let _slot = slot?;
        let call = self.call_job(peer, method, path, headers, body, max);
        self.within(timeout, peer, call).await
    }

    /// `call` within `timeout`; a node that does not answer in time is dropped.
    async fn within<T>(
        &self,
        timeout: Duration,
        peer: &JobPeer,
        call: impl std::future::Future<Output = eyre::Result<T>>,
    ) -> eyre::Result<T> {
        if let Ok(done) = tokio::time::timeout(timeout, call).await {
            return done;
        }
        self.forget_job(peer.id);
        Err(TimedOut(peer.id).into())
    }

    /// [`Self::job_call`] for a request that moves a component, an assignment or a file, with
    /// the transfer timeout.
    pub(crate) async fn job_transfer(
        &self,
        peer: &JobPeer,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        max: usize,
    ) -> eyre::Result<JobAnswer> {
        let _slot = self.job_slot().await?;
        self.job_call_held(peer, method, path, headers, body, max)
            .await
    }

    /// A place among the operations to job nodes under way; hold it while holding bytes that
    /// are meant for one.
    pub(crate) async fn job_slot(&self) -> eyre::Result<tokio::sync::SemaphorePermit<'_>> {
        Ok(self.jobs.op_permit().await?)
    }

    /// [`Self::job_transfer`] by a caller that holds a [`Self::job_slot`] already.
    pub(crate) async fn job_call_held(
        &self,
        peer: &JobPeer,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        max: usize,
    ) -> eyre::Result<JobAnswer> {
        let call = self.call_job(peer, method, path, headers, body, max);
        self.within(JOB_TRANSFER_TIMEOUT, peer, call).await
    }

    /// One request. A busy job node (503) is not a failed channel.
    async fn call_job(
        &self,
        peer: &JobPeer,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        max: usize,
    ) -> eyre::Result<JobAnswer> {
        let sent = self.send_job(peer, method, path, headers, body, max).await;
        if sent
            .as_ref()
            .map_or(true, |a| a.status >= 500 && a.status != BUSY_STATUS)
        {
            self.forget_job(peer.id);
        }
        let answer = sent?;
        if answer.status >= 500 {
            eyre::bail!("job node {} answered {}", peer.id, answer.status);
        }
        Ok(answer)
    }

    async fn send_job(
        &self,
        peer: &JobPeer,
        method: Method,
        path: &str,
        headers: &[(&str, &str)],
        body: Vec<u8>,
        max: usize,
    ) -> eyre::Result<JobAnswer> {
        let url = resolve_path(&peer.url.parse()?, path)?;
        let mut request = self.http.request(method, url);
        for (name, value) in headers {
            request = request.header(*name, *value);
        }
        if !body.is_empty() {
            request = request.body(body);
        }
        let response = peer.channel.execute(request.build()?).await?;
        let status = response.status().as_u16();
        Ok(JobAnswer {
            status,
            body: bounded_body(response, max).await?,
        })
    }
}

/// Whether a node on `release` is at least `own`. A release that cannot be
/// read or compared is not.
fn release_at_least(release: Option<&str>, own: &str) -> bool {
    release.is_some_and(|r| {
        r == own || compare_release_versions(r, own).is_some_and(|o| o != Ordering::Less)
    })
}

impl Node {
    /// Whether every replica runs at least this release, so each reads a final entry that carries
    /// a run's log, or an attempt its job node's attestation, as this node does.
    pub(crate) async fn replicas_take_logs(&self) -> bool {
        #[cfg(feature = "testing")]
        if self
            .probes
            .replica_behind
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            return false;
        }
        if let Some(known) = self.jobs.replicas_current() {
            return known;
        }
        let current = self.require_upgraded_nodes().await.is_ok();
        self.jobs.set_replicas_current(current);
        current
    }

    /// Refuses unless every replica node, voter and learner runs at least this
    /// node's release: no older node may read a job record.
    pub(crate) async fn require_upgraded_nodes(&self) -> Result<(), ApiError> {
        let own = self.own_release();
        let status = self.system.status();
        let ids: BTreeSet<NodeId> = self
            .sys(|s| s.replica_nodes().map(|n| n.id).collect::<Vec<_>>())
            .into_iter()
            .chain(status.voters)
            .chain(status.learners)
            .collect();
        let releases = join_all(
            ids.iter()
                .map(|id| tokio::time::timeout(PLACEMENT_RELEASE_WAIT, self.release_of_node(*id))),
        )
        .await;
        for (id, release) in ids.iter().zip(releases) {
            if !release_at_least(release.ok().flatten().as_deref(), &own) {
                return Err(ApiError::new(
                    409,
                    "CLUSTER_NOT_UPGRADED",
                    &format!("node {id} does not run release {own} or later yet: upgrade it first"),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{release_at_least, verification_failure, JobAttestError, TtlFlag};
    use crate::attest::VerifierUnavailable;
    use std::time::Duration;

    #[test]
    fn only_an_unavailable_verifier_makes_a_job_node_unreachable() {
        let down = eyre::Report::new(VerifierUnavailable("pcs".into())).wrap_err("verify");
        assert!(matches!(
            verification_failure(down),
            JobAttestError::Unreachable(_)
        ));
        assert!(matches!(
            verification_failure(eyre::eyre!("quote refused")),
            JobAttestError::Refused(_)
        ));
    }

    #[test]
    fn a_flag_answers_only_while_fresh() {
        let flag = TtlFlag::default();
        assert_eq!(flag.get(Duration::from_secs(60)), None);
        flag.set(true);
        assert_eq!(flag.get(Duration::from_secs(60)), Some(true));
        assert_eq!(flag.get(Duration::ZERO), None);
        flag.set(false);
        assert_eq!(flag.get(Duration::from_secs(60)), Some(false));
    }

    #[test]
    fn a_release_is_at_least_the_own_one_only_when_it_can_be_read_and_is_not_older() {
        assert!(release_at_least(Some("2.4.0"), "2.4.0"));
        assert!(release_at_least(Some("2.5.0"), "2.4.0"));
        assert!(release_at_least(Some("test"), "test"));
        assert!(!release_at_least(Some("2.3.9"), "2.4.0"));
        assert!(!release_at_least(Some("2.4.0-rc.1"), "2.4.0"));
        assert!(!release_at_least(Some("test"), "2.4.0"));
        assert!(!release_at_least(None, "2.4.0"));
    }
}
