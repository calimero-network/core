//! The node's HTTP API. Clients reach it inside the sealed channel; only
//! `/attestation` and `/health` are served in the clear.
//!
//! - Client: `/auth/*`, `/bundles`, `/apps`, `/apps/{app}/{intents,views,methods/{method},openapi.json,events,upgrade,access}`,
//!   `/orgs/*`, `/invites/{token}/redeem`, `/consent/requests`, `/consent/{id}/result`.
//! - The consent page (`consent_page`) is served in the clear, outside this
//!   router, on the node's own origin.
//! - Internal (peers, cluster secret): `/internal/*`.
//! - Ops (mdma, operator token): `/ops/*`.

use std::cmp::Reverse;
use std::collections::HashMap;
use std::collections::{BTreeMap, BTreeSet};
use std::convert::Infallible;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use axum::body::Bytes as Body;
use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post, put};
use axum::{Extension, Json, Router};
use calimero_identity::{
    b64url, confirm_challenge, peek_session, random, sha256, verify_assertion, verify_registration,
    verify_session, Assertion, Registration, RelyingParty, SessionClaims,
};
use calimero_sealed::SealedSession;
use futures_util::{Stream, StreamExt};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tracing::{info, warn};

use crate::app::{AppMachine, Status};
use crate::attest::{kms_report_data, report_data, AttestationDoc};
use crate::error::ApiError;
use crate::node::{
    CallRequest, EventPlace, Issuer, JobAttestError, Node, Releases, ViewRequest, SYS_FRESH_RETRY,
};
use crate::packages::Via;
use crate::report::{self, Reader, MAX_REPORT_PAGE};
use crate::system::{
    deployment_id, deployment_name_fits, deployment_segment_fits, Deployer, Deployers, Deployment,
    Deployments, PackageRef, RefreshGrant, SignUp, SignUpInvite, SystemCmd, SystemState, OPERATOR,
};
use crate::types::{
    now_secs, Access, Account, ApiKeyRecord, AppId, Caller, EventRecord, Invite, NodeRole, OrgRole,
    RefreshRecord, TeamJoin,
};

const SESSION_TTL: u64 = 15 * 60;

/// How long a refresh token is kept by the refreshes that present it
/// (`Config::refresh_rotate_after`): younger, a refresh mints a session on the
/// system state at a read index and writes nothing to the system log; older,
/// it is exchanged for a new token in the log (`UseRefresh`). Each active
/// session then writes once per this, not once per `SESSION_TTL`.
pub const REFRESH_ROTATE_AFTER: Duration = Duration::from_secs(60 * 60);
const CHALLENGE_TTL: u64 = 5 * 60;
/// The code of a create or upgrade by bundle hash whose releases ship different compute components.
const AMBIGUOUS_COMPUTE: &str = "AMBIGUOUS_COMPUTE";

type ApiResult<T = Json<Value>> = Result<T, ApiError>;

/// What a test set in `testing::$hook` for `$node`, else `$default`.
macro_rules! tuned {
    ($node:expr, $hook:ident, $default:expr) => {{
        #[cfg(feature = "testing")]
        let set = crate::testing::$hook.get(&$node.config.data_dir);
        #[cfg(not(feature = "testing"))]
        let set = {
            let _ = &$node;
            None
        };
        set.unwrap_or($default)
    }};
}

mod account_proof;
mod actions;
mod approvals;
pub(crate) mod apps;
mod auth;
pub(crate) use auth::{
    account_name_fits, account_page_add_passkey_begin, account_page_add_passkey_finish,
    account_page_login_begin, account_page_login_finish, account_page_manage_begin,
    account_page_manage_finish, account_page_register_begin, account_page_register_finish,
    open_app_session, opener_session, opens_for, refuse_sign_up, remove_passkey, PageBinding,
};
pub use auth::{MAX_ACCOUNT_NAME_CHARS, MAX_PASSKEY_CEREMONY_BYTES};
pub(crate) mod app_export;
pub(crate) use app_export::{clear_leftovers, export_app_as};
pub(crate) use joint::{accept_joint_as, approve_joint_as, joint_accounts_of};
mod backup_keys;
mod builds;
mod bytes_egress;
mod call_body;
pub(crate) use bytes_egress::{may_set_bytes_egress, named, set_bytes_egress, EGRESS_UNCONFIRMED};
mod calls;
mod deployments;
mod deprecation;
#[cfg(test)]
mod e7_oracles;
mod embed_sites;
mod exports;
mod files;
#[cfg(test)]
mod golden;
mod internal;
pub(crate) mod job_receipt;
mod jobs;
mod joint;
mod limits;
#[cfg(test)]
mod openapi;
pub(crate) mod ops;
mod orgs;
mod origins;
mod packages;
mod passkeys;
mod public_links;
pub(crate) mod public_views;
pub(crate) use public_links::{
    create_public_link, may_create_public_link, may_revoke_public_link, public_link_body_terms,
    public_link_terms, revoke_public_link, PublicLinkBody,
};
mod recovery;
pub(crate) use recovery::set_recovery_code;
pub(crate) mod relay;
mod restore;
mod sign_up;
mod undo;
mod update_policies;
pub(crate) mod upgrades;
pub(crate) mod view_stream;
mod watches;

pub(crate) use approvals::{
    outbound_release_fresh, refuse_egress_off, refuse_operator_managed, set_egress,
    set_outbound_approval, set_release_approval, EgressBody, OutboundApprovalBody,
    ReleaseApprovalBody,
};
// `POST /apps/{app}/egress`, routed beside its `GET` in `upgrades::routes`.
use approvals::app_set_egress;
pub(crate) use apps::judge_adds;
pub(crate) use exports::ExportLimits;
pub(crate) use internal::request_peer;
pub(crate) use limits::ApiLimits;
pub(crate) use orgs::{
    create_invite, create_org, delete_org, redeem_invite, remove_member, remove_member_teams,
    rename_org, revoke_invite, scope_apps, set_all_apps, set_capabilities, set_member_role,
    set_member_teams, CapabilitiesBody, InviteBody,
};
pub(crate) use public_links::VisitorLimits;
pub(crate) use sign_up::SignUpLimit;
pub use sign_up::SIGN_UPS_PER_MINUTE;
pub(crate) use update_policies::{approve_upgrade, approver_of, set_upgrade_policy};
pub(crate) use upgrades::{
    adds_to, move_class, refuse_stalled, unit_plan, update_view, upgrade_app, upgrade_refusal,
    upgrade_unit, UpgradeBody,
};
// The request bodies the OpenAPI registry names as `super::<Body>`.
#[cfg(test)]
use {
    approvals::{OpsDeadlineBody, OpsManagedPackageBody, OpsOutboundBody, OpsReleaseBody},
    apps::{
        AccessBody, AppAttestQuery, AppInviteBody, AppListQuery, CreateAppBody, MoveBody,
        TransferBody,
    },
    auth::{
        AddPasskeyFinish, AliasBody, ApiKeyBody, AssertionBody, LoginBegin, PasskeyLabelBody,
        RefreshBody, RegisterBegin, RegisterFinish,
    },
    backup_keys::{BackupKeyBody, OpsBackupKeyBody},
    calls::{EventsQuery, IntentBody, MethodBody, PresenceBody, ViewBody},
    deployments::{
        ClusterOwnerBody, DeployerBody, DeploymentBody, DeploymentGateBody, DeploymentSecretBody,
        DeploymentSignUpBody, DeploymentTransferBody, OfferBody,
    },
    joint::{JointAccountBody, JointApproveBody, JointWithdrawBody},
    ops::{
        AppNamesBody, BackupQuery, JointSettingBody, NodeBody, OperatorSecretBody,
        OperatorSecretChange, PoolsBody, PricesBody, ReplicaBody,
    },
    orgs::{
        AllAppsBody, MemberBody, MembersQuery, OrgBody, OrgSettingsBody, RenameOrgBody,
        ScopeAppsBody, TeamBody, TeamDeleteBody, TeamIdsBody, TeamMemberBody, TeamRowsBody,
        TeamUpdateBody,
    },
    packages::{AccountInstallBody, InstallBody, PublisherBody, UploadQuery},
    recovery::{
        ChangeBody, ChangeFinishBody, RecoveryBegin, RecoveryFinish, RecoveryKeyBody,
        RecoveryStart, RecoveryStartBody,
    },
    sign_up::{OpsSignUpInviteBody, SignUpBody, SignUpInviteBody},
    update_policies::{UpgradeApprovalBody, UpgradePolicyBody},
    upgrades::{OpsUpgradeBody, OrgUpgradeBody, PublisherUpgradeBody},
};

/// The area modules `router` merges (`.merge(<area>::routes())`) and their
/// sources, for the tests that read the route table from source (`openapi`,
/// `metrics`).
#[cfg(test)]
pub(crate) const AREA_SOURCES: &[(&str, &str)] = &[
    ("app_export", include_str!("api/app_export.rs")),
    ("approvals", include_str!("api/approvals.rs")),
    ("backup_keys", include_str!("api/backup_keys.rs")),
    ("bytes_egress", include_str!("api/bytes_egress.rs")),
    ("apps", include_str!("api/apps.rs")),
    ("auth", include_str!("api/auth.rs")),
    ("calls", include_str!("api/calls.rs")),
    ("deployments", include_str!("api/deployments.rs")),
    ("embed_sites", include_str!("api/embed_sites.rs")),
    ("internal", include_str!("api/internal.rs")),
    ("joint", include_str!("api/joint.rs")),
    ("ops", include_str!("api/ops.rs")),
    ("orgs", include_str!("api/orgs.rs")),
    ("packages", include_str!("api/packages.rs")),
    ("public_links", include_str!("api/public_links.rs")),
    ("public_views", include_str!("api/public_views.rs")),
    ("recovery", include_str!("api/recovery.rs")),
    ("sign_up", include_str!("api/sign_up.rs")),
    ("undo", include_str!("api/undo.rs")),
    ("update_policies", include_str!("api/update_policies.rs")),
    ("upgrades", include_str!("api/upgrades.rs")),
    ("watches", include_str!("api/watches.rs")),
];

/// A ceremony a node started. Its id names that node (`{node}.{random}`): the
/// ceremony may finish on any node, which takes the challenge from the one that
/// holds it (`internal/challenge/take`), so a challenge is still used once.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Pending {
    Register {
        challenge: [u8; 32],
        name: String,
        expires: u64,
    },
    /// A sign-in: its challenge is the statement's, which states the
    /// session it opens ([`NewSession`]).
    Login {
        challenge: [u8; 32],
        expires: u64,
        statement: crate::proof::Statement,
        session: NewSession,
        /// The step-ups the statement also approves (`login/begin { then }`).
        #[serde(default)]
        then: Vec<crate::types::SignInFollowUp>,
    },
    /// A sign-up whose passkey is registered and must now sign the account
    /// it creates (`account:<id> / __create_account`).
    SignUp {
        challenge: [u8; 32],
        expires: u64,
        statement: crate::proof::Statement,
        account: Box<Account>,
        session: NewSession,
        app: Option<String>,
        /// The registered origin the sign-up came from, which the session
        /// names (`SessionClaims::origin`).
        #[serde(default)]
        origin: Option<String>,
        /// That origin's registration (`SessionClaims::registration`).
        #[serde(default)]
        registration: String,
    },
    AddPasskey {
        challenge: [u8; 32],
        account: String,
        expires: u64,
    },
    /// An account recovery's start: the account the code named at begin,
    /// and the code's public key (never the code), which the start's code
    /// must match.
    RecoverStart {
        challenge: [u8; 32],
        account: String,
        recovery_key: String,
        expires: u64,
    },
    /// An account recovery's finish: a sign-in challenge stating the session
    /// it opens ([`NewSession`]), for the account the request named, if any.
    RecoverFinish {
        challenge: [u8; 32],
        expires: u64,
        statement: crate::proof::Statement,
        session: NewSession,
        account: Option<String>,
    },
    Confirm {
        challenge: [u8; 32],
        app: String,
        method: String,
        args: Vec<u8>,
        /// The challenge's nonce (base64url): logged with the consent, so
        /// `apply` can rebuild the challenge.
        nonce: String,
        account: String,
        expires: u64,
        /// What the retry needs that is not signed and never logged (a new
        /// API key, an invite token, the registered credential), for a
        /// step-up whose arguments the node made (`consent_minted`).
        #[serde(default)]
        carry: Option<Value>,
    },
}

impl Pending {
    const fn expires(&self) -> u64 {
        match self {
            Self::Register { expires, .. }
            | Self::Login { expires, .. }
            | Self::SignUp { expires, .. }
            | Self::AddPasskey { expires, .. }
            | Self::RecoverStart { expires, .. }
            | Self::RecoverFinish { expires, .. }
            | Self::Confirm { expires, .. } => *expires,
        }
    }

    /// The account whose holder the ceremony is for, when the caller proved
    /// it (a session, an API key, a recovery code): such ceremonies draw on
    /// that account's budget, the rest on the anonymous one.
    fn account(&self) -> Option<&str> {
        match self {
            Self::AddPasskey { account, .. }
            | Self::RecoverStart { account, .. }
            | Self::Confirm { account, .. } => Some(account),
            Self::Register { .. }
            | Self::Login { .. }
            | Self::SignUp { .. }
            | Self::RecoverFinish { .. } => None,
        }
    }
}

/// The response header naming an app's leader on a call a replica that does not lead answered
/// (`Node::app_leader_hint`): where a client may send the method's next calls
/// ([Clients are sent to the leader](https://calimero-network.github.io/core/protocol/write-path/#clients-are-sent-to-the-leader)).
pub const LEADER_HEADER: &str = "x-calimero-leader";

/// `answer` with [`LEADER_HEADER`] naming `app`'s leader, when this node knows a leader other
/// than itself.
pub(crate) fn with_leader_hint(
    node: &Node,
    app: &crate::types::AppRecord,
    mut answer: Response,
) -> Response {
    let Some(leader) = node.app_leader_hint(app) else {
        return answer;
    };
    if let Ok(value) = axum::http::HeaderValue::from_str(&leader) {
        let _prev = answer.headers_mut().insert(LEADER_HEADER, value);
    }
    answer
}

/// The most ceremonies a node holds open for callers it does not know yet (sign-in,
/// sign-up, a recovery's finish). Each lives at most `CHALLENGE_TTL`; past this a new one
/// displaces the oldest of the caller holding the most (`admit_pending`), so the pool never
/// grows without bound and a flood never locks the others out. Ceremonies of known accounts
/// do not count here, so a full anonymous pool never blocks an account's step-up.
pub const MAX_PENDING_CHALLENGES: usize = 10_000;
/// The most anonymous ceremonies one sealed session holds open; its next
/// begin displaces its own oldest. A client has a few at once (a sign-in, a
/// sign-up, a recovery), so a session that begins more only loses its own.
pub const MAX_CEREMONIES_PER_SESSION: usize = 16;
/// The most ceremonies a node holds open for known accounts, all together;
/// past this a new one displaces the oldest of the account holding the most
/// (`admit_pending`), so accounts filling the pool never lock another out.
pub const MAX_ACCOUNT_CHALLENGES: usize = 10_000;
/// The most ceremonies a node holds open for one account; its next step-up
/// displaces its own oldest. A person approves a few at once (a call, a key,
/// a passkey), so an account that opens more only loses its own.
pub const MAX_CHALLENGES_PER_ACCOUNT: usize = 8;

/// A ceremony this node holds open, with the sealed session that began it
/// (`None` on a plain request, which only a `--dev` node serves) and its place
/// in the order ceremonies were begun, oldest first.
#[derive(Debug)]
struct Held {
    pending: Pending,
    session: Option<SealedSession>,
    order: u64,
}

/// Where a session that holds anonymous ceremonies ranks for displacement:
/// how many it holds, then its oldest ceremony's order, reversed, so the
/// greatest is the biggest holder and, among equals, the one with the oldest.
type Rank = (usize, Reverse<u64>, Option<SealedSession>);

/// Where an account that holds ceremonies ranks for displacement, as [`Rank`].
type AccountRank = (usize, Reverse<u64>, String);

/// The ceremonies a node holds open ([`Pending`]), indexed so a begin, a take,
/// an expiry and the displacement a full budget calls for each cost
/// O(log n): a flood fills the pool, so nothing here scans it.
#[derive(Debug, Default)]
pub struct Ceremonies {
    held: HashMap<String, Held>,
    /// Every ceremony by expiry, then order: what [`Self::expire`] drops.
    expiry: BTreeMap<(u64, u64), String>,
    /// The anonymous ceremonies of each session, by order (oldest first).
    sessions: HashMap<Option<SealedSession>, BTreeMap<u64, String>>,
    /// Each session in `sessions`, ranked ([`Rank`]).
    ranking: BTreeSet<Rank>,
    anonymous: usize,
    /// The ceremonies of each known account, by order (oldest first).
    accounts: HashMap<String, BTreeMap<u64, String>>,
    /// Each account in `accounts`, ranked ([`AccountRank`]).
    account_ranking: BTreeSet<AccountRank>,
    account_total: usize,
    next: u64,
}

impl Ceremonies {
    /// The ceremony `id` names, if this node holds it.
    pub fn get(&self, id: &str) -> Option<&Pending> {
        self.held.get(id).map(|h| &h.pending)
    }

    /// How many ceremonies this node holds open.
    pub fn len(&self) -> usize {
        self.held.len()
    }

    /// Whether this node holds no ceremony open.
    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    fn insert(&mut self, id: String, pending: Pending, session: Option<SealedSession>) {
        let order = self.next;
        self.next += 1;
        let _prev = self.expiry.insert((pending.expires(), order), id.clone());
        match pending.account() {
            None => {
                self.unrank(session);
                let _prev = self
                    .sessions
                    .entry(session)
                    .or_default()
                    .insert(order, id.clone());
                self.anonymous += 1;
                self.rank(session);
            }
            Some(account) => {
                self.unrank_account(account);
                let _prev = self
                    .accounts
                    .entry(account.to_owned())
                    .or_default()
                    .insert(order, id.clone());
                self.account_total += 1;
                self.rank_account(account);
            }
        }
        let _prev = self.held.insert(
            id,
            Held {
                pending,
                session,
                order,
            },
        );
    }

    /// Take the ceremony `id` names out of every index.
    fn remove(&mut self, id: &str) -> Option<Pending> {
        let h = self.held.remove(id)?;
        let _expiry = self.expiry.remove(&(h.pending.expires(), h.order));
        match h.pending.account() {
            None => {
                self.unrank(h.session);
                if let Some(mine) = self.sessions.get_mut(&h.session) {
                    let _id = mine.remove(&h.order);
                    if mine.is_empty() {
                        let _gone = self.sessions.remove(&h.session);
                    }
                }
                self.anonymous = self.anonymous.saturating_sub(1);
                self.rank(h.session);
            }
            Some(account) => {
                self.unrank_account(account);
                if let Some(mine) = self.accounts.get_mut(account) {
                    let _id = mine.remove(&h.order);
                    if mine.is_empty() {
                        let _gone = self.accounts.remove(account);
                    }
                }
                self.account_total = self.account_total.saturating_sub(1);
                self.rank_account(account);
            }
        }
        Some(h.pending)
    }

    fn rank_of(&self, session: Option<SealedSession>) -> Option<Rank> {
        let mine = self.sessions.get(&session)?;
        let (&oldest, _) = mine.first_key_value()?;
        Some((mine.len(), Reverse(oldest), session))
    }

    fn unrank(&mut self, session: Option<SealedSession>) {
        if let Some(rank) = self.rank_of(session) {
            let _was = self.ranking.remove(&rank);
        }
    }

    fn rank(&mut self, session: Option<SealedSession>) {
        if let Some(rank) = self.rank_of(session) {
            let _new = self.ranking.insert(rank);
        }
    }

    fn account_rank_of(&self, account: &str) -> Option<AccountRank> {
        let mine = self.accounts.get(account)?;
        let (&oldest, _) = mine.first_key_value()?;
        Some((mine.len(), Reverse(oldest), account.to_owned()))
    }

    fn unrank_account(&mut self, account: &str) {
        if let Some(rank) = self.account_rank_of(account) {
            let _was = self.account_ranking.remove(&rank);
        }
    }

    fn rank_account(&mut self, account: &str) {
        if let Some(rank) = self.account_rank_of(account) {
            let _new = self.account_ranking.insert(rank);
        }
    }

    /// The oldest ceremony `account` holds.
    fn oldest_of_account(&self, account: &str) -> Option<String> {
        self.accounts
            .get(account)
            .and_then(BTreeMap::first_key_value)
            .map(|(_, id)| id.clone())
    }

    /// The oldest anonymous ceremony `session` holds.
    fn oldest_of(&self, session: Option<SealedSession>) -> Option<String> {
        self.sessions
            .get(&session)
            .and_then(BTreeMap::first_key_value)
            .map(|(_, id)| id.clone())
    }

    /// Drop the ceremonies expired at `now`.
    fn expire(&mut self, now: u64) {
        while let Some(id) = self
            .expiry
            .first_key_value()
            .filter(|((expires, _), _)| *expires <= now)
            .map(|(_, id)| id.clone())
        {
            let _expired = self.remove(&id);
        }
    }
}

/// Hold `pending` and answer its id. `session` is the sealed session an
/// anonymous ceremony was begun in, which its limit is keyed on; a known
/// account's ceremony draws on that account's budget instead, and passes `None`.
fn put_pending(
    node: &Node,
    pending: Pending,
    session: Option<SealedSession>,
) -> Result<String, ApiError> {
    let id = format!("{}.{}", node.config.node_id, b64url(&random::<16>()));
    let mut c = node
        .challenges
        .lock()
        .map_err(|_| ApiError::internal("challenge store poisoned"))?;
    admit_pending(&mut c, &pending, session, now_secs())?;
    c.insert(id.clone(), pending, session);
    Ok(id)
}

/// Drop expired ceremonies, then make room for `pending` in its budget.
///
/// An anonymous ceremony is never refused: past its session's
/// `MAX_CEREMONIES_PER_SESSION` it displaces that session's oldest, and in a
/// full pool the oldest of the session holding the most. A flood from one
/// session only replaces its own; one spread over many sessions, each opened
/// by a handshake the sealed layer rate-limits, displaces the oldest first, so
/// another client's ceremony lives at least as long as the flood takes to
/// begin `MAX_PENDING_CHALLENGES` after it. The peer's IP is no key: the node
/// serves plain HTTP behind whatever TLS front the operator runs, where every
/// client has the front's address, and `X-Forwarded-For` is written outside
/// the TD by whoever relays the request.
///
/// A known account's ceremony is never refused either: past its
/// `MAX_CHALLENGES_PER_ACCOUNT` it displaces that account's oldest, and in a
/// full pool the oldest of the account holding the most. Accounts are made
/// by sign-up, so many of them filling the pool only displace their own
/// oldest first, never lock another account's step-up out.
fn admit_pending(
    c: &mut Ceremonies,
    pending: &Pending,
    session: Option<SealedSession>,
    now: u64,
) -> Result<(), ApiError> {
    c.expire(now);
    let Some(account) = pending.account() else {
        let mine = c.sessions.get(&session).map_or(0, BTreeMap::len);
        // A plain request's (`None`, a `--dev` node only) count together and
        // have no share of their own.
        let victim = if session.is_some() && mine >= MAX_CEREMONIES_PER_SESSION {
            c.oldest_of(session)
        } else if c.anonymous >= MAX_PENDING_CHALLENGES {
            c.ranking
                .last()
                .and_then(|&(_, _, biggest)| c.oldest_of(biggest))
        } else {
            None
        };
        if let Some(id) = victim {
            let _displaced = c.remove(&id);
        }
        return Ok(());
    };
    let mine = c.accounts.get(account).map_or(0, BTreeMap::len);
    let victim = if mine >= MAX_CHALLENGES_PER_ACCOUNT {
        c.oldest_of_account(account)
    } else if c.account_total >= MAX_ACCOUNT_CHALLENGES {
        c.account_ranking
            .last()
            .and_then(|(_, _, biggest)| c.oldest_of_account(biggest))
    } else {
        None
    };
    if let Some(id) = victim {
        let _displaced = c.remove(&id);
    }
    Ok(())
}

/// What the node that holds `id` (`<node>.<random>`: a ceremony, a consent or an account request)
/// answers to `ask` on its internal route `path`; `None` when this node holds it. An id that names
/// no replica is `unknown`.
pub(crate) async fn ask_holder(
    node: &Node,
    id: &str,
    path: &str,
    ask: &Value,
    unknown: fn() -> ApiError,
) -> Result<Option<Value>, ApiError> {
    let holder = id
        .split_once('.')
        .and_then(|(n, _)| n.parse::<u64>().ok())
        .ok_or_else(unknown)?;
    if holder == node.config.node_id {
        return Ok(None);
    }
    let addr = node
        .sys(|s| s.replica_node(&holder).map(|n| n.addr.clone()))
        .ok_or_else(unknown)?;
    node.peer_post(&addr, path, ask)
        .await
        .map(Some)
        .map_err(|e| match e.downcast::<ApiError>() {
            Ok(api) => api,
            Err(e) => {
                ApiError::unavailable(&format!("the node that holds this did not answer: {e}"))
            }
        })
}

fn unknown_challenge() -> ApiError {
    ApiError::bad_request(
        "UNKNOWN_CHALLENGE",
        "unknown or used challenge; start the ceremony again",
    )
}

/// The ceremony `id` names, taken from this node or the node that began it.
async fn take_pending(node: &Node, id: &str) -> Result<Pending, ApiError> {
    let ask = json!({ "id": id });
    let p = match ask_holder(node, id, "internal/challenge/take", &ask, unknown_challenge).await? {
        None => take_local(node, id)?,
        Some(v) => serde_json::from_value(v).map_err(|e| ApiError::internal(&e.to_string()))?,
    };
    if p.expires() <= now_secs() {
        return Err(ApiError::bad_request(
            "EXPIRED_CHALLENGE",
            "the challenge expired",
        ));
    }
    Ok(p)
}

/// Forget ceremony `id` if this node holds it: one an account page began and then superseded,
/// so a page holds one ceremony at a time ([`crate::account_page`]).
pub(crate) fn drop_pending(node: &Node, id: &str) {
    let _gone = take_local(node, id);
}

fn take_local(node: &Node, id: &str) -> Result<Pending, ApiError> {
    node.challenges
        .lock()
        .ok()
        .and_then(|mut c| c.remove(id))
        .ok_or_else(unknown_challenge)
}

/// A package's frontend origin a ceremony comes from: one the node serves
/// under the apps domain (`app_host`), or one its manager registered
/// (`crate::origins`), a custom domain the node serves included.
#[derive(Clone, Debug)]
pub(crate) struct AppOrigin {
    pub(crate) package: String,
    pub(crate) origin: String,
    /// A registered origin's rp-id (a custom domain's too); `None` for a
    /// frontend under the apps domain, whose ceremonies use the cluster's.
    pub(crate) rp_id: Option<String>,
    /// A registered origin's registration (`SessionClaims::registration`).
    pub(crate) registration: String,
    /// The site a passkey made here is held to ([`crate::types::Account::passkey_sites`]).
    pub(crate) site: String,
    /// The names the site had under the keys its package was handed over from.
    pub(crate) earlier_sites: Vec<String>,
}

impl AppOrigin {
    /// The origin a session opened here names (`SessionClaims::origin`):
    /// only a registered one, which can be removed.
    fn registered(&self) -> Option<String> {
        self.rp_id.as_ref().map(|_| self.origin.clone())
    }
}

/// The package frontend `origin` is, if any: a served one first, else a
/// registered one whose rp-id cannot answer for the cluster's passkeys.
pub(crate) fn app_origin(node: &Node, origin: &str) -> Option<AppOrigin> {
    // One snapshot: the host's unit and the name of its site read together.
    let served = node.sys(|s| {
        let site = node.app_origin_site_in(s, origin)?;
        Some((
            s.served_site(&site),
            s.served_sites_before(&site),
            site.package,
        ))
    });
    if let Some((site, earlier_sites, package)) = served {
        return Some(AppOrigin {
            site: site?,
            earlier_sites,
            package,
            origin: origin.to_owned(),
            rp_id: None,
            registration: String::new(),
        });
    }
    let held = node.sys(|s| s.packages.package_origins.get(origin).cloned())?;
    if crate::origins::covers_cluster(&held.rp_id, &node.config.rp_id) {
        return None;
    }
    Some(AppOrigin {
        site: crate::origins::origin_site(origin, &held.registration),
        earlier_sites: Vec::new(),
        package: held.package,
        origin: origin.to_owned(),
        rp_id: Some(held.rp_id),
        registration: held.registration,
    })
}

/// The package frontend a ceremony claims to come from (unverified: the
/// ceremony is then checked against that origin). An origin this node does not
/// know is looked up again on fresh state: a package installed or an origin
/// registered through another node a moment ago is not in this node's copy of
/// the directory until it applies that entry.
async fn claimed_app(node: &Node, client_data_json: &str) -> Result<Option<AppOrigin>, ApiError> {
    let Some(origin) = calimero_identity::claimed_origin(client_data_json) else {
        return Ok(None);
    };
    if let Some(app) = app_origin(node, &origin) {
        return Ok(Some(app));
    }
    // The cluster's own origins are no app's: nothing to look up again.
    if node
        .config
        .origins
        .iter()
        .any(|o| o.trim_end_matches('/') == origin)
        || node.api_origins().contains(&origin)
    {
        return Ok(None);
    }
    // As `begin_rp_id` does for the begin.
    crate::node::require_caught_up(node.sys_fresh().await)?;
    Ok(app_origin(node, &origin))
}

/// Why a passkey held to an app's site approves nothing on the cluster's own pages
/// ([Accounts made on the account page](https://calimero-network.github.io/core/protocol/identities/#accounts-made-on-the-account-page)).
const SITE_PASSKEY_ON_THE_CLUSTER: &str = "this passkey was made inside an app and answers only there; \
     go back to the app, sign in the way you did before and add a Calimero passkey from there, then try again";
/// The `details.reason` of that refusal, which a page reads to send the person back to the app.
const SITE_PASSKEY_REASON: &str = "SITE_PASSKEY";

/// Whether a passkey registered on `site` (none: the cluster's) answers a ceremony on `app`: a
/// site's on its own site alone, whose code may hold its key; the cluster's off registered origins.
fn site_admits(site: Option<&str>, app: Option<&AppOrigin>) -> bool {
    match site {
        Some(site) => {
            app.is_some_and(|a| a.site == site || a.earlier_sites.iter().any(|e| e == site))
        }
        None => app.is_none_or(|a| a.rp_id.is_none()),
    }
}

/// The relying party for a ceremony that may come from `app`'s frontend
/// origin: a served one as well as the cluster's own origins; a registered
/// one alone, under its own rp-id.
fn rp_with(base: RelyingParty, app: Option<&AppOrigin>) -> RelyingParty {
    let mut rp = base;
    match app {
        Some(AppOrigin {
            origin,
            rp_id: Some(id),
            ..
        }) => {
            rp.id.clone_from(id);
            rp.origins = vec![origin.clone()];
        }
        Some(a) => rp.origins.push(a.origin.clone()),
        None => {}
    }
    rp
}

fn rp(node: &Node) -> RelyingParty {
    RelyingParty {
        id: node.config.rp_id.clone(),
        origins: node.config.origins.clone(),
        require_uv: false,
    }
}

/// A confirmation (step-up) needs the user verified (PIN or biometric), not
/// just present: a touch alone is not consent to a confirm method.
pub(crate) fn rp_step_up(node: &Node) -> RelyingParty {
    RelyingParty {
        require_uv: true,
        ..rp(node)
    }
}

/// Who is calling, from the `Authorization` header.
#[derive(Clone, Debug)]
pub struct Principal {
    pub caller: Caller,
    pub session: Option<SessionClaims>,
    pub api_key: Option<ApiKeyRecord>,
    /// The verified release of the node that signed the session: it reaches only the apps whose owner approved that release.
    pub issuer_release: Option<String>,
    /// The node's consent page acting for the account a consent request
    /// names (`consent_page`): no session of its own, so every action it
    /// takes is a step-up, and the step-up may come from the node's own
    /// origins as well as the cluster's.
    pub consent_page: bool,
    /// The system index the request's read-index round named (`None`: no
    /// leader answered, or no round was made for it). Every system write
    /// committed before the request arrived is at or below it, so the other
    /// checks made for the request, here or on the app's leader
    /// (`CallRequest::sys_index`), wait to apply it instead of running a
    /// round of their own (`Node::sys_fresh_from`, which gives the argument).
    pub sys_index: Option<u64>,
    /// The member asking, when `caller` is a joint account ([`joint::as_joint`]): a consent of
    /// this principal is its members' approvals.
    pub(crate) joint_member: Option<String>,
}

impl Principal {
    pub(crate) fn account(&self) -> Result<String, ApiError> {
        self.caller
            .account()
            .map(str::to_owned)
            .ok_or_else(|| ApiError::unauthenticated("sign in first"))
    }

    /// Whether `gate`, which admitted this principal to `app` with method `*`, still
    /// would on `s`, the facts that can change since judged again: the session not ended
    /// and its passkey, origin and issuing release still holding; the API key not revoked
    /// or expired, and still admitting the app, which may change package or organization; the
    /// account still reaching the app. What cannot change (a signature) is not. A visitor
    /// opens only an event stream ([`EVENTS_GATE`]), and is still admitted while its public
    /// link admits visitors to `app_id`. A session token's
    /// own expiry does not end a stream: it is a refresh, not a revocation. For a stream,
    /// through [`still_admitted`]. `app` and `org` are the records the organization's own group
    /// holds.
    fn admitted_on(
        &self,
        node: &Node,
        app: &crate::types::AppRecord,
        org: Option<&crate::types::Org>,
    ) -> bool {
        let now = now_secs();
        if let Caller::Visitor { link, .. } = &self.caller {
            return app.access.admitting_link(link, org, now).is_some();
        }
        let credential = |s: &SystemState| match (&self.session, &self.api_key) {
            (Some(c), _) => {
                !s.sessions.is_revoked(&c.session)
                    && c.passkey
                        .as_ref()
                        .is_none_or(|k| s.accounts.credentials.get(k).as_ref() == Some(&c.account))
                    && self.origin_admits(s, Some(&app.app_id))
                    && self
                        .issuer_release
                        .as_ref()
                        .is_none_or(|r| s.release_may_hold_in(app, Some(r), org))
            }
            (None, Some(k)) => {
                k.expires_at > now
                    && s.key_admits(k, app)
                    && s.accounts
                        .api_keys
                        .values()
                        .any(|r| r.key_id == k.key_id && r.account == k.account)
            }
            (None, None) => !matches!(self.caller, Caller::Visitor { .. }),
        };
        let site = self.site();
        node.sys(credential) && admitted_by(node, (app, org), self.caller.account(), site.as_ref())
    }

    /// Whether this principal reaches `app` on `s`: through a grant to its account, or, a
    /// session opened under one of `app`'s own origin registrations, through its site grant.
    pub(crate) fn reaches(
        &self,
        s: &SystemState,
        app: &crate::types::AppRecord,
        org: Option<&crate::types::Org>,
    ) -> bool {
        s.may_reach(app, self.caller.account(), org)
            || self.site().is_some_and(|site| s.site_reaches(app, &site))
    }

    /// The origin registration this session was opened under, if a registered origin opened it.
    pub(crate) fn site(&self) -> Option<crate::origins::SiteSession> {
        site_of(self.session.as_ref()?)
    }

    /// How this session or API key reached the instance ([`Reach`]).
    pub(crate) fn reach(&self) -> Reach {
        Reach::of(self.session.as_ref(), self.api_key.as_ref())
    }

    /// Whether the caller is an upgrade key ([`ApiKeyRecord::upgrades`]).
    pub(crate) fn upgrade_key(&self) -> bool {
        self.api_key.as_ref().is_some_and(|k| k.upgrades.is_some())
    }

    /// The name the caller's uploads are recorded under: the account.
    pub(crate) fn uploader(&self) -> Option<String> {
        self.caller.account().map(str::to_owned)
    }

    /// The package a session opened on that package's frontend origin is
    /// bound to: it reaches that package's apps only.
    pub(crate) fn bound_app(&self) -> Option<&str> {
        self.session.as_ref().and_then(|s| s.app.as_deref())
    }

    /// The one package this principal uses: a page session's ([`Self::bound_app`]) or an app
    /// key's ([`ApiKeyRecord::package`]).
    pub(crate) fn only_package(&self) -> Option<&str> {
        self.bound_app()
            .or_else(|| self.api_key.as_ref()?.package.as_deref())
    }

    /// The one organization a package key is held to ([`ApiKeyRecord::org`]).
    pub(crate) fn only_org(&self) -> Option<&str> {
        self.api_key.as_ref()?.org.as_deref()
    }

    /// Refuse a key held to another organization as one not in `org`.
    pub(crate) fn within_org(&self, org: &str) -> Result<(), ApiError> {
        match self.only_org() {
            Some(only) if only != org => Err(ApiError::not_found("no such organization")),
            _ => Ok(()),
        }
    }

    /// Whether the registration of the origin this session was opened under admits
    /// `app_id` (`None`: no one instance, such as a team or a new instance): an
    /// instance's origin admits that instance alone, and one removed or registered anew nothing.
    pub(crate) fn origin_admits(&self, s: &SystemState, app_id: Option<&str>) -> bool {
        let Some(c) = &self.session else {
            return true;
        };
        let Some(origin) = c.origin.as_deref() else {
            return true;
        };
        s.origin_registration(origin, c.app.as_deref(), &c.registration)
            .is_some_and(|o| o.app.as_deref().is_none_or(|i| Some(i) == app_id))
    }

    /// The instance whose own origin this session was opened on, while its registration holds.
    pub(crate) fn site_instance(&self, s: &SystemState) -> Option<AppId> {
        let c = self.session.as_ref()?;
        s.origin_registration(c.origin.as_deref()?, c.app.as_deref(), &c.registration)?
            .app
            .clone()
    }

    /// Refuse a package-bound session and a package key: credentials, keys, approvals and
    /// upgrades are the account holder's, on the cluster's own origin.
    fn unbound(&self) -> Result<(), ApiError> {
        match self.only_package() {
            Some(_) if self.api_key.is_some() => Err(ApiError::forbidden(
                "this API key uses one app only; this needs an unscoped key or a passkey session",
            )),
            Some(_) => Err(ApiError::forbidden(
                "a session opened on an app's frontend can use that app only; do this on the cluster's own page",
            )),
            None => Ok(()),
        }
    }

    /// Whether this principal is an API key held to some methods: it calls those, and reads
    /// nothing else of its account or of an organization.
    pub(crate) fn methods_only(&self) -> bool {
        self.api_key
            .as_ref()
            .is_some_and(ApiKeyRecord::method_scoped)
    }

    /// Refuse an API key held to some methods ([`Self::methods_only`]) where an account's or an
    /// organization's own records are read.
    pub(crate) fn beyond_methods(&self) -> Result<(), ApiError> {
        if self.methods_only() {
            return Err(ApiError::forbidden(
                "this API key is scoped to methods: it calls those, and reads nothing of the account or its organizations",
            ));
        }
        Ok(())
    }

    /// Refuse a session opened on one instance's own site, and a key held to some methods: each
    /// reaches what it was made for, nothing of the organization's or the account's past it.
    pub(crate) fn beyond_instance(&self, node: &Node) -> Result<(), ApiError> {
        self.beyond_methods()?;
        if node.sys(|s| self.origin_admits(s, None)) {
            return Ok(());
        }
        Err(ApiError::forbidden(
            "a session opened on an instance's own site reaches that instance only; do this on the cluster's own page",
        ))
    }

    /// Whether this principal may change `team` of `org` as `reach` says: a
    /// package-bound session only a team of its own package's, the org's
    /// app team for that package ([`crate::types::Org::package_of_team`])
    /// or one below it, so an app's frontend runs its own channels.
    /// Who may do the change itself is judged where it applies, as for any
    /// session; this only keeps the session to its package's teams.
    pub(crate) async fn within_team(
        &self,
        node: &Node,
        org: &str,
        team: &str,
        reach: OwnTeam,
    ) -> Result<(), ApiError> {
        let Some(pkg) = self.bound_app() else {
            return Ok(());
        };
        let refused = || {
            ApiError::forbidden(
                "a session opened on an app's frontend changes only that app's own teams; do this on the cluster's own page",
            )
        };
        if !node.sys(|s| self.origin_admits(s, None)) {
            return Err(refused());
        }
        crate::node::require_caught_up(node.org_fresh_from(self.sys_index, org).await)?;
        let (own, app_team, apps) = node.sys_with_org(org, |s, o| {
            let Some((package, app_team)) = o
                .and_then(|o| o.package_of_team(team))
                .map(|(p, top)| (p == pkg, top))
            else {
                return (false, false, Vec::new());
            };
            let apps = match reach {
                OwnTeam::BelowHoldingOwnApps => s
                    .team_apps_at(o, team)
                    .iter()
                    .filter_map(|a| s.apps.records.get(a).cloned())
                    .collect(),
                OwnTeam::AppTeamOrBelow | OwnTeam::Below => Vec::new(),
            };
            (package, app_team, apps)
        });
        if !own || (app_team && reach != OwnTeam::AppTeamOrBelow) {
            return Err(refused());
        }
        // A delete takes the apps below the team: only its own package's.
        for app in &apps {
            self.within(node, app).map_err(|_| refused())?;
        }
        Ok(())
    }

    /// Whether this principal reads organization `o` at all: a package-bound
    /// session or a package key only one that holds its package, with an app team for it or an
    /// instance running a release of it, so one app's frontend reads nothing
    /// of its person's other organizations (they answer `404`, as one they
    /// are not in). See [sessions and authority](https://calimero-network.github.io/core/protocol/sessions-and-authority/#what-an-apps-frontend-session-may-call).
    pub(crate) fn reads_org(&self, s: &SystemState, o: &crate::types::Org) -> bool {
        if self.within_org(&o.org_id).is_err() {
            return false;
        }
        let Some(pkg) = self.only_package() else {
            return true;
        };
        o.teams.values().any(|t| t.app_package() == Some(pkg))
            || s.apps
                .records
                .values()
                .any(|a| a.org == o.org_id && s.runs_package(a, pkg))
    }

    /// Whether this principal reads `team` of `o`: a package-bound session or a package key only
    /// its package's app team or a team below it ([`crate::types::Org::package_of_team`]).
    pub(crate) fn reads_team(&self, o: &crate::types::Org, team: &str) -> bool {
        self.within_org(&o.org_id).is_ok()
            && self
                .only_package()
                .is_none_or(|pkg| o.package_of_team(team).is_some_and(|(p, _)| p == pkg))
    }

    /// Whether this principal may touch `app` at all: a package-bound
    /// session only an app running a release of its package, and an API key
    /// only one its limits admit ([`SystemState::key_admits`]), on every route
    /// that names an app, not only [`gate`]'s: security review, a key's scope
    /// skipped on the record, metadata, alias and delegation routes.
    pub(crate) fn within(
        &self,
        node: &Node,
        app: &crate::types::AppRecord,
    ) -> Result<(), ApiError> {
        self.in_scope(node, app)?;
        // A session vouches for its account only where the node that signed
        // it may hold the data: a node on an unapproved release cannot mint
        // its way into an app.
        if let Some(release) = &self.issuer_release {
            if !node.sys_with_org(&app.org, |s, org| {
                s.release_may_hold_in(app, Some(release), org)
            }) {
                return Err(ApiError::unauthenticated(
                    "this session was signed by a node whose release is not approved for this app; sign in again",
                ));
            }
        }
        Ok(())
    }

    /// [`Self::within`] without the session's release: whether the key, page or site this
    /// principal is held to admits `app`, for what a person takes back without opening the app.
    pub(crate) fn in_scope(
        &self,
        node: &Node,
        app: &crate::types::AppRecord,
    ) -> Result<(), ApiError> {
        if self
            .api_key
            .as_ref()
            .is_some_and(|k| !node.sys(|s| s.key_admits(k, app)))
        {
            return Err(key_not_scoped());
        }
        if !node.sys(|s| self.origin_admits(s, Some(&app.app_id))) {
            return Err(ApiError::not_found("no such app"));
        }
        match self.bound_app() {
            None => Ok(()),
            Some(pkg)
                if node
                    .release_of_app(app)
                    .is_some_and(|r| r.at.package == pkg) =>
            {
                Ok(())
            }
            Some(_) => Err(ApiError::not_found("no such app")),
        }
    }
}

impl Principal {
    /// Refuse an API key that may not change settings: a read-only key, or one
    /// scoped to some methods (a setting is none of them). App metadata and
    /// aliases are settings; calls go through [`gate`].
    pub(crate) fn settings_write(&self) -> Result<(), ApiError> {
        match &self.api_key {
            Some(k) if k.read_only => Err(ApiError::forbidden("read-only API key")),
            Some(k) if k.method_scoped() => Err(ApiError::forbidden(
                "this API key is scoped to methods; changing settings needs an unscoped key or a passkey session",
            )),
            _ => Ok(()),
        }
    }

    /// Refuse to change `alias` of `account` while it names an app this principal may not touch.
    pub(crate) fn within_alias(
        &self,
        node: &Node,
        account: &str,
        alias: &str,
    ) -> Result<(), ApiError> {
        let named = node.sys(|s| {
            let account = s.accounts.records.get(account)?;
            s.apps.records.get(account.aliases.get(alias)?).cloned()
        });
        named.map_or(Ok(()), |app| self.in_scope(node, &app))
    }

    /// Refuse a scoped API key (to apps, methods or reads): what reaches past
    /// one app, such as an organization's settings, needs an unscoped key or
    /// a passkey session, as installing does ([`installer`]).
    pub(crate) fn unscoped(&self) -> Result<(), ApiError> {
        match &self.api_key {
            Some(k) if key_scoped(k) => Err(ApiError::forbidden(
                "this API key is scoped; this needs an unscoped key or a passkey session",
            )),
            _ => Ok(()),
        }
    }
}

/// Whether `key` is less than its account's own: held to apps, a package, methods or reads.
const fn key_scoped(key: &ApiKeyRecord) -> bool {
    key.read_only || key.apps.is_some() || key.package.is_some() || key.method_scoped()
}

fn key_not_scoped() -> ApiError {
    ApiError::forbidden("API key not scoped to this app")
}

/// Which of its own package's teams a package-bound session may change
/// ([`Principal::within_team`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum OwnTeam {
    /// The package's app team or a team below it: its rows (members), a
    /// parent for a new channel, an app's team.
    AppTeamOrBelow,
    /// A team below the app team, never the app team itself, whose name,
    /// mark, place and openness are the organization's admins'.
    Below,
    /// A team below the app team whose subtree holds only the package's own
    /// apps: deleting it takes them.
    BelowHoldingOwnApps,
}

/// The organization step-ups a package-bound session may make, each over
/// the team its arguments name (`team`), as [`Principal::within_team`]
/// judges it. The routes judge it first; [`step_up`] judges it again, so no
/// other organization consent is ever asked of such a session.
const BOUND_TEAM_STEP_UPS: &[(&str, OwnTeam)] = &[
    ("__set_team_member", OwnTeam::AppTeamOrBelow),
    ("__remove_team_member", OwnTeam::AppTeamOrBelow),
    ("__delete_team", OwnTeam::BelowHoldingOwnApps),
];

/// [`person`], and never a package-bound session.
async fn holder(node: &Node, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = person(node, headers).await?;
    p.unbound()?;
    Ok(p)
}

/// Who is calling, refusing a key made for one thing: an upgrade key upgrades one app
/// (`POST /apps/{app}/upgrade`, [`credential`]) and a pipeline-scoped key
/// ([`ApiKeyRecord::pipeline_scoped`]) calls its methods ([`gate`]); both are refused
/// everywhere else, reads included.
async fn principal(node: &Node, headers: &HeaderMap) -> Result<Option<Principal>, ApiError> {
    let p = credential(node, headers).await?;
    if p.as_ref().is_some_and(Principal::upgrade_key) {
        return Err(upgrade_key_only());
    }
    // A key stored with a pipeline scope calls its methods through `gate` and does nothing else.
    if p.as_ref()
        .and_then(|p| p.api_key.as_ref())
        .is_some_and(ApiKeyRecord::pipeline_scoped)
    {
        return Err(ApiError::forbidden(
            "this API key has a pipeline scope: it calls only the methods it names",
        ));
    }
    // A visitor's credential opens its instance's public methods (`gate`) and nothing else.
    if p.as_ref()
        .is_some_and(|p| matches!(p.caller, Caller::Visitor { .. }))
    {
        return Err(visitor_only());
    }
    Ok(p)
}

/// What a visitor's credential gets on any route but its instance's calls and views.
fn visitor_only() -> ApiError {
    ApiError::new(
        403,
        public_links::VISITOR_ONLY,
        "a visitor through a public link calls only the instance's public methods",
    )
}

/// What an upgrade key gets on any route but its app's upgrade.
fn upgrade_key_only() -> ApiError {
    ApiError::new(
        403,
        "UPGRADE_KEY_ONLY",
        "this API key upgrades one app and does nothing else",
    )
}

/// The bearer token of the `Authorization` header.
fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get("authorization").and_then(|v| v.to_str().ok())?;
    Some(value.strip_prefix("Bearer ").unwrap_or(value).trim())
}

/// Who is calling, from the `Authorization` header, upgrade keys included.
///
/// A credential is judged on the cluster's latest system state (a read index,
/// [`Node::sys_fresh_index`]): a session or key revoked through another node is
/// refused here at once, not once this replica catches up. What needs no state
/// is checked before that round, so a credential that cannot be valid costs the
/// system leader nothing: an API key's shape ([`api_key_shaped`]) and the
/// keys a fresh read found missing ([`UnknownApiKeys`]), a visitor's signature,
/// a session token's signature under its issuer's attested key and its expiry.
///
/// Judged under the read-index lease, and judged again on rounds of its own when it
/// refuses ([`Node::leased`]): a key, session, passkey or origin made through another node
/// a moment ago is never refused for the lease.
async fn credential(node: &Node, headers: &HeaderMap) -> Result<Option<Principal>, ApiError> {
    let judged = node.leased(|| credential_once(node, headers)).await;
    // Judging it asks the system leader, which may say that this node was removed.
    node.refuse_once_removed()?;
    // A leased round may predate the request: what the route judges next takes its own.
    let own_round = node.leases_credentials();
    Ok(judged?.map(|p| Principal {
        sys_index: p.sys_index.filter(|_| !own_round),
        ..p
    }))
}

/// [`credential`], judged once on the rounds the current lease allows.
async fn credential_once(node: &Node, headers: &HeaderMap) -> Result<Option<Principal>, ApiError> {
    let Some(token) = bearer(headers) else {
        return Ok(None);
    };
    node.refuse_once_removed()?;
    if let Some(rest) = token.strip_prefix(public_links::VISITOR_PREFIX) {
        return public_links::visitor(node, rest).await.map(Some);
    }
    if token.starts_with("cal_") {
        return api_key(node, token).await.map(Some);
    }
    let (claims, issuer) = signed_session(node, token).await?;
    // A session's revocation is its session group's, judged at that group's
    // read index; root's round and the group's run together, as a refresh's do.
    let (sys_index, session_caught_up) =
        futures_util::future::join(root_applied(node), node.session_fresh(&claims.session)).await;
    let sys_index = sys_index?;
    crate::node::require_caught_up(session_caught_up)?;
    // Root's copy, read while the session's group is not open here, knows no end of it.
    let home = crate::system::shard::ShardId::Session(crate::system::shard::session_shard(
        &claims.session,
    ));
    if node.writes_to(&home).is_none() {
        return Err(auth::behind());
    }
    let issuer_release = session_issuer_serves(node, &claims, issuer)?;
    // Root's too: a cluster an earlier release founded again holds the sessions revoked before
    // that on root (`Sessions`).
    let revoked = |s: &SystemState| s.sessions.is_revoked(&claims.session);
    if node.session_sys(&claims.session, revoked) || node.sys(revoked) {
        return Err(ApiError::unauthenticated("session revoked"));
    }
    // A session opened with a passkey the account no longer has is over.
    if let Some(passkey) = &claims.passkey {
        let still =
            node.sys(|s| s.accounts.credentials.get(passkey).as_ref() == Some(&claims.account));
        if !still {
            return Err(ApiError::unauthenticated(
                "the passkey this session used was removed",
            ));
        }
    }
    // A session opened on a registered origin ends when the origin is removed.
    if let Some(origin) = &claims.origin {
        if !origin_holds(node, claims.app.as_deref(), origin, &claims.registration) {
            return Err(origin_gone());
        }
    }
    Ok(Some(Principal {
        caller: Caller::Account {
            account: claims.account.clone(),
        },
        session: Some(claims),
        api_key: None,
        issuer_release,
        consent_page: false,
        sys_index: Some(sys_index),
        joint_member: None,
    }))
}

/// The index of root this node applied as of now (or as of the lease, inside an access check):
/// what a credential is judged at, or `503`. An election is waited out for the check's wait.
async fn root_applied(node: &Node) -> Result<u64, ApiError> {
    let caught_up = match node.sys_fresh_index().await {
        (Some(_), caught_up) => caught_up,
        (None, _) => node.sys_caught_up().await,
    };
    crate::node::require_caught_up(caught_up)?;
    Ok(node.system.applied())
}

/// An API key's length: `cal_` and 32 random bytes in unpadded base64url
/// (`calimero_identity::new_api_key`).
const API_KEY_CHARS: usize = 4 + 43;

/// Whether `token` has the shape of an API key this cluster makes; no other is
/// looked up.
fn api_key_shaped(token: &str) -> bool {
    token.len() == API_KEY_CHARS
        && token.strip_prefix("cal_").is_some_and(|k| {
            k.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        })
}

/// Most API key hashes [`UnknownApiKeys`] holds at once.
pub(crate) const MAX_UNKNOWN_API_KEYS: usize = 4096;

/// How long [`UnknownApiKeys`] remembers a missing key.
pub(crate) const UNKNOWN_API_KEY_TTL: Duration = Duration::from_secs(60);

/// The hashes of API keys a caught-up read found no key for, each kept
/// `UNKNOWN_API_KEY_TTL`, at most `MAX_UNKNOWN_API_KEYS` (past that a
/// missing key is not remembered, and costs a round each time). A key it holds
/// is refused with no system read. It never refuses a key that exists: a hash is
/// added only after a read caught up to an index past every write committed
/// before the request, a key is shown to its maker only once its creation is
/// committed, and a new key is 256 random bits, so none is presented before it
/// exists; a deleted key's hash does not come back. Per node, in memory.
#[derive(Default)]
pub struct UnknownApiKeys(Mutex<HashMap<String, Instant>>);

impl UnknownApiKeys {
    fn holds(&self, hash: &str) -> bool {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(hash)
            .is_some_and(|at| at.elapsed() < UNKNOWN_API_KEY_TTL)
    }

    fn add(&self, hash: String) {
        let mut keys = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if keys.len() >= MAX_UNKNOWN_API_KEYS {
            keys.retain(|_, at| at.elapsed() < UNKNOWN_API_KEY_TTL);
            if keys.len() >= MAX_UNKNOWN_API_KEYS {
                return;
            }
        }
        let _prev = keys.insert(hash, Instant::now());
    }
}

/// The caller an API key names. A token of another shape, or one a fresh read
/// found missing lately, is refused before the read-index round; a missing key
/// is waited for ([`Node::sys_until`]) only when the round did not catch this
/// replica up, since a caught-up state already holds every key made before the
/// request.
async fn api_key(node: &Node, token: &str) -> Result<Principal, ApiError> {
    let unknown = || ApiError::unauthenticated("unknown API key");
    if !api_key_shaped(token) {
        return Err(unknown());
    }
    let hash = calimero_identity::api_key_hash(token);
    if node.api_limits.unknown_api_keys().holds(&hash) {
        return Err(unknown());
    }
    let sys_index = root_applied(node).await?;
    let Some(rec) = node.sys(|s| s.accounts.api_keys.get(&hash).cloned()) else {
        // Remembered as unknown only on a round of its own: a leased index can predate a
        // key made through another node a moment ago, and `credential` looks again
        // (https://calimero-network.github.io/core/protocol/reads/#access-is-judged-fresh).
        if crate::node::access_lease().is_zero() {
            node.api_limits.unknown_api_keys().add(hash);
        }
        return Err(unknown());
    };
    if rec.expires_at <= now_secs() {
        return Err(ApiError::unauthenticated("API key expired"));
    }
    Ok(Principal {
        caller: Caller::ApiKey {
            key: rec.key_id.clone(),
            account: rec.account.clone(),
        },
        session: None,
        api_key: Some(rec),
        issuer_release: None,
        consent_page: false,
        sys_index: Some(sys_index),
        joint_member: None,
    })
}

/// Whether `origin` is still registered for `package` under `registration`.
fn origin_holds(node: &Node, package: Option<&str>, origin: &str, registration: &str) -> bool {
    node.sys(|s| {
        s.origin_registration(origin, package, registration)
            .is_some()
    })
}

fn origin_gone() -> ApiError {
    ApiError::unauthenticated(
        "the origin this session was opened on is no longer registered for its app; sign in again",
    )
}

/// The issuer a session token names, as this node attested it, under whose
/// receipt key the token is signed and unexpired: what needs no fresh system
/// state, so a token its issuer did not sign is refused before the read-index
/// round. [`session_issuer_serves`] judges the issuer on the fresh state after.
async fn signed_session(node: &Node, token: &str) -> Result<(SessionClaims, Issuer), ApiError> {
    let claims = peek_session(token).map_err(|_| ApiError::unauthenticated("malformed token"))?;
    let issuer_id = claims.node;
    // Answered from the key this node attested ahead of time: the issuer may
    // be stopped or frozen by now.
    let mut issuer = node
        .session_issuer(issuer_id, false)
        .await
        .ok_or_else(unknown_issuer)?;
    let named = calimero_identity::from_b64url(&claims.key).ok();
    if named.as_deref() != Some(issuer.key.as_slice()) {
        // Signed under another key than the one attested here: the issuer's
        // data directory may have been replaced since (a restart keeps it).
        issuer = node
            .session_issuer(issuer_id, true)
            .await
            .ok_or_else(unknown_issuer)?;
    }
    let claims = verify_session(&issuer.key, token, now_secs())
        .map_err(|e| ApiError::unauthenticated(&e.to_string()))?;
    Ok((claims, issuer))
}

fn unknown_issuer() -> ApiError {
    ApiError::unauthenticated(
        "the token's issuing node is not a node of this cluster, or cannot be attested; refresh the session",
    )
}

/// Judged on fresh system state, after [`signed_session`]: the token's issuer
/// is still a node of this cluster, and its attested release may serve the
/// account (`SystemState::release_may_serve_account`). Answers the issuer's
/// release, which each app access checks too (`Principal::within`).
fn session_issuer_serves(
    node: &Node,
    claims: &SessionClaims,
    issuer: Issuer,
) -> Result<Option<String>, ApiError> {
    let issuer_id = claims.node;
    // A node removed before the request arrived: its sessions stop verifying.
    if issuer_id != node.config.node_id && !node.is_peer(issuer_id) {
        return Err(unknown_issuer());
    }
    let release = issuer
        .release
        .ok_or_else(|| ApiError::unauthenticated("the token's issuing node names no release"))?;
    if !node.sys(|s| s.release_may_serve_account(&claims.account, &release)) {
        if issuer_id == node.config.node_id {
            return Err(wrong_node());
        }
        return Err(ApiError::unauthenticated(
            "this session was signed by a node whose release the account's owners have not approved; sign in again",
        ));
    }
    Ok(Some(release))
}

/// This node's release is not one the account's approvers approved: it
/// neither issues nor takes the account's sessions. `421`, so a client tries
/// another node rather than refreshing here.
fn wrong_node() -> ApiError {
    ApiError::new(
        421,
        "WRONG_NODE",
        "this node runs a release the account's owners have not approved; use another node of the cluster",
    )
}

/// Whether this node's release may serve `account`: issue and take its
/// sessions (`SystemState::release_may_serve_account`). Asked before a sign-in,
/// sign-up or refresh spends anything (a challenge, a refresh token), so a
/// `421 WRONG_NODE` leaves the client free to finish on another node.
/// A node behind on the approval of its release catches up before it says no.
async fn serves(node: &Node, account: &str) -> bool {
    may_serve(node, account) || (node.sys_fresh().await && may_serve(node, account))
}

/// [`serves`], as of what this node has applied.
fn may_serve(node: &Node, account: &str) -> bool {
    let release = node.own_release();
    node.sys(|s| s.release_may_serve_account(account, &release))
}

/// A session token for `claims`, signed by this node's attested receipt key.
fn session_token(node: &Node, claims: SessionClaims) -> Result<String, ApiError> {
    // A session no other node would take is not issued: the client goes to a
    // node its approvers approved instead.
    if !may_serve(node, &claims.account) {
        return Err(wrong_node());
    }
    Ok(node.mint_session(claims))
}

pub(crate) async fn signed_in(node: &Node, headers: &HeaderMap) -> Result<Principal, ApiError> {
    principal(node, headers)
        .await?
        .ok_or_else(|| ApiError::unauthenticated("sign in first"))
}

/// Who may install code or create apps: a passkey session, or an API key
/// scoped to no app and no method and not read-only. A key handed to one app
/// (or read-only) must not install bundles or start new apps.
async fn installer(node: &Node, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = signed_in(node, headers).await?;
    p.unbound()?;
    if let Some(k) = &p.api_key {
        if key_scoped(k) {
            return Err(ApiError::forbidden(
                "this API key is scoped; installing code and creating apps needs an unscoped key or a passkey session",
            ));
        }
    }
    Ok(p)
}

/// Only a passkey session, not an API key, may manage credentials.
pub(crate) async fn person(node: &Node, headers: &HeaderMap) -> Result<Principal, ApiError> {
    let p = signed_in(node, headers).await?;
    if p.session.is_none() {
        return Err(ApiError::forbidden(
            "this needs a passkey session, not an API key",
        ));
    }
    Ok(p)
}

/// A session's refresh token, made before the passkey is asked: the
/// ceremony's challenge states it, so the log takes it only with that
/// passkey's assertion (`system::sign_in_args`, `system::account_args`).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct NewSession {
    refresh: String,
    session: String,
    expires_at: u64,
    /// The holder key the client asked to bind the session to
    /// ([`RefreshRecord::holder`]). Absent from a pending ceremony an earlier release made.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    holder: Option<String>,
    /// The packages the session may open ([`RefreshRecord::opens`]).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    opens: BTreeSet<String>,
}

/// A new refresh token for session `session`: once sessions shard, it names
/// the session's group (`shard::refresh_prefix`), so its exchange routes from
/// the token alone; opaque to clients either way.
pub(crate) fn refresh_token_for(session: &str) -> String {
    let random = b64url(&random::<32>());
    let k = crate::system::shard::session_shard(session);
    format!("{}{random}", crate::system::shard::refresh_prefix(k))
}

impl NewSession {
    /// A session bound to `holder` when one is given ([`RefreshRecord::holder`]), whose
    /// refresh token then lives [`crate::types::HOLDER_REFRESH_TTL_SECS`].
    fn new(holder: Option<String>) -> Self {
        Self::within(b64url(&random::<16>()), holder)
    }

    /// Another token in session `session`, bound to `holder`: an app the session opens.
    fn within(session: String, holder: Option<String>) -> Self {
        Self {
            refresh: refresh_token_for(&session),
            session,
            expires_at: now_secs() + crate::types::refresh_ttl(holder.is_some()),
            holder,
            opens: BTreeSet::new(),
        }
    }

    /// The session, one that may open `opens` too.
    fn opening(self, opens: BTreeSet<String>) -> Self {
        Self { opens, ..self }
    }

    fn hash(&self) -> String {
        b64url(&sha256(self.refresh.as_bytes()))
    }

    fn record(
        &self,
        account: &str,
        passkey: &str,
        app: Option<String>,
        origin: Option<String>,
        registration: String,
    ) -> RefreshRecord {
        RefreshRecord {
            account: account.to_owned(),
            session: self.session.clone(),
            expires_at: self.expires_at,
            passkey: Some(passkey.to_owned()),
            app,
            origin,
            registration,
            key: crate::proof::refresh_key(&self.refresh),
            // Stated nowhere a passkey signs: each entry sets it
            // (`CreateRefresh`'s record, `CreateAccount::at`).
            opened_at: 0,
            holder: self.holder.clone(),
            opens: self.opens.clone(),
        }
    }

    /// What a sign-in's challenge states (`session / __sign_in`): the
    /// record's account, passkey and package are not known yet and not
    /// stated; the passkey that signs names them.
    fn sign_in_statement(&self, then: &[crate::types::SignInFollowUp]) -> crate::proof::Statement {
        let args = crate::system::sign_in_args(
            &self.hash(),
            &self.record("", "", None, None, String::new()),
            then,
        );
        crate::proof::Statement::new("session", "__sign_in", &args)
    }
}

/// The session token for `new`, signed by this node.
fn session_token_for(
    node: &Node,
    account: &str,
    passkey: &str,
    app: Option<String>,
    origin: Option<String>,
    registration: String,
    new: &NewSession,
) -> Result<(String, u64), ApiError> {
    let expires_at = now_secs() + SESSION_TTL;
    let token = session_token(
        node,
        SessionClaims {
            account: account.to_owned(),
            session: new.session.clone(),
            expires_at,
            passkey: Some(passkey.to_owned()),
            app,
            origin,
            registration,
            node: 0,
            key: String::new(),
        },
    )?;
    Ok((token, expires_at))
}

/// A session as the API answers it (`#Session`): a sign-up's, a sign-in's, a recovery's and a
/// refresh's.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SessionAnswer {
    account_id: String,
    session_token: String,
    expires_at: u64,
    refresh_token: String,
    /// A sign-in's follow-ups, each `{ index, result }` or `{ index, error }`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    then: Vec<Value>,
}

fn session_answer(
    account: &str,
    (token, expires_at): &(String, u64),
    new: &NewSession,
) -> Json<SessionAnswer> {
    Json(SessionAnswer {
        account_id: account.to_owned(),
        session_token: token.clone(),
        expires_at: *expires_at,
        refresh_token: new.refresh.clone(),
        then: Vec::new(),
    })
}

// ---------------------------------------------------------------- public

/// As [`Node::live`] keeps it, so a health check never waits for the state.
type LiveFoundedAgain = tokio::sync::watch::Receiver<Option<crate::system::FoundedAgain>>;

async fn health(
    State(node): State<Arc<Node>>,
    Extension(founded_again): Extension<LiveFoundedAgain>,
) -> Json<Health> {
    let s = node.system_status();
    Json(Health {
        ok: true,
        node: node.config.node_id,
        system_leader: s.leader,
        release: node.config.release.clone(),
        // The newest cluster version this build supports: what the system
        // leader raises the cluster version by (`system::cluster_version`).
        cluster_version: node.advertises(),
        // The cluster's rollback epoch (rollbacks forced so far); absent
        // on a node without a rollback counter.
        rollback_epoch: node
            .checkpoints
            .as_ref()
            .and_then(|c| c.status())
            .map(|s| s.epoch),
        founded_again: *founded_again.borrow(),
    })
}

/// `GET /health`, in the clear: the node, the system group's leader (`null`: none known), its
/// release, the newest cluster version it supports, the cluster's rollback epoch (`null`: a
/// node without a rollback counter) and when the cluster was last founded again (absent: never).
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Health {
    ok: bool,
    node: u64,
    system_leader: Option<u64>,
    release: String,
    cluster_version: String,
    rollback_epoch: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    founded_again: Option<crate::system::FoundedAgain>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AttestQuery {
    nonce: String,
    #[serde(default)]
    app: Option<String>,
    #[serde(default)]
    app_hash: Option<String>,
    /// `receipts`: attest this node's receipt key instead of its transport key.
    /// `kms`: the transport key and what this node verified of its KMS, when
    /// it has a record (otherwise the transport key alone, as with none).
    /// `orchestrator`: the transport key and the cluster identity this replica holds.
    #[serde(default)]
    purpose: Option<String>,
    /// `interval`: without a `purpose`, answer from the interval quote
    /// (`attest::IntervalQuotes`) rather than a quote over `nonce`.
    #[serde(default)]
    form: Option<String>,
}

async fn attestation(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Query(q): Query<AttestQuery>,
) -> ApiResult {
    let nonce: [u8; 32] = hex::decode(&q.nonce)
        .ok()
        .and_then(|v| v.try_into().ok())
        .ok_or_else(|| ApiError::bad_request("BAD_NONCE", "nonce must be 32 bytes hex"))?;
    let interval = match q.form.as_deref() {
        None => false,
        Some(crate::attest::INTERVAL_FORM) => true,
        Some(_) => {
            return Err(ApiError::bad_request(
                "BAD_FORM",
                "form must be `interval`, or absent",
            ))
        }
    };
    let app_hash: [u8; 32] = match (&q.app, &q.app_hash) {
        (Some(app), _) => {
            // Asked without a credential, and only a signed-in account reaches an app: every
            // app answers as one that does not exist.
            let _fresh = node.sys_fresh().await;
            let org = node
                .sys(|s| s.apps.records.get(app).map(|a| a.org.clone()))
                .and_then(|o| node.org_of(&o));
            let rec = node
                .sys(|s| {
                    s.apps
                        .records
                        .get(app)
                        .filter(|a| s.may_reach(a, None, org.as_ref()))
                        .cloned()
                })
                .ok_or_else(|| ApiError::not_found("no such app"))?;
            hex::decode(&rec.bundle)
                .ok()
                .and_then(|v| v.try_into().ok())
                .unwrap_or([0; 32])
        }
        (None, Some(h)) => {
            let hash: [u8; 32] = hex::decode(h)
                .ok()
                .and_then(|v| v.try_into().ok())
                .ok_or_else(|| ApiError::bad_request("BAD_HASH", "appHash must be 32 bytes hex"))?;
            // The quote binds a bundle this node runs, never one a caller names: a hash no
            // app placed here runs is refused, so a quote naming it says the node runs it.
            // Only a bundle's own hash, which only those who hold the bundle know, finds
            // it; a guess learns nothing.
            let caught_up = node.sys_fresh().await;
            let wanted = hex::encode(hash);
            let me = node.config.node_id;
            let runs = node.sys(|s| {
                s.apps
                    .records
                    .values()
                    .any(|a| a.bundle == wanted && a.replicas.contains(&me))
            });
            if !runs {
                crate::node::require_caught_up(caught_up)?;
                return Err(ApiError::not_found("no app here runs this bundle"));
            }
            hash
        }
        (None, None) => [0; 32],
    };
    if q.purpose.as_deref() == Some("jobs") {
        return Err(ApiError::not_found("this node is not a job node"));
    }
    #[cfg(feature = "testing")]
    if crate::testing::attestation_busy(&node.config.public_url) {
        return Err(crate::attest::QuoteError::Busy.into());
    }
    #[cfg(feature = "testing")]
    if let Some(delay) = crate::testing::attestation_delay(&node.config.public_url) {
        tokio::time::sleep(delay).await;
    }
    let transport_key = node.transport.public_key();
    let receipts = q.purpose.as_deref() == Some("receipts");
    // Only when asked: a client that does not know the KMS binding keeps the
    // report data it has always checked.
    let kms = (q.purpose.as_deref() == Some("kms") && !node.config.kms_keys.is_empty())
        .then(|| node.config.kms_keys.clone());
    // The rules the cluster was deployed with, as this replica's state holds
    // them: bound with the receipt key, so a user proves both at once.
    let governance = node.sys(crate::system::SystemState::governance);
    let orchestrator = q.purpose.as_deref() == Some("orchestrator");
    let report = if orchestrator {
        calimero_client::attest::orchestrator_report_data(
            &nonce,
            &transport_key,
            &node.cluster_identity(),
        )
    } else if receipts {
        let mut r = [0; 64];
        r[..32].copy_from_slice(&nonce);
        r[32..].copy_from_slice(&calimero_client::attest::receipt_key_binding(
            &node.receipt_public(),
            &governance,
            &node.config.cluster,
            node.config.node_id,
        ));
        r
    } else if let Some(kms) = &kms {
        kms_report_data(&nonce, &app_hash, &transport_key, kms)
    } else {
        report_data(&nonce, &app_hash, &transport_key)
    };
    // The interval form makes no quote: the interval key signs this request.
    let answered = (interval && q.purpose.is_none())
        .then(|| node.intervals.answer(&nonce, &app_hash, &transport_key))
        .flatten();
    let (quote, interval) = match answered {
        Some((quote, proof)) => (quote, Some(proof)),
        None => {
            // Off the async workers, one at a time, and only now: after the
            // `app` lookup, which may wait, so a request that waits there
            // holds no slot. A node of this cluster queues apart from anyone
            // (`attest::Lane`).
            let lane = if crate::attest::is_peer_attest(
                &headers,
                node.cluster_key(),
                &node.config.cluster,
                &nonce,
            ) {
                crate::attest::Lane::Peer
            } else {
                crate::attest::Lane::Anyone
            };
            (node.quoter.quote_in(lane, report).await?, None)
        }
    };
    let doc = AttestationDoc {
        quote: base64::Engine::encode(&base64::engine::general_purpose::STANDARD, quote),
        transport_key: hex::encode(transport_key),
        app_hash: hex::encode(app_hash),
        nonce: hex::encode(nonce),
        release: node.config.attested_release(),
        cluster: node.config.cluster.clone(),
        node: node.config.node_id,
        mock: node.config.attestation == crate::attest::Mode::Mock,
        receipt_key: receipts.then(|| hex::encode(node.receipt_public())),
        governance: receipts.then_some(governance),
        kms,
        job_key: None,
        cluster_identity: orchestrator.then(|| hex::encode(node.cluster_identity())),
        slots: None,
        interval,
        scratch: None,
    };
    Ok(Json(serde_json::to_value(doc).unwrap_or_default()))
}

/// A consent as the JSON a system command logs: an error, never `null`, which would be
/// logged and only refused where the command applies.
pub(crate) fn consent_value(consent: &crate::proof::Consent) -> Result<Value, ApiError> {
    serde_json::to_value(consent).map_err(|e| ApiError::internal(&format!("the consent: {e}")))
}

// ---------------------------------------------------------------- auth

/// [`check_assertion`] against the relying party `base` (the cluster's own
/// origins, or the consent page's).
async fn check_assertion_for(
    node: &Node,
    base: RelyingParty,
    challenge: &[u8; 32],
    assertion: &Assertion,
    account: Option<&str>,
    bound: Option<&str>,
    any_app: bool,
) -> Result<(String, Option<AppOrigin>), ApiError> {
    let app = claimed_app(node, &assertion.client_data_json)
        .await?
        .filter(|a| any_app || bound == Some(a.package.as_str()));
    let (owner, cred, site) = node
        .sys_until(|s| {
            s.account_of_credential(&assertion.credential_id)
                .map(|(a, c)| {
                    let site = a.passkey_sites.get(&c.id).cloned();
                    (a.account_id.clone(), c.clone(), site)
                })
        })
        .await
        .ok_or_else(passkeys::unknown_here)?;
    if account.is_some_and(|a| a != owner) {
        return Err(ApiError::forbidden(
            "this passkey belongs to another account",
        ));
    }
    if !site_admits(site.as_deref(), app.as_ref()) {
        // On the cluster's own pages (the consent page, the account page): an account made
        // inside an app holds only that app's passkey, and needs an account passkey here.
        let message = if app.is_none() {
            SITE_PASSKEY_ON_THE_CLUSTER
        } else {
            "this passkey was registered for another site"
        };
        return Err(ApiError::unauthenticated(message)
            .with_details(json!({ "reason": SITE_PASSKEY_REASON })));
    }
    let rp = rp_with(base, app.as_ref());
    let count = verify_assertion(&rp, challenge, &cred, assertion).map_err(|e| match e {
        calimero_identity::Error::Mismatch("signature counter") => sign_count_replayed(),
        e => ApiError::unauthenticated(&e.to_string()),
    })?;
    if count != 0 {
        let _ok = node
            .sys_write(&SystemCmd::SetSignCount {
                credential_id: cred.id.clone(),
                count,
                assertion: serde_json::to_value(assertion)
                    .map_err(|e| ApiError::internal(&format!("the assertion: {e}")))?,
            })
            .await
            .map_err(|e| {
                if e.code == "REJECTED" {
                    sign_count_replayed()
                } else {
                    e
                }
            })?;
    }
    Ok((owner, app))
}

/// `403 SIGN_COUNT_REPLAYED`: the assertion's signature counter is not past
/// the one the cluster last saw for the passkey, the signal of a copied
/// authenticator. Not a `401`: a client takes that for an expired session.
/// Spec: [Confirmations](https://calimero-network.github.io/core/operate/auth/#confirmations)
fn sign_count_replayed() -> ApiError {
    ApiError::new(
        403,
        "SIGN_COUNT_REPLAYED",
        "the passkey's signature counter did not advance past the one this cluster last saw: \
         another copy of this passkey signed since (a passkey file shared by two processes, \
         or restored from an older copy); sign again with its current copy",
    )
}

const fn manifest() -> calimero_primitives::outbound::OutboundSelection {
    calimero_primitives::outbound::OutboundSelection::Manifest
}

/// What the node knows of each account's use, from its live sessions: how
/// many it holds and when the latest was last exchanged
/// ([`RefreshRecord::issued_at`]), by account. One pass over the refresh
/// records, each session counted once.
fn session_use(node: &Node, now: u64) -> BTreeMap<String, (usize, u64)> {
    // With sessions sharded they live in the session groups, root keeping the
    // ones it opened (a sign-up's) too: each session counted once, revoked
    // wherever it is revoked.
    let mut seen: BTreeMap<String, (String, u64)> = BTreeMap::new();
    let mut revoked: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    let live = |s: &SystemState| {
        let tokens = s.sessions.refresh.values();
        tokens.filter(|r| r.expires_at > now).collect::<Vec<_>>()
    };
    // Judged with root's lock released: a session group's writer takes the two the other way round.
    let mut moved: std::collections::BTreeSet<String> =
        node.sys(|s| live(s).into_iter().map(|r| r.session).collect());
    moved.retain(|session| node.session_moved(session));
    let mut take = |s: &SystemState, root: bool| {
        revoked.extend(s.sessions.revoked_sessions.iter().cloned());
        for r in live(s) {
            if root && moved.contains(&r.session) {
                continue;
            }
            let at = r.issued_at();
            let _prev = seen
                .entry(r.session.clone())
                .and_modify(|(_, t)| *t = (*t).max(at))
                .or_insert((r.account.clone(), at));
        }
    };
    node.sys(|s| take(s, true));
    for g in node.hosted_sessions() {
        g.read_local(|m, _| take(&m.state, false));
    }
    let mut out: BTreeMap<String, (usize, u64)> = BTreeMap::new();
    for (session, (account, at)) in seen {
        if revoked.contains(&session) {
            continue;
        }
        let e = out.entry(account).or_insert((0, 0));
        e.0 += 1;
        e.1 = e.1.max(at);
    }
    out
}

/// When `account` was last active, as far as the node knows (Unix seconds):
/// its passkeys' latest sign-in or its sessions' latest exchange
/// ([`session_use`]); `None` when it knows neither.
fn last_active(
    s: &SystemState,
    account: &str,
    used: &BTreeMap<String, (usize, u64)>,
) -> Option<u64> {
    let signed_in = s.accounts.records.get(account).and_then(|a| {
        a.passkey_times
            .values()
            .filter_map(|t| t.last_sign_in_at)
            .max()
    });
    let exchanged = used.get(account).map(|u| u.1).filter(|t| *t > 0);
    signed_in.max(exchanged)
}

/// A Unix time's UTC day, `YYYY-MM-DD`.
fn utc_day(secs: u64) -> Option<String> {
    let secs = i64::try_from(secs).ok()?;
    time::OffsetDateTime::from_unix_timestamp(secs)
        .ok()?
        .format(time::macros::format_description!("[year]-[month]-[day]"))
        .ok()
}

// ---------------------------------------------------------------- account recovery

// [Account recovery](https://calimero-network.github.io/core/protocol/identities/#account-recovery): a code made with a passkey; signed out,
// the code and a new passkey start a recovery; within `RECOVERY_DELAY_SECS`
// (72 h, as an organization's) a passkey the account has cancels it; after,
// the new passkey finishes it and signs in.

// ---------------------------------------------------------------- bundles and apps

/// The bundle a create or upgrade names, with the compute component of the release it
/// comes from: a bundle hash (a raw upload, no compute), or a package release (installed
/// from the registry first, for `org`, if the fleet lacks it).
async fn bundle_named(
    node: &Node,
    bundle: Option<String>,
    package: Option<&str>,
    version: Option<&str>,
    service: Option<&str>,
    (actor, org): (&str, Option<&str>),
    via: Via,
) -> Result<(String, Option<String>, Option<PackageRef>), ApiError> {
    match (bundle, package) {
        // A hash names a release's WASM only for who may see that release;
        // it names no release (`AppRecord::release` stays unset).
        (Some(b), None) if node.sys(|s| s.sees_bundle(&b, actor)) => {
            let compute = node
                .sys(|s| s.compute_of(&b, actor))
                .map_err(|why| ApiError::bad_request(AMBIGUOUS_COMPUTE, why))?;
            Ok((b, compute, None))
        }
        (Some(_), None) => Err(crate::node::rejected("unknown bundle")),
        (None, Some(p)) => {
            let (bundle, compute, release) = node
                .resolve_release_parts(p, version, service, (actor, org), via)
                .await?;
            Ok((bundle, compute, Some(release)))
        }
        _ => Err(ApiError::bad_request(
            "BAD_REQUEST",
            "name either a bundle or a package",
        )),
    }
}

fn init_state(state: &crate::app::AppState) -> Option<Result<(), Value>> {
    match (&state.bundle, &state.init_error) {
        (None, _) => None,
        (Some(_), Some(e)) => Some(Err(e.clone())),
        (Some(_), None) => Some(Ok(())),
    }
}

/// Whether `account` holds a read-only row in the team `app` belongs to, as this node
/// applied it: the caller made it fresh. The record is read again from that state
/// (`own_record`): the one in hand can predate a change of its access or owner. One that is
/// gone or in another organization is written by nobody.
pub fn read_only_in(node: &Node, app: &crate::types::AppRecord, account: Option<&str>) -> bool {
    let Some(a) = account else {
        return false;
    };
    let Some(app) = own_record(node, app) else {
        return true;
    };
    (node.org_of(&app.org)).is_some_and(|o| o.only_reads(a, &app))
}

/// `app`'s record as its organization's own group holds it now ([`Node::authoritative_app`]),
/// for every check made after a request's rounds: the one in hand can predate an owner or access
/// change. `None`: deleted since, or in another organization than the one that was waited for.
/// Regression: `a_former_owner_does_not_manage_the_app_on_a_follower_behind_the_transfer`.
pub(crate) fn own_record(
    node: &Node,
    app: &crate::types::AppRecord,
) -> Option<crate::types::AppRecord> {
    let now = node.authoritative_app(&app.app_id);
    now.filter(|now| now.org == app.org)
}

/// Whether `account`, or a `site` session, may reach `app`, judged on the app's record as
/// applied now ([`own_record`]).
pub(crate) fn reaches(
    node: &Node,
    app: &crate::types::AppRecord,
    account: Option<&str>,
    site: Option<&crate::origins::SiteSession>,
) -> bool {
    own_record(node, app).is_some_and(|app| {
        let org = node.org_of(&app.org);
        admitted_by(node, (&app, org.as_ref()), account, site)
    })
}

/// As [`reaches`], for whoever `p` is: `404` when it does not, `503` once the app left the
/// organization that was waited for.
fn require_reached(
    node: &Node,
    app: &crate::types::AppRecord,
    p: Option<&Principal>,
) -> Result<(), ApiError> {
    let app = own_record(node, app).ok_or_else(crate::node::not_caught_up)?;
    let account = p.and_then(|p| p.caller.account());
    let site = p.and_then(Principal::site);
    let org = node.org_of(&app.org);
    if admitted_by(node, (&app, org.as_ref()), account, site.as_ref()) {
        Ok(())
    } else {
        Err(ApiError::not_found("no such app"))
    }
}

async fn gate(
    node: &Node,
    headers: &HeaderMap,
    app: &crate::types::AppRecord,
    method: &str,
    write: bool,
) -> Result<Principal, ApiError> {
    gate_for(node, headers, app, method, write).await
}

/// The method `GET /apps/{app}/events` is gated as: `*` for anyone but a visitor, whom
/// [`public_links::visitor_gate`] admits where the release declares `visitors.events`
/// ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)).
pub(crate) const EVENTS_GATE: &str = "*events";

/// [`gate`] for the presence routes: a member as [`gate`] judges any route (`*`), a visitor
/// through [`public_links::visitor_presence_gate`].
async fn presence_gate(
    node: &Node,
    headers: &HeaderMap,
    app: &crate::types::AppRecord,
) -> Result<Principal, ApiError> {
    node.gated(|| gate_once(node, headers, app, "*", false, true))
        .await
}

async fn gate_for(
    node: &Node,
    headers: &HeaderMap,
    app: &crate::types::AppRecord,
    method: &str,
    write: bool,
) -> Result<Principal, ApiError> {
    // Under the read-index lease, and again on rounds of its own when it refuses
    // ([`Node::leased`]): a grant, membership, public link or release approval committed
    // through another node within the lease is honoured at once.
    node.gated(|| gate_once(node, headers, app, method, write, false))
        .await
}

/// [`gate_for`], judged once on the rounds the current lease allows; `presence`: for a presence
/// route ([`presence_gate`]).
async fn gate_once(
    node: &Node,
    headers: &HeaderMap,
    app: &crate::types::AppRecord,
    method: &str,
    write: bool,
    presence: bool,
) -> Result<Principal, ApiError> {
    // The organization's own state (members, roles, teams) lives in its tenant group, which
    // root's round in `credential` does not cover: both rounds run together.
    let (p, org_fresh) = tokio::join!(credential(node, headers), node.org_fresh(&app.org));
    let Some(mut p) = p? else {
        return Err(ApiError::unauthenticated("sign in to use this app"));
    };
    if p.upgrade_key() {
        return Err(upgrade_key_only());
    }
    // Access is judged on the cluster's latest system state (a read index): a removal or
    // revocation committed through another node holds before the next request, read or write,
    // and a grant is seen at once. A copy that lags judges nothing (`credential` required root's).
    // Moved to another organization since the caller read it: that one was not waited for.
    let moved = node.app(&app.app_id).await?.org != app.org;
    let here = !moved && !node.left_unseen(&app.app_id) && !node.reads_org_remotely(&app.org);
    crate::node::require_caught_up(org_fresh && here)?;
    // A visitor through a public link: its instance's methods only, whatever its access (the
    // ABI's `public` flag is judged where the call runs), and its presence where the release
    // allows it.
    if matches!(p.caller, Caller::Visitor { .. }) {
        if presence {
            public_links::visitor_presence_gate(node, &p, app).await?;
        } else {
            public_links::visitor_gate(node, &p, app, method).await?;
        }
        p.sys_index = Some(node.system.applied());
        return Ok(p);
    }
    let method = if method == EVENTS_GATE { "*" } else { method };
    p.within(node, app)?;
    require_reached(node, app, Some(&p))?;
    // A read-only row refuses what writes: a blob upload here, a call that
    // would write at commit (`Node::call_local`); v1 discarded such writes. Under a lease the
    // row may be gone already: refused here, the check runs again on rounds of its own.
    if write
        && (method == "__blob" || !crate::node::access_lease().is_zero())
        && read_only_in(node, app, p.caller.account())
    {
        return Err(ApiError::forbidden("read-only in this team"));
    }
    if let Some(k) = &p.api_key {
        if write && k.read_only {
            return Err(ApiError::forbidden("read-only API key"));
        }
        if !k.calls(method) {
            return Err(ApiError::forbidden("API key not scoped to this method"));
        }
    }
    // Under a lease this node can be past its round, and what it judged on with it.
    p.sys_index = Some(node.system.applied());
    Ok(p)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
#[cfg_attr(test, derive(utoipa::ToSchema), schema(as = Confirm))]
pub(crate) struct ConfirmBody {
    challenge_id: String,
    #[cfg_attr(test, schema(value_type = openapi::generated::Assertion))]
    assertion: Assertion,
}

/// For confirm methods: the 412 that asks for a passkey, or the consent to log.
pub(crate) async fn consent(
    node: &Node,
    p: &Principal,
    app_id: &str,
    method: &str,
    args: &Value,
    confirm: Option<ConfirmBody>,
) -> Result<Value, ApiError> {
    if let Some(member) = &p.joint_member {
        // Boxed: an upgrade awaits this deep in its own future, which every caller's stack holds.
        return Box::pin(joint::approvals(
            node,
            p,
            member,
            (app_id, method, args),
            confirm,
        ))
        .await;
    }
    Ok(step_up(node, p, app_id, method, args, None, confirm, true)
        .await?
        .consent)
}

/// A passkey step-up over arguments the node makes itself (an id, an expiry,
/// a key): the first request makes them, keeps them in the challenge with
/// `carry`, and answers `412`; the retry answers the consent with the
/// arguments that were signed and the carry, whatever the retry's own
/// request would make now. The caller checks them against the request.
pub(crate) async fn consent_minted(
    node: &Node,
    p: &Principal,
    subject: &str,
    method: &str,
    args: &Value,
    carry: Option<Value>,
    confirm: Option<ConfirmBody>,
) -> Result<Consented, ApiError> {
    step_up(node, p, subject, method, args, carry, confirm, false).await
}

/// A consent, the arguments it signed, and what the challenge carried.
pub(crate) struct Consented {
    pub consent: Value,
    pub args: Value,
    pub carry: Option<Value>,
}

/// [`consent`] and [`consent_minted`]: `exact` refuses a retry whose
/// arguments differ from the signed ones.
#[allow(
    clippy::too_many_arguments,
    reason = "the step-up's subject, method, arguments, carry and answer"
)]
async fn step_up(
    node: &Node,
    p: &Principal,
    app_id: &str,
    method: &str,
    args: &Value,
    carry: Option<Value>,
    confirm: Option<ConfirmBody>,
    exact: bool,
) -> Result<Consented, ApiError> {
    // An API key never passes a passkey step-up for its holder: refused
    // unless the key was made for confirm methods (and then the retry still
    // needs a passkey assertion).
    if p.api_key.as_ref().is_some_and(|k| !k.allow_confirm) {
        return Err(ApiError::forbidden(
            "this method needs the account holder's passkey",
        ));
    }
    // A package-bound session steps up over its package's apps and teams
    // only (a package key: its apps): never for the account, the rest of an
    // organization, the cluster or another package.
    if p.only_package().is_some() {
        match node.sys(|s| s.apps.records.get(app_id).cloned()) {
            Some(app) => p.within(node, &app)?,
            None => {
                let own_team = app_id
                    .strip_prefix("org:")
                    .filter(|_| p.bound_app().is_some())
                    .zip(BOUND_TEAM_STEP_UPS.iter().find(|(m, _)| *m == method))
                    .zip(args.get("team").and_then(Value::as_str));
                match own_team {
                    Some(((org, (_, reach)), team)) => {
                        p.within_team(node, org, team, *reach).await?
                    }
                    None => p.unbound()?,
                }
            }
        }
    }
    let account = p.account()?;
    // `Value`'s `Display` is its compact JSON and cannot fail.
    let args_bytes = args.to_string().into_bytes();
    let Some(confirm) = confirm else {
        let nonce = random::<16>();
        let challenge = confirm_challenge(app_id, method, &args_bytes, &nonce);
        let id = put_pending(
            node,
            Pending::Confirm {
                challenge,
                app: app_id.to_owned(),
                method: method.to_owned(),
                args: args_bytes,
                nonce: b64url(&nonce),
                account: account.clone(),
                expires: now_secs() + CHALLENGE_TTL,
                carry,
            },
            None,
        )?;
        let creds: Vec<String> = node.sys(|s| {
            s.accounts
                .records
                .get(&account)
                .map(|a| a.passkeys.iter().map(|c| c.id.clone()).collect())
                .unwrap_or_default()
        });
        // A session opened on a registered origin steps up there, under its rp-id.
        let rp_id = p
            .session
            .as_ref()
            .and_then(|s| s.origin.as_deref())
            .and_then(|o| app_origin(node, o))
            .and_then(|a| a.rp_id)
            .unwrap_or_else(|| node.config.rp_id.clone());
        return Err(confirm_required(
            "approve this call with your passkey",
            &id,
            &challenge,
            &rp_id,
            &creds,
        ));
    };
    let Pending::Confirm {
        challenge,
        app,
        method: m,
        args: a,
        nonce,
        account: acc,
        carry,
        ..
    } = take_pending(node, &confirm.challenge_id).await?
    else {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not a confirm challenge",
        ));
    };
    if app != app_id || m != method || (exact && a != args_bytes) || acc != account {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "the approval was for a different call",
        ));
    }
    // The consent page is served on the node's own origin, not the cluster's.
    let base = if p.consent_page {
        crate::consent_page::relying_party(node)
    } else {
        rp_step_up(node)
    };
    let _owner = check_assertion_for(
        node,
        base,
        &challenge,
        &confirm.assertion,
        Some(&account),
        p.bound_app(),
        false,
    )
    .await
    .map_err(|e| {
        // The session was good: the approval was not. A `401` would be taken
        // for an expired session and the spent challenge sent again.
        if e.code == "UNAUTHENTICATED" {
            ApiError::new(403, "ASSERTION_REFUSED", &e.message).with_details(*e.details)
        } else {
            e
        }
    })?;
    // Logged with what was signed, so every replica checks it where the
    // command applies (`system::authorize`).
    let signed = String::from_utf8(a)
        .map_err(|_| ApiError::internal("the signed arguments are not UTF-8"))?;
    let args = serde_json::from_str(&signed).unwrap_or(Value::Null);
    let consent = crate::proof::Consent {
        statement: crate::proof::Statement {
            subject: app,
            method: m,
            args: signed,
            nonce,
        },
        assertion: confirm.assertion,
        // When it was given: the account's activity entry for it.
        at: command_time(node),
    };
    Ok(Consented {
        consent: consent_value(&consent)?,
        args,
        carry,
    })
}

/// For a stream `gate` let open: whether `p` would still be admitted to `app_id`
/// (`Principal::admitted_on`), judged on fresh state ([`fresh_app`]), so it holds every
/// change to its credential, the app or the organization committed before what the stream is
/// about to send, a removal or revocation committed through another node included. False ends
/// the stream, as does a replica that cannot catch up in `Config::read_wait`; the subscriber
/// opens it again through `gate`. Every stream judges each batch it sends, never only when it
/// opened: the presence and action streams with this, an event stream with
/// [`fresh_app_for_events`]. Regressions: `a_removed_member_stops_receiving_presence`,
/// `a_revoked_key_or_session_stops_its_event_and_presence_streams`,
/// `a_removed_member_stops_receiving_a_runs_events`.
pub(crate) async fn still_admitted(node: &Node, p: &Principal, app_id: &str) -> bool {
    matches!(fresh_app(node, Some(p), app_id).await, Ok(Some(_)))
}

/// What a stream is judged on: the app and its organization.
type Reached = (crate::types::AppRecord, Option<crate::types::Org>);

/// This node could not judge: it did not catch up in `Config::read_wait`.
struct Behind;

/// [`fresh_app`] for an event stream, which keeps its place while it waits: a node behind is
/// asked again until [`EVENTS_JUDGED_WITHIN`], a refusal ends the stream at once.
async fn fresh_app_for_events(node: &Node, p: Option<&Principal>, app_id: &str) -> Option<Reached> {
    let judged = async {
        loop {
            match fresh_app(node, p, app_id).await {
                Ok(reached) => return reached,
                Err(Behind) => tokio::time::sleep(SYS_FRESH_RETRY).await,
            }
        }
    };
    let limit = node.events_judged_within(EVENTS_JUDGED_WITHIN);
    tokio::time::timeout(limit, judged).await.ok().flatten()
}

/// The app and its organization for a stream about to send, on rounds begun now; `None` when the
/// app is gone or `p` is not admitted to it, [`Behind`] past one `Config::read_wait` for all.
async fn fresh_app(
    node: &Node,
    p: Option<&Principal>,
    app_id: &str,
) -> Result<Option<Reached>, Behind> {
    let judged = async {
        loop {
            let session = async {
                match p {
                    Some(p) => session_live(node, p).await,
                    None => true,
                }
            };
            let (session, (caught_up, waited)) =
                tokio::join!(session, node.caught_up_on(app_id, None, None));
            if p.is_some_and(|p| session_revoked(node, p)) {
                return Ok(None);
            }
            if !(session && caught_up) {
                return Err(Behind);
            }
            // Moved while the session was waited for: its new organization is waited for too.
            let app = match node.authoritative_app(app_id) {
                Some(app) if waited.as_ref() == Some(&app.org) => app,
                None if node.app_here(app_id).is_none() => return Ok(None),
                _ => continue,
            };
            let org = node.org_of(&app.org);
            let admitted = p.is_none_or(|p| p.admitted_on(node, &app, org.as_ref()));
            return Ok(admitted.then_some((app, org)));
        }
    };
    tokio::time::timeout(node.config.read_wait, judged)
        .await
        .unwrap_or(Err(Behind))
}

/// Whether `p`'s session (if it is one) is still unrevoked where its records
/// live: its session group, at that group's read index (root's check is
/// [`Principal::admitted_on`]'s).
pub(crate) async fn session_live(node: &Node, p: &Principal) -> bool {
    let Some(c) = p.session.as_ref() else {
        return true;
    };
    node.session_fresh(&c.session).await && !session_revoked(node, p)
}

/// Whether `p`'s session (if it is one) is revoked in what this node applied.
fn session_revoked(node: &Node, p: &Principal) -> bool {
    p.session.as_ref().is_some_and(|c| {
        let revoked = |s: &SystemState| s.sessions.is_revoked(&c.session);
        node.session_sys(&c.session, revoked) || node.sys(revoked)
    })
}

/// How many events, or presence updates that arrived together, one freshness round
/// (`fresh_app`) covers.
pub const MAX_EVENT_BATCH: u32 = 256;
const EVENTS_JUDGED_WITHIN: Duration = Duration::from_secs(10); // longer than most elections last

/// The app's events from `from`, then live, all read from the event ring: a stream keeps its
/// place in it and reads on when the ring grows, by an entry or a snapshot.
/// A component's event carries its audience and goes to `subscriber` (`None`: anonymous) only
/// if the system state says it still reaches the app and is in the audience, so a member removed
/// from the org or the team stops receiving at once. That state is fresh for each
/// event: read-index rounds on root and the organization's group begun after the event
/// reached this replica, applied here ([`fresh_app`]), so it holds every change committed
/// before the event's entry was, a removal committed on other nodes included, though this
/// replica's copies of those groups lag its app log (they are different logs). One round
/// covers what the stream reads at once (at most [`MAX_EVENT_BATCH`] and
/// `app::MAX_EVENTS_READ_BYTES`). While this replica cannot catch up the stream sends nothing
/// and tries again ([`fresh_app_for_events`]); past that it ends, and the subscriber resumes
/// from the last id it got, judged afresh.
/// With `principal` (a stream opened here, not one a peer asks for:
/// that peer judges its own), the same state judges the credential that opened it
/// ([`still_admitted`]), so a revoked API key or an ended session ends it. An event of an
/// app on wasmer has no audience and goes out as before. When the ring no longer holds an
/// event the stream has yet to send, an `events-reset` frame says so ahead of what follows.
/// Regressions: `an_open_stream_gets_the_events_a_snapshot_brought`,
/// `an_event_after_a_removal_never_reaches_the_removed_member_on_a_lagging_replica`,
/// `a_revoked_key_or_session_stops_its_event_and_presence_streams`.
async fn local_events(
    node: &Arc<Node>,
    app_id: &str,
    from: u64,
    subscriber: Option<String>,
    visitor: Option<String>,
    principal: Option<Principal>,
    peer_judged: bool,
) -> Result<Option<impl Stream<Item = Result<Event, Infallible>>>, ApiError> {
    let Some(g) = node.hosted_even_empty(app_id) else {
        return Ok(None);
    };
    let place = node.event_place(&g, app_id, from).await?;
    let batches = unsent_events(node, app_id, &g, place);
    let (node, app) = (Arc::clone(node), app_id.to_owned());
    let judged = batches.then(move |(missing, batch)| {
        let (node, app, subscriber) = (Arc::clone(&node), app.clone(), subscriber.clone());
        let (principal, visitor) = (principal.clone(), visitor.clone());
        async move {
            if principal.is_none()
                && visitor.is_none()
                && batch.iter().all(|e| e.audience.is_none())
            {
                return Some((missing, batch));
            }
            // Every event of the batch is here already: a round begun now names an
            // index at or past every change committed before any of them.
            let (app, org) = fresh_app_for_events(&node, principal.as_ref(), &app).await?;
            // Reach is judged already: above, or by the peer that asked.
            let reached = principal.is_some()
                || peer_judged
                || admitted_by(&node, (&app, org.as_ref()), subscriber.as_deref(), None);
            let heard = node.sys(|s| {
                batch
                    .into_iter()
                    .filter(|e| match (&e.audience, visitor.as_deref()) {
                        // A visitor hears only what is addressed to it, or its own run's `caller`
                        // events; its link is judged above, or by the peer that asked.
                        (None, Some(_)) => false,
                        (Some(audience), Some(key)) => {
                            SystemState::visitor_hears(audience, e.visitor.as_deref(), key)
                        }
                        (None, None) => true,
                        (Some(audience), None) => {
                            let (from, to) = (e.caller.as_deref(), subscriber.as_deref());
                            reached && s.hears(&app, audience, from, to, org.as_ref())
                        }
                    })
                    .collect::<Vec<_>>()
            });
            Some((missing, heard))
        }
    });
    let stream = judged
        .take_while(|batch| std::future::ready(batch.is_some()))
        .flat_map(|batch| {
            let (missing, events) = batch.unwrap_or_default();
            // No id: an app's own event always has one, whatever its name.
            let reset = missing.then(|| Event::default().event("events-reset").data("{}"));
            let events = events.into_iter().map(|e| {
                Event::default()
                    .id(format!("{}:{}", e.index, e.seq))
                    .event(e.kind)
                    .data(serde_json::to_string(&e.data).unwrap_or_default())
            });
            futures_util::stream::iter(reset.into_iter().chain(events).map(Ok))
        });
    Ok(Some(stream))
}

/// The events of `app_id` after `place` as this replica's ring comes to hold them, each batch
/// with whether some before it are gone. Ends when the app leaves `group` here.
fn unsent_events(
    node: &Arc<Node>,
    app_id: &str,
    group: &calimero_log::Group<AppMachine>,
    place: EventPlace,
) -> impl Stream<Item = (bool, Vec<EventRecord>)> {
    let (node, app, group) = (Arc::clone(node), app_id.to_owned(), group.id());
    let EventPlace {
        from,
        next,
        ring,
        other_log,
    } = place;
    futures_util::stream::unfold(
        (ring, next, other_log),
        move |(mut ring, mut next, reset)| {
            let (node, app) = (Arc::clone(&node), app.clone());
            async move {
                if reset {
                    return Some(((true, Vec::new()), (ring, next, false)));
                }
                loop {
                    if next >= *ring.borrow_and_update() {
                        ring.changed().await.ok()?;
                        continue;
                    }
                    let unsent = {
                        let g = node.hosted_even_empty(&app).filter(|g| g.id() == group)?;
                        g.read_local(|m, _| m.events_since(from, next, MAX_EVENT_BATCH))
                    };
                    next = unsent.next;
                    if unsent.missing || !unsent.events.is_empty() {
                        return Some(((unsent.missing, unsent.events), (ring, next, false)));
                    }
                }
            }
        },
    )
}

/// How a refusal names the release an app would run: `{package}@{version}`,
/// or the bundle of a raw development upload.
pub(crate) fn release_label(release: Option<&PackageRef>, bundle: &str) -> String {
    match release {
        Some(r) => format!("{}@{}", r.package, r.version),
        None => format!("bundle {bundle}"),
    }
}

// ---------------------------------------------------------------- organizations

#[derive(Deserialize)]
struct MetadataBody {
    metadata: Value,
}

/// A body that carries only a passkey confirmation (after a `412`).
#[derive(Deserialize, Default)]
#[cfg_attr(test, derive(utoipa::ToSchema), schema(as = ConfirmOnly))]
struct ConfirmOnlyBody {
    #[serde(default)]
    #[cfg_attr(test, schema(nullable = false))]
    confirm: Option<ConfirmBody>,
}

/// A membership change in `org`, approved by `p`'s passkey (412 first): the
/// consent to log with it ([`consent`] on `org:<org>`).
async fn org_consent(
    node: &Node,
    p: &Principal,
    org: &str,
    method: &str,
    args: &Value,
    confirm: Option<ConfirmBody>,
) -> Result<Value, ApiError> {
    consent(node, p, &format!("org:{org}"), method, args, confirm).await
}

// ---------------------------------------------------------------- recovery

/// The single source of a logged command's time: this node's clock (tests move it with
/// `Node::advance_clock`), stamped once and replicated with the command.
pub(crate) fn command_time(node: &Node) -> u64 {
    command_time_ms(node) / 1000
}

/// [`command_time`] in milliseconds, for a command that is compared with such times.
pub(crate) fn command_time_ms(node: &Node) -> u64 {
    node.app_clock().now_ms()
}

// ---------------------------------------------------------------- internal (peers)

/// Compare secrets without leaking where they differ.
pub(crate) fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    bool::from(subtle::ConstantTimeEq::ct_eq(a, b))
}

/// How many nodes that ask for the cluster key one node attests at once (each verifies a
/// quote, which in TDX mode fetches a release); past it, `429`.
pub const MAX_CONCURRENT_KEY_RELEASES: usize = 4;

/// How many cluster-key requests one node holds at once, most of them waiting for a system leader's
/// answer (`KEY_ROUNDS_WAIT`) in a round they share; past it, `429`.
pub const MAX_HELD_KEY_REQUESTS: usize = 64;

/// How long a node asked for the cluster key goes on asking for a system leader: one request that is
/// lost and an election, well under the 30 s the asker waits.
pub(crate) const KEY_ROUNDS_WAIT: Duration =
    crate::node::FORWARD_TIMEOUT.saturating_add(calimero_log::ELECTION_WAIT);

/// How often, at most, `internal_raft` warns that it accepted a Raft message
/// without an addressee: a peer on an earlier release sends one per heartbeat.
pub const NO_TARGET_WARN_EVERY: Duration = Duration::from_secs(60);

/// Whether a warning about an accepted message without an addressee is due:
/// true for the first one, then at most once per `NO_TARGET_WARN_EVERY` (one
/// slot per process, taken with a compare-and-swap, so concurrent messages
/// warn once between them). The count in between is in
/// `calimero_raft_misaddressed_total{reason="no_target"}`.
fn no_target_warning_due() -> bool {
    use std::sync::atomic::{AtomicU64, Ordering};
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = now_secs().max(1);
    let last = LAST.load(Ordering::Relaxed);
    (last == 0 || now.saturating_sub(last) >= NO_TARGET_WARN_EVERY.as_secs())
        && LAST
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
}

/// A blob id as a client gives it: base58 (what apps print, `BlobId`) or hex.
fn parse_blob_id(id: &str) -> Result<[u8; 32], ApiError> {
    if let Ok(raw) = hex::decode(id) {
        if let Ok(b) = <[u8; 32]>::try_from(raw.as_slice()) {
            return Ok(b);
        }
    }
    id.parse::<calimero_primitives::blobs::BlobId>()
        .map(|b| *b.as_ref())
        .map_err(|_| ApiError::bad_request("BAD_REQUEST", "not a blob id"))
}

/// Whether `account` may upload and list the files of `app`: its owner and the members of its
/// organization (not guests), even where the app is public; an organization's app's owner only
/// while a member ([`crate::system::SystemState::owner_acts`]). Judged on the app's and the
/// organization's own records ([`Node::authoritative_app`]), not root's mirror of them.
fn may_handle_files(node: &Node, app: &crate::types::AppRecord, account: Option<&str>) -> bool {
    let Some(app) = node.authoritative_app(&app.app_id) else {
        return false;
    };
    let org = node.org_of(&app.org);
    account.is_some_and(|a| {
        node.sys(|s| s.owner_acts(&app, a, org.as_ref()))
            || org
                .as_ref()
                .is_some_and(|o| o.role(a).is_some_and(|r| r >= OrgRole::Member))
    })
}

/// How a caller reached an instance (`Reach`): the origin registration a `site` session was opened
/// under, and whether it is held to the app: a session on one of its own pages, or a package key.
#[derive(Clone, Debug, Default)]
pub(crate) struct Reach {
    pub site: Option<crate::origins::SiteSession>,
    pub page: bool,
}

impl Reach {
    pub(crate) fn of(session: Option<&SessionClaims>, key: Option<&ApiKeyRecord>) -> Self {
        Self {
            site: session.and_then(site_of),
            page: session.is_some_and(|s| s.app.is_some())
                || key.is_some_and(|k| k.package.is_some()),
        }
    }
}

/// The origin registration `claims` were opened under, if a registered origin opened them.
pub(crate) fn site_of(claims: &SessionClaims) -> Option<crate::origins::SiteSession> {
    Some(crate::origins::SiteSession {
        origin: claims.origin.clone()?,
        package: claims.app.clone(),
        registration: claims.registration.clone(),
    })
}

/// The instance whose guest list judges `app`: the top of its unit, each parent read from its
/// own tenant record, not root's mirror of it.
fn guest_holder_of(node: &Node, app: &crate::types::AppRecord) -> crate::types::AppRecord {
    let mut at = app.clone();
    for _ in 0..crate::system::MAX_UNIT_LINKS_UP {
        let parent = node.sys(|s| s.unit_parent(&at.app_id).map(str::to_owned));
        match parent.and_then(|p| node.authoritative_app(&p)) {
            Some(parent) => at = parent,
            None => break,
        }
    }
    at
}

/// Whether the grants of `app` admit `account`, or a `site` session, right now: judged on the
/// app's and the organization's own records ([`Node::authoritative_app`]), the guest list of a
/// unit's top instance included, not root's mirror. Only site registrations and the release's
/// `guests` policy are root's, so a caller reads them after a root and tenant round.
fn grants_admit(
    node: &Node,
    app: &crate::types::AppRecord,
    account: Option<&str>,
    site: Option<&crate::origins::SiteSession>,
) -> bool {
    if !tuned!(node, GRANTS_INSIDE, true) {
        return false;
    }
    let app = node.authoritative_app(&app.app_id);
    app.is_some_and(|app| {
        let org = node.org_of(&app.org);
        admitted_by(node, (&app, org.as_ref()), account, site)
    })
}

/// [`grants_admit`] on the records of an app and its organization the latter's own group holds.
fn admitted_by(
    node: &Node,
    (app, org): (&crate::types::AppRecord, Option<&crate::types::Org>),
    account: Option<&str>,
    site: Option<&crate::origins::SiteSession>,
) -> bool {
    let account_reaches = match (account, org) {
        (Some(a), Some(o)) if o.role(a).is_none() && !app.access.anyone() => {
            let holder = guest_holder_of(node, app);
            (o.personal && app.access.names(a))
                || (holder.access.names(a) && node.sys(|s| s.guests_allowed(&holder, Some(o))))
        }
        _ => node.sys(|s| s.may_reach(app, account, org)),
    };
    account_reaches || site.is_some_and(|x| node.sys(|s| s.site_reaches(app, x)))
}

/// Whether a caller is inside `app` for bytes egress: whoever may handle its files
/// ([`may_handle_files`]) or whom its grants admit ([`grants_admit`]).
fn inside_app(
    node: &Node,
    app: &crate::types::AppRecord,
    account: Option<&str>,
    site: Option<&crate::origins::SiteSession>,
) -> bool {
    may_handle_files(node, app, account) || grants_admit(node, app, account, site)
}

/// Whether `account` may manage `app`'s data (its owner, of an organization's
/// app while a member of it, or an admin of its organization): delete its
/// blobs ([`crate::system::SystemState::manages_app`]). Judged on the app's and the
/// organization's own records ([`Node::authoritative_app`]), not root's mirror of them.
fn manages_app(node: &Node, app: &crate::types::AppRecord, account: Option<&str>) -> bool {
    account.is_some_and(|a| manages_each(node, std::slice::from_ref(app), a) == [true])
}

/// [`manages_app`] of each of `apps`, their organizations read once each.
pub(crate) fn manages_each(
    node: &Node,
    apps: &[crate::types::AppRecord],
    account: &str,
) -> Vec<bool> {
    let mut orgs = HashMap::new();
    let manages = |app: &crate::types::AppRecord| {
        let Some(app) = node.authoritative_app(&app.app_id) else {
            return false;
        };
        let org = (orgs.entry(app.org.clone())).or_insert_with(|| node.org_of(&app.org));
        node.sys(|s| s.manages_app(&app, account, org.as_ref()))
    };
    apps.iter().map(manages).collect()
}

// ---------------------------------------------------------------- ops (mdma)

fn operator(node: &Node, headers: &HeaderMap) -> Result<(), ApiError> {
    // Relayed from a node that checked the token against its own configuration
    // (`relay::OPERATOR_HEADER`, taken only from an identified peer).
    if relay::operator_vouched(headers) {
        return Ok(());
    }
    let given = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "))
        .unwrap_or_default();
    // The token itself, or (`--ops-token-sha256`) only its hash, so the
    // machine's metadata need not hold a usable credential.
    let ok = match (&node.config.ops_token, &node.config.ops_token_sha256) {
        (Some(expected), _) => ct_eq(given.as_bytes(), expected.as_bytes()),
        (None, Some(hash)) => ct_eq(
            hex::encode(sha256(given.as_bytes())).as_bytes(),
            hash.to_ascii_lowercase().as_bytes(),
        ),
        (None, None) => return Err(ApiError::forbidden("the Ops API is disabled on this node")),
    };
    // No header and an empty bearer are the same nothing: never a credential,
    // whatever the node was configured with.
    let ok = ok && !given.is_empty();
    if ok {
        Ok(())
    } else {
        Err(ApiError::forbidden("operator credential required"))
    }
}

/// `GET /metrics` on `--metrics-listen`: the same text, in plain HTTP.
pub async fn plain_metrics(State(node): State<Arc<Node>>) -> Response {
    let disk = crate::metrics::disk_sample(&node.config.data_dir).await;
    node.note_system_state_sizes().await;
    metrics_response(&node, disk)
}

/// Prometheus text: directory counts, this node's groups and streams, system
/// membership, the build's release; never names or state.
fn metrics_response(node: &Node, disk: (u64, u64)) -> Response {
    use std::fmt::Write as _;
    let (nodes, job_nodes, apps, accounts, orgs, packages, bundle_bytes) = node.sys(|s| {
        (
            s.replica_nodes().count(),
            s.job_nodes().count(),
            s.apps.records.len(),
            s.accounts.records.len(),
            s.orgs.records.len(),
            s.packages.records.len(),
            s.packages.bundles.values().map(|b| b.size).sum::<u64>(),
        )
    });
    let system = node.system_status();
    let hosted: Vec<(String, calimero_log::Status)> = node
        .sys(|s| s.apps.records.keys().cloned().collect::<Vec<_>>())
        .into_iter()
        .filter_map(|a| node.hosted_even_empty(&a).map(|g| (a, g.status())))
        .collect();
    let mut out = String::new();
    let mut gauge = |name: &str, help: &str, value: u64| {
        let _r = writeln!(
            out,
            "# HELP {name} {help}\n# TYPE {name} gauge\n{name} {value}"
        );
    };
    gauge(
        "calimero_cluster_nodes",
        "Replica nodes in the directory.",
        nodes as u64,
    );
    gauge(
        "calimero_cluster_job_nodes",
        "Job nodes in the directory.",
        job_nodes as u64,
    );
    gauge(
        "calimero_apps",
        "App instances in the directory.",
        apps as u64,
    );
    gauge("calimero_accounts", "Accounts.", accounts as u64);
    gauge("calimero_orgs", "Organizations.", orgs as u64);
    gauge("calimero_packages", "Installed packages.", packages as u64);
    gauge(
        "calimero_bundle_bytes",
        "Bytes of uploaded bundles.",
        bundle_bytes,
    );
    gauge(
        "calimero_hosted_groups",
        "App groups this node holds a replica of.",
        hosted.len() as u64,
    );
    gauge(
        "calimero_leading_groups",
        "App groups this node leads.",
        hosted.iter().filter(|(_, s)| s.is_leader).count() as u64,
    );
    let (open, waiting) = (node.open_differences(), node.unreported_differences());
    let differing: std::collections::BTreeSet<_> = open.keys().chain(waiting.keys()).collect();
    gauge(
        "calimero_apps_differing",
        "App groups, also ones their app left, whose replicas' states differed and that wait for the operator's decision, though the replicas agree again; the same on every node.",
        differing.len() as u64,
    );
    gauge(
        "calimero_differences_full",
        "Those of `calimero_apps_differing` that differed more often than their record shows: only a decision that no replica was right closes one.",
        open.values().chain(waiting.values()).filter(|r| r.full).count() as u64,
    );
    let now = crate::types::now_ms();
    let not_compared = node.apps_not_compared();
    gauge(
        "calimero_apps_not_compared",
        "Apps this node leads whose state it could not compare with every other voter's for over an hour, so nobody can say whether they differ (0 below the cluster version that records differences).",
        not_compared.iter().filter(|n| n.is_long(now)).count() as u64,
    );
    gauge(
        "calimero_segments_missing",
        "File segments the apps hosted here list that this node did not hold at its last completed repair pass (not updated when a pass ends early).",
        node.segments_missing.load(Ordering::Relaxed),
    );
    let (waiting, held, lost) = node.backup_files.counts();
    if let Some(waiting) = waiting {
        gauge(
            "calimero_backup_segments_waiting",
            "File segments backups in the backup directory list that are not copied there yet.",
            waiting,
        );
    }
    gauge(
        "calimero_backup_segments_held",
        "File segments no app lists any more that this node keeps only until a backup copied them, at its last sweep.",
        held,
    );
    if let Some(checked) = node.backups_checked() {
        let (groups, good) = checked.counts();
        gauge(
            "calimero_backup_groups_not_good",
            "Groups this node backs up whose newest backup is not good, at its last backup pass (GET /ops/status says why).",
            (groups - good) as u64,
        );
        gauge(
            "calimero_backup_pieces_on",
            "1 while this node backs its apps up as their log entries, 0 while as whole states.",
            u64::from(node.backs_apps_up_in_pieces()),
        );
    }
    gauge(
        "calimero_backup_pieces_stopped",
        "1 while the apps' log entries are backed up no more: the backup directory's disk is nearly full.",
        u64::from(node.pieces_stopped()),
    );
    gauge(
        "calimero_event_streams",
        "Event and presence streams open on this node.",
        node.event_streams.open() as u64,
    );
    gauge(
        "calimero_system_applied",
        "The system group's applied index here.",
        system.applied,
    );
    gauge(
        "calimero_system_leader",
        "1 when this node leads the system group.",
        u64::from(system.is_leader),
    );
    gauge(
        "calimero_system_voters",
        "System group voters.",
        system.voters.len() as u64,
    );
    gauge(
        "calimero_system_learners",
        "System group learners.",
        system.learners.len() as u64,
    );
    let (allowed, on, blockers) = node.read_lease_state();
    gauge(
        "calimero_read_lease_allowed",
        "App groups only: 0 when the operator switched their read lease off (--app-read-lease off), 1 otherwise.",
        u64::from(allowed),
    );
    gauge(
        "calimero_read_lease_on",
        "App groups only: 1 while this node lets the app groups it leads serve strong reads from a lease, without a round to the followers.",
        u64::from(on),
    );
    let _r = writeln!(
        out,
        "# HELP calimero_read_lease_blocked Always 1: a node that can vote in an app group and keeps this node's automatic read lease off, by why (other_clock_source: it answered with a clock source other than tsc; no_answer: it gave no answer that counts).\n# TYPE calimero_read_lease_blocked gauge"
    );
    for (peer, reason) in &blockers {
        let _r = writeln!(
            out,
            "calimero_read_lease_blocked{{peer=\"{peer}\",reason=\"{reason}\"}} 1"
        );
    }
    let _r = writeln!(
        out,
        "# HELP calimero_backup_segments_lost_total File segments of deleted files that were gone before a backup listing them had them: that backup does not restore whole.\n# TYPE calimero_backup_segments_lost_total counter\ncalimero_backup_segments_lost_total {lost}"
    );
    let _r = writeln!(
        out,
        "# HELP calimero_backup_pack_gaps_total Times this node's packs of an app did not go on from its last one, by cause: `limit` (the log kept for them reached a limit), `began` (it had just begun to write for the app, as after a leader change: packs of other nodes may hold what is missing) or `other`.\n# TYPE calimero_backup_pack_gaps_total counter"
    );
    for (cause, gaps) in node.pack_gaps() {
        let _r = writeln!(
            out,
            "calimero_backup_pack_gaps_total{{cause=\"{cause}\"}} {gaps}"
        );
    }
    let _r = writeln!(
        out,
        "# HELP calimero_build_conflicts_total Entries this node appended that applied as conflicts and ran again.\n# TYPE calimero_build_conflicts_total counter\ncalimero_build_conflicts_total {}",
        node.conflicts.load(std::sync::atomic::Ordering::Relaxed)
    );
    let _r = writeln!(
        out,
        "# HELP calimero_system_read_rounds_total Read-index rounds this node began on the system group (one per request that needs fresh system state, shared by requests that wait together).\n# TYPE calimero_system_read_rounds_total counter\ncalimero_system_read_rounds_total {}",
        node.sys_rounds.load(std::sync::atomic::Ordering::Relaxed)
    );
    let _r = writeln!(
        out,
        "# HELP calimero_system_read_checks_total Checks that asked for fresh system state, whether they began a round, shared one with requests that waited together, or were served from the read-index lease (--sys-read-lease-ms). 1 - rounds/checks is the share no round of its own served.\n# TYPE calimero_system_read_checks_total counter\ncalimero_system_read_checks_total {}",
        node.sys_checks.load(std::sync::atomic::Ordering::Relaxed)
    );
    let _r = writeln!(
        out,
        "# HELP calimero_replica_strong_views_total Strong views this replica answered itself after a read index from the app's leader, instead of sending them to the leader.\n# TYPE calimero_replica_strong_views_total counter\ncalimero_replica_strong_views_total {}",
        node.replica_strong_views.load(std::sync::atomic::Ordering::Relaxed)
    );
    // The control plane's share of this node, by family: what grows with organizations and
    // sessions, and what each scaling step should move off it.
    let families = node.family_metrics();
    let _r = writeln!(
        out,
        "# HELP calimero_system_family_groups Tenant and session groups this node hosts, by family and its role in them (voter, learner; leader counts the ones it also leads).\n# TYPE calimero_system_family_groups gauge"
    );
    for (family, c) in &families {
        for (role, n) in [
            ("voter", c.voter),
            ("learner", c.learner),
            ("leader", c.leader),
        ] {
            let _r = writeln!(
                out,
                "calimero_system_family_groups{{family=\"{family}\",role=\"{role}\"}} {n}"
            );
        }
    }
    let _r = writeln!(
        out,
        "# HELP calimero_system_family_applied The applied indexes of the system-family groups this node hosts, summed by family (root is the system group's): its rate is the entries of that family this node applies a second. It falls when a deleted organization's group is dropped.\n# TYPE calimero_system_family_applied gauge\ncalimero_system_family_applied{{family=\"root\"}} {}",
        system.applied
    );
    for (family, c) in &families {
        let _r = writeln!(
            out,
            "calimero_system_family_applied{{family=\"{family}\"}} {}",
            c.applied
        );
    }
    let (accounts, orgs, apps) = node.sys(|s| {
        (
            s.accounts.records.len(),
            s.orgs.records.len(),
            s.apps.records.len(),
        )
    });
    let _r = writeln!(
        out,
        "# HELP calimero_system_records Records the root system state holds here, by kind: what the control plane's size follows.\n# TYPE calimero_system_records gauge\ncalimero_system_records{{kind=\"accounts\"}} {accounts}\ncalimero_system_records{{kind=\"orgs\"}} {orgs}\ncalimero_system_records{{kind=\"apps\"}} {apps}"
    );
    let li = node.leader_index_counts();
    let _r = writeln!(
        out,
        "# HELP calimero_leader_index_requests_total Read-index requests this node sent to other groups' leaders (internal/read-index, or one group's route), and the groups they asked for: more groups than requests is rounds sent together. Unanswered groups got no index (no leader, unreachable) and their rounds tried again.\n# TYPE calimero_leader_index_requests_total counter\ncalimero_leader_index_requests_total {}\n# TYPE calimero_leader_index_groups_total counter\ncalimero_leader_index_groups_total {}\n# TYPE calimero_leader_index_unanswered_total counter\ncalimero_leader_index_unanswered_total {}",
        li.requests, li.groups, li.unanswered
    );
    let (quiet_led, quiet_followed) = node.engine.quiet_counts();
    let _r = writeln!(
        out,
        "# HELP calimero_raft_quiet_groups Raft groups quiet here (idle, sending no heartbeats until written to), as their leader and as a follower: how much of the idle cost of many groups this node is spared.\n# TYPE calimero_raft_quiet_groups gauge\ncalimero_raft_quiet_groups{{role=\"leader\"}} {quiet_led}\ncalimero_raft_quiet_groups{{role=\"follower\"}} {quiet_followed}"
    );
    let _r = writeln!(
        out,
        "# HELP calimero_group_applied An app group's applied index here.\n# TYPE calimero_group_applied gauge"
    );
    for (_app, s) in &hosted {
        let _r = writeln!(
            out,
            "calimero_group_applied{{group=\"{}\"}} {}",
            s.group, s.applied
        );
    }
    let _r = writeln!(
        out,
        "# HELP calimero_removed_node_still_member On the system group's leader: a node removed from the fleet that is still in the system group, or a voter of a tenant or session group; present only until it is in none. The log says why it waits.\n# TYPE calimero_removed_node_still_member gauge"
    );
    for id in node.uncommitted_removals() {
        let _r = writeln!(out, "calimero_removed_node_still_member{{node=\"{id}\"}} 1");
    }
    // Raft per group (the system group as `system`), disk, then requests.
    let mut samples = vec![crate::metrics::raft_sample(
        "system".to_owned(),
        &node.system,
        &system,
    )];
    for app in node.sys(|s| s.apps.records.keys().cloned().collect::<Vec<_>>()) {
        if let Some(g) = node.hosted_even_empty(&app) {
            samples.push(crate::metrics::raft_sample(
                g.id().to_string(),
                &g,
                &g.status(),
            ));
        }
    }
    crate::metrics::render_raft(&mut out, &samples);
    // Per-app usage: only the apps this node hosts keep their series.
    let here: std::collections::HashSet<&str> = hosted.iter().map(|(a, _)| a.as_str()).collect();
    node.usage.retain(|app| here.contains(app));
    node.usage.render(&mut out);
    // Egress: an app's series stay while the cluster knows it, hosted here or not.
    node.sys(|s| {
        node.usage
            .retain_egress(|key| crate::usage::egress::known(s, key));
    });
    node.usage.render_egress(&mut out);
    crate::metrics::render_node(&mut out, node.config.node_id, disk);
    crate::metrics::render_process(&mut out);
    crate::metrics::render_db_memory(&mut out, &node.engine.memory());
    crate::metrics::render(&mut out);
    let _r = writeln!(
        out,
        "# HELP calimero_build_info This node's release.\n# TYPE calimero_build_info gauge\ncalimero_build_info{{release=\"{}\"}} 1",
        node.own_release().replace('"', "")
    );
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        out,
    )
        .into_response()
}

/// How long `/ops/placement` waits for a node it has not attested yet to name
/// its release; one that does not answer by then is listed with none.
pub(crate) const PLACEMENT_RELEASE_WAIT: Duration = Duration::from_secs(2);

/// A page of a list: the items after `cursor` (opaque, from the last page's `next`), at most
/// `limit` of them (default and most: [`MAX_REPORT_PAGE`]). Every list route takes it
/// ([Pagination](https://calimero-network.github.io/core/operate/api-reference/#pagination)).
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PageQuery {
    #[serde(default)]
    cursor: Option<String>,
    #[serde(default)]
    limit: Option<String>,
}

impl PageQuery {
    fn limit(&self) -> Result<usize, ApiError> {
        match self.limit.as_deref().map(str::parse::<usize>) {
            None => Ok(MAX_REPORT_PAGE),
            Some(Ok(n)) if (1..=MAX_REPORT_PAGE).contains(&n) => Ok(n),
            Some(_) => Err(ApiError::bad_request(
                "BAD_LIMIT",
                &format!("limit is 1 to {MAX_REPORT_PAGE}"),
            )),
        }
    }

    /// The key the cursor resumes after.
    fn after(&self) -> Result<Option<String>, ApiError> {
        self.cursor.as_deref().map(report::key_of).transpose()
    }
}

/// Every registered node's attested release, attesting a node first if this
/// one has not yet (each waits at most [`PLACEMENT_RELEASE_WAIT`]).
async fn attested_releases(node: &Node) -> BTreeMap<u64, Option<String>> {
    let ids: Vec<u64> = node.sys(|s| s.fleet.nodes.keys().copied().collect());
    let releases = futures_util::future::join_all(
        ids.iter()
            .map(|id| tokio::time::timeout(PLACEMENT_RELEASE_WAIT, node.release_of_node(*id))),
    )
    .await;
    ids.into_iter()
        .zip(releases)
        .map(|(id, r)| (id, r.ok().flatten()))
        .collect()
}

/// The most a report waits for one app's replicas to name its last write
/// ([`Node::last_write_ms`]). A report asks for one page's apps at once, at
/// most [`MAX_REPORT_PAGE`].
pub(crate) const LAST_WRITE_WAIT: Duration = Duration::from_secs(2);

/// Set each of a report's `apps` entries' `lastWriteAt`: when the app last
/// committed a write (Unix seconds, the entry's timestamp, so every replica
/// names the same one); `null` before its first write, or when no replica
/// answered within [`LAST_WRITE_WAIT`].
async fn with_last_writes(node: &Node, apps: &mut [Value]) {
    let records: Vec<Option<crate::types::AppRecord>> = node.sys(|s| {
        apps.iter()
            .map(|a| {
                a["app"]
                    .as_str()
                    .and_then(|id| s.apps.records.get(id))
                    .cloned()
            })
            .collect()
    });
    let writes = futures_util::future::join_all(records.iter().map(|r| async move {
        let r = r.as_ref()?;
        tokio::time::timeout(LAST_WRITE_WAIT, node.last_write_ms(r))
            .await
            .ok()
            .flatten()
    }))
    .await;
    for (app, ms) in apps.iter_mut().zip(writes) {
        app["lastWriteAt"] = json!(ms.map(|ms| ms / 1000));
    }
}

/// The report of one approval scope's apps for an account: an
/// organization's (`org`) or the account's own outside one (`None`). Lists
/// the apps the account reaches or may upgrade, within what its credential
/// is scoped to (a package-bound session: that package's apps; an API key:
/// those its limits admit). Each app carries when it last committed a write
/// ([`with_last_writes`]).
async fn scope_report(
    node: &Node,
    p: &Principal,
    account: &str,
    org: Option<&str>,
    after: Option<&str>,
    limit: usize,
) -> AppsReport {
    // A peer is attested once and its release kept (`Node::release_of_node`),
    // so this contacts a node only the first time, at most
    // `PLACEMENT_RELEASE_WAIT` each.
    let releases = attested_releases(node).await;
    // Each node's runtime, which decides which newer release an app can
    // reach (`report::app_json`); kept a while (`Node::runtime_of_node`).
    let nodes: Vec<u64> = node.sys(|s| s.replica_nodes().map(|n| n.id).collect());
    let runtimes = node.runtimes(&nodes).await;
    let bound = p.bound_app();
    // Each app's organization, read from its shard, for the reach check below.
    let org_recs: std::collections::HashMap<crate::types::OrgId, crate::types::Org> = node
        .sys(|s| {
            s.apps
                .records
                .values()
                .map(|a| a.org.clone())
                .collect::<std::collections::BTreeSet<_>>()
        })
        .into_iter()
        .filter_map(|o| node.org_of(&o).map(|r| (o, r)))
        .collect();
    let mut out = node.sys(|s| {
        let keep = |a: &crate::types::AppRecord| {
            // An organization's apps, or (no `org`) the account's own,
            // wherever they are.
            let in_scope = match org {
                Some(o) => a.org == o,
                None => a.owner == account,
            };
            in_scope
                && (s.may_reach(a, Some(account), org_recs.get(&a.org))
                    || s.approves_upgrades_at(org_recs.get(&a.org), account))
                && bound.is_none_or(|pkg| {
                    report::release_of_app(s, a, Reader::Account(account))
                        .is_some_and(|r| r.package == pkg)
                })
                && p.origin_admits(s, Some(&a.app_id))
                && p.api_key.as_ref().is_none_or(|k| s.key_admits(k, a))
        };
        let (page, next) = report::page(s, after, limit, keep);
        let apps: Vec<Value> = page
            .into_iter()
            .map(|a| report::app_json(s, a, &releases, &runtimes, Reader::Account(account)))
            .collect();
        // The organization's set, or for the account's own apps its only
        // organization's (each app's own is in its entry).
        let approved = match org {
            Some(o) => s.approved_for(o),
            None => match s.orgs_of(account).as_slice() {
                [one] => s.approved_for(one),
                _ => None,
            },
        };
        let scope = match org {
            Some(o) => AppScope::Org {
                org: o.to_owned(),
                personal: None,
                joint: None,
            },
            None => AppScope::Account,
        };
        AppsReport {
            scope,
            governance: s.governance(),
            approved_releases: report::approved_releases(approved),
            cluster_releases: report::cluster_releases(&releases, approved),
            items: apps,
            next,
        }
    });
    with_last_writes(node, &mut out.items).await;
    out
}

/// `GET /orgs/{org}/apps` and `GET /auth/apps`: a page of one approval scope's apps, with the
/// scope's approved releases and the releases the cluster's nodes run.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct AppsReport {
    scope: AppScope,
    governance: crate::system::Governance,
    approved_releases: Option<Vec<String>>,
    cluster_releases: Vec<report::ClusterRelease>,
    items: Vec<Value>,
    next: Option<String>,
}

/// The scope whose approvals cover an app: an organization (`personal: true` for its owner's
/// personal one), or the account's own apps.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub(crate) enum AppScope {
    /// An organization's apps.
    Org {
        org: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        personal: Option<bool>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        joint: Option<bool>,
    },
    /// The account's own apps, wherever they are.
    Account,
}

/// `409`: a write that only this release, or a newer one, understands, refused while
/// a registered node runs an older release or could not be attested
/// (`Node::require_current_release`, whose callers are what it refuses).
pub const UPGRADE_PENDING: &str = "UPGRADE_PENDING";

/// `409`: a command (or a field of one) that a node of the cluster does not
/// support yet, refused before it is proposed, so no node skips an entry the
/// others apply (`system::cluster_version`). The message names the feature and
/// the version it needs; `details` is `{ feature, needs, active }`.
pub const FEATURE_NOT_ACTIVE: &str = "FEATURE_NOT_ACTIVE";

/// Refused unless the deployment gave the operator this decision
/// (`--release-approvals`, `--app-upgrades`, `--outbound-approvals`).
fn operator_holds(
    node: &Node,
    which: fn(&crate::system::Governance) -> crate::system::Authority,
    what: &str,
) -> Result<(), ApiError> {
    if which(&node.sys(crate::system::SystemState::governance))
        == crate::system::Authority::Operator
    {
        Ok(())
    } else {
        Err(ApiError::forbidden(&format!(
            "this cluster was deployed with {what} decided by each app's owner"
        )))
    }
}

/// The owner's side of [`operator_holds`]: refused where the operator decides.
pub(crate) fn owner_holds(
    node: &Node,
    which: fn(&crate::system::Governance) -> crate::system::Authority,
    what: &str,
) -> Result<(), ApiError> {
    if which(&node.sys(crate::system::SystemState::governance)) == crate::system::Authority::Owner {
        Ok(())
    } else {
        Err(ApiError::forbidden(&format!(
            "this cluster was deployed with {what} decided by its operator"
        )))
    }
}

/// The operator's signature over a decision, as mdma sends it: the nonce of
/// the statement it signed (from the `428 OPERATOR_SIGNATURE_REQUIRED` that
/// named it, or its own) and the Ed25519 signature, hex.
#[derive(Clone, Debug, Default, Deserialize)]
struct OperatorProofBody {
    nonce: String,
    signature: String,
}

/// The future `make` makes, on the heap and never in its caller's frame: in a debug build a match
/// that awaits many futures has a frame with room for every one of them.
pub(crate) fn boxed<F: Future>(make: impl FnOnce() -> F) -> Pin<Box<F>> {
    Box::pin(make())
}

/// `421 NOT_LEADER`: send it to the group's leader at `leader_url`, node `leader` where it
/// is known (absent from `details` otherwise).
pub(crate) fn not_leader(message: &str, leader: Option<u64>, leader_url: &str) -> ApiError {
    let mut details = json!({ "leader": leader, "leaderUrl": leader_url });
    if leader.is_none() {
        let _gone = details.as_object_mut().and_then(|d| d.remove("leader"));
    }
    ApiError::new(421, "NOT_LEADER", message).with_details(details)
}

/// `412 CONFIRM_REQUIRED`: a passkey of `allow` signs `challenge` under the relying party
/// `rp_id`, and the same request sent again with that assertion names `id`.
pub(super) fn confirm_required(
    message: &str,
    id: &str,
    challenge: &[u8],
    rp_id: &str,
    allow: &[String],
) -> ApiError {
    ApiError::new(412, "CONFIRM_REQUIRED", message).with_details(json!({
        "challengeId": id,
        "challenge": b64url(challenge),
        "rpId": rp_id,
        "allowCredentials": allow,
    }))
}

/// `428 OPERATOR_SIGNATURE_REQUIRED`: the operator key of `cluster` signs `statement`; the
/// exact bytes to sign go in `message` (base64).
pub(super) fn operator_signature_required(
    statement: &crate::proof::Statement,
    cluster: &str,
) -> ApiError {
    let message = statement.operator_message(cluster);
    ApiError::new(
        428,
        "OPERATOR_SIGNATURE_REQUIRED",
        "sign this decision with the operator key and send it again with operatorProof",
    )
    .with_details(json!({
        "subject": statement.subject,
        "method": statement.method,
        "args": statement.args,
        "nonce": statement.nonce,
        "cluster": cluster,
        "message": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, message),
    }))
}

/// The latest time an operator's decision was taken at in the groups that may apply one on
/// `subject` (an app, `org:<id>`, or the cluster): root, and the organization's.
fn operator_time(node: &Node, subject: &str) -> u64 {
    let org = node.sys(|s| match subject.strip_prefix("org:") {
        Some(org) => Some(org.to_owned()),
        None => s.apps.records.get(subject).map(|app| app.org.clone()),
    });
    let root = node.sys(|s| *s.operator_time);
    org.map_or(root, |org| {
        root.max(node.sys_org(&org, |s| *s.operator_time))
    })
}

/// Logs the cluster version that changes what the operator signs about an app, where every node
/// supports it: raised after the statement, the signature would be for another change.
async fn settle_app_statements(node: &Node) {
    let feature = crate::system::cluster_version::Feature::OperatorStatements;
    let _below = node.require_features(&[feature]).await;
}

/// The operator's proof for `method` on `subject` with `args`, to log with
/// the decision ([`crate::proof::OperatorProof`]). Without one: `428
/// OPERATOR_SIGNATURE_REQUIRED`, naming the statement and the exact bytes to
/// sign under a fresh nonce. A proof that does not verify under the recorded
/// operator key: `403`.
fn operator_proof(
    node: &Node,
    subject: &str,
    method: &str,
    args: &Value,
    given: Option<OperatorProofBody>,
) -> Result<Value, ApiError> {
    let (key, expires) = node.sys(|s| {
        let expires = s.cluster_brings(crate::system::cluster_version::Feature::OperatorStatements);
        (s.fleet.operator_key.clone(), expires)
    });
    let at = command_time(node);
    // From the log's time where that is ahead of this node's clock, so what is signed now applies.
    let from = at.max(operator_time(node, subject));
    let expires_at = from.saturating_add(crate::proof::OPERATOR_STATEMENT_SECS);
    let mut statement = crate::proof::Statement::for_operator(subject, method, args, expires_at);
    let Some(given) = given else {
        let Some(key) = key else {
            return Err(ApiError::forbidden(
                "no operator key is registered: start the nodes with --operator-key",
            ));
        };
        return Err(operator_signature_required(&statement, &key.cluster));
    };
    statement.nonce = given.nonce;
    let proof = serde_json::to_value(crate::proof::OperatorProof {
        statement,
        signature: given.signature,
        at,
    })
    .unwrap_or_default();
    // Checked here too, so a bad signature is a 403 and not a log refusal.
    let _checked = crate::proof::verify_operator(&proof, key.as_ref(), expires)
        .map_err(|e| ApiError::new(403, "BAD_OPERATOR_SIGNATURE", e))?;
    Ok(proof)
}

/// What an operator decision that names nothing in its body (lifting a
/// deadline, removing a node, revoking a deployer, granting deployments) may
/// carry.
#[derive(Deserialize, Default)]
#[serde(deny_unknown_fields)]
struct OpsProofBody {
    #[serde(default, rename = "operatorProof")]
    operator_proof: Option<OperatorProofBody>,
}

/// An operator decision's body ([`OpsProofBody`] or the like) from bytes that may be empty
/// (a `DELETE`).
fn ops_proof_body<T: Default + serde::de::DeserializeOwned>(body: &[u8]) -> Result<T, ApiError> {
    if body.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(body).map_err(|e| ApiError::bad_request("BAD_REQUEST", &e.to_string()))
}

/// An RFC 3339 time in the API as Unix seconds, as the log keeps it.
fn unix_secs(t: Option<&str>, field: &str) -> Result<Option<u64>, ApiError> {
    t.map(|t| {
        time::OffsetDateTime::parse(t, &time::format_description::well_known::Rfc3339)
            .ok()
            .and_then(|t| u64::try_from(t.unix_timestamp()).ok())
            .ok_or_else(|| {
                ApiError::bad_request(
                    "BAD_REQUEST",
                    &format!("`{field}` is an RFC 3339 time after 1970"),
                )
            })
    })
    .transpose()
}

// ---------------------------------------------------------------- deployers

// ---------------------------------------------------------------- sign-up

// ---------------------------------------------------------------- deployments

fn malformed(why: &'static str) -> ApiError {
    ApiError::bad_request("BAD_REQUEST", why)
}

/// `400 BAD_SECRET`: a secret's value is empty or longer than
/// [`crate::component::MAX_SECRET_VALUE_BYTES`].
fn bad_secret_value() -> ApiError {
    ApiError::bad_request("BAD_SECRET", crate::component::SECRET_VALUE_SIZE)
}

/// `400 BAD_SECRET` unless `name` is a secret's name and `value` fits.
fn check_secret(name: &str, value: &crate::component::SecretValue) -> Result<(), ApiError> {
    if !calimero_bundle::is_secret_name(name) {
        return Err(ApiError::bad_request(
            "BAD_SECRET",
            "a secret's name is A-Z, 0-9 and _, starting with a letter",
        ));
    }
    if !value.fits() {
        return Err(bad_secret_value());
    }
    Ok(())
}

/// The node's router: every route the sealed envelope may reach.
pub fn router(node: Arc<Node>) -> Router {
    let founded_again = node.live(|node| node.sys(|s| *s.founded_again));
    Router::new()
        .route("/health", get(health).layer(Extension(founded_again)))
        .route("/attestation", get(attestation))
        .route("/auth/account-proof", post(account_proof::prove))
        .route(
            "/package-origins/{package}",
            get(origins::list).post(origins::add).delete(origins::remove),
        )
        .route("/account/requests", post(crate::account_page::create))
        .route(
            "/account/requests/{request}/open",
            post(crate::account_page::open_app),
        )
        .route("/consent/requests", post(crate::consent_page::create))
        .route("/consent/{request}/result", get(crate::consent_page::result))
        .route(
            "/internal/consent/result",
            post(crate::consent_page::internal_result),
        )
        .route("/ops/served-origins", get(origins::ops_served))
        .route("/ops/nodes/{id}/receipt-key", get(account_proof::ops_receipt_key))
        .route(
            "/ops/apps/{app}/build",
            get(builds::ops_build_status).post(builds::ops_build),
        )
        .route("/ops/apps/{app}/restore", post(restore::ops_restore))
        .route("/ops/recover", post(restore::ops_recover))
        .route("/recover/holder", post(restore::recover_holder))
        .route("/ops/recovery-files", get(restore::ops_recovery_files))
        .merge(auth::routes())
        .merge(public_links::routes())
        .merge(embed_sites::routes())
        .merge(recovery::routes())
        .merge(backup_keys::routes())
        .merge(joint::routes())
        .merge(packages::routes())
        .merge(apps::routes())
        .merge(calls::routes())
        .merge(app_export::routes())
        .merge(bytes_egress::routes())
        .merge(public_views::routes())
        .merge(upgrades::routes())
        .merge(update_policies::routes())
        .merge(undo::routes())
        .merge(orgs::routes())
        .merge(approvals::routes())
        .merge(deployments::routes())
        .merge(sign_up::routes())
        .merge(internal::routes())
        .merge(watches::routes())
        .merge(ops::routes())
        // Inside the relay, which settles whether a relaying node vouched for the operator.
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&node),
            known_caller,
        ))
        // A route naming an organization this node holds no copy of goes whole to one that
        // holds it (`relay.rs`); inside the layers below, so it is metered and counted as any
        // answer is.
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&node),
            relay::relay,
        ))
        // Each app route's answer bytes, for the app (`usage::egress`); inside
        // the sealed envelope, so a sealed answer counts its plaintext once.
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&node),
            crate::usage::egress::meter,
        ))
        // Counted, timed and sized per route template (`metrics::track`);
        // inside the sealed envelope, so it sees what each handler answered.
        .route_layer(axum::middleware::from_fn(crate::metrics::track))
        // `Deprecation` on the routes `api-deprecations.toml` deprecates (docs: compatibility).
        .route_layer(axum::middleware::from_fn(deprecation::mark))
        // A client's JSON body past `MAX_JSON_BODY_BYTES` is refused before a handler parses it.
        .route_layer(axum::middleware::from_fn(cap_json_body))
        // Bundles (peer blob pushes, uploads) exceed axum's 2 MiB default; the sealed envelope caps requests at 64 MiB.
        .layer(axum::extract::DefaultBodyLimit::max(
            calimero_sealed::server::MAX_SEALED_BYTES,
        ))
        // Past its bound of client requests at once, a node answers `503` at
        // once (clients retry it) rather than queueing without end.
        .layer(axum::middleware::from_fn_with_state(Arc::clone(&node), admit))
        // Outermost, so what axum's extractors and router answer is the API's error too.
        .layer(axum::middleware::from_fn(json_rejections))
        .with_state(node)
}

/// The most of a rejection's plain-text body kept as the message of its JSON error.
const MAX_REJECTION_MESSAGE_BYTES: usize = 4 * 1024;

/// The status and code of the API error an extractor's or the router's refusal with `status`
/// becomes. A JSON body of the wrong shape (axum's `422`) is `400 BAD_REQUEST`, as a body a
/// handler parses itself is.
fn rejection_code(status: axum::http::StatusCode) -> (u16, &'static str) {
    match status.as_u16() {
        404 => (404, "NOT_FOUND"),
        405 => (405, "METHOD_NOT_ALLOWED"),
        413 => (413, "TOO_LARGE"),
        415 => (415, "UNSUPPORTED_MEDIA_TYPE"),
        s if s >= 500 => (s, "INTERNAL"),
        _ => (400, "BAD_REQUEST"),
    }
}

/// Answer an error that never went through [`ApiError`] (an extractor's rejection, a path or
/// method no route has, the body limit), which axum sends as plain text or with no body, as
/// the API's JSON error: `{ status, error, message }`, the plain text as the message.
/// Spec: [Errors](https://calimero-network.github.io/core/operate/admin-api/#errors)
async fn json_rejections(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let response = next.run(req).await;
    let status = response.status();
    let plain = response
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .is_none_or(|t| t.as_bytes().starts_with(b"text/plain"));
    if !(status.is_client_error() || status.is_server_error()) || !plain {
        return response;
    }
    let (mut parts, body) = response.into_parts();
    let text = axum::body::to_bytes(body, MAX_REJECTION_MESSAGE_BYTES)
        .await
        .map(|b| String::from_utf8_lossy(&b).trim().to_owned())
        .unwrap_or_default();
    let message = if text.is_empty() {
        status.canonical_reason().unwrap_or("refused").to_owned()
    } else {
        text
    };
    let (status, code) = rejection_code(status);
    let mut answer = ApiError::new(status, code, &message).into_response();
    parts.headers.remove(axum::http::header::CONTENT_TYPE);
    parts.headers.remove(axum::http::header::CONTENT_LENGTH);
    answer.headers_mut().extend(parts.headers);
    answer.extensions_mut().extend(parts.extensions);
    answer
}

/// The largest JSON body a client route reads. Bundles, files and byte bodies are not JSON and
/// keep the sealed envelope's limit; the cluster's own routes (`/internal/*`) and the
/// operator's (`/ops/*`, whose recovery imports list thousands of files) are not capped here:
/// `known_caller` checks who calls them.
pub const MAX_JSON_BODY_BYTES: usize = 4 * 1024 * 1024;

/// The most values a client's JSON body holds, counted by `too_many_values` before it is parsed:
/// a parsed body's size follows its values as well as its bytes.
pub const MAX_JSON_VALUES: usize = 16_384;

/// Client routes whose bodies may hold more than [`MAX_JSON_VALUES`] values: a call's and a
/// view's `args` are read as raw JSON and have a limit of their own (`calls::Args`), and a
/// holder's recovery lists its files in a type of its own.
const MANY_VALUES_ROUTES: [&str; 4] = [
    "/apps/{app}/intents",
    "/apps/{app}/views",
    "/apps/{app}/methods/{method}",
    "/recover/holder",
];

/// Whether the JSON text `body` holds more than [`MAX_JSON_VALUES`] values: its `,`, `:`, `[`
/// and `{` outside strings, at least one for each value but the first.
fn too_many_values(body: &[u8]) -> bool {
    let (mut values, mut in_string, mut escaped) = (0_usize, false, false);
    for b in body {
        match b {
            _ if escaped => escaped = false,
            b'\\' if in_string => escaped = true,
            b'"' => in_string = !in_string,
            b',' | b':' | b'[' | b'{' if !in_string => values += 1,
            _ => {}
        }
        if values > MAX_JSON_VALUES {
            return true;
        }
    }
    false
}

/// Refuses a JSON body past [`MAX_JSON_BODY_BYTES`] or [`MAX_JSON_VALUES`]: what a handler that
/// reads its body's bytes itself, whatever their content type, asks before it parses them.
fn json_fits(body: &[u8]) -> Result<(), ApiError> {
    if body.len() > MAX_JSON_BODY_BYTES {
        return Err(json_too_large());
    }
    if too_many_values(body) {
        return Err(ApiError::new(
            413,
            "TOO_LARGE",
            &format!("a JSON body holds at most {MAX_JSON_VALUES} values"),
        ));
    }
    Ok(())
}

fn json_too_large() -> ApiError {
    ApiError::new(
        413,
        "TOO_LARGE",
        &format!("a JSON body is at most {MAX_JSON_BODY_BYTES} bytes"),
    )
}

/// The route a new node asks for the cluster key on, before it is anyone's peer.
const CLUSTER_KEY_ROUTE: &str = "/internal/cluster-key";

/// The caller check of the cluster's own routes (a peer) and the operator's, ahead of the
/// extractors. The handlers judge the caller again, for what each may ask.
async fn known_caller(
    State(node): State<Arc<Node>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> Response {
    let path = req.uri().path();
    let known = if path.starts_with("/ops/") {
        operator(&node, req.headers())
    } else if path.starts_with("/internal/") && path != CLUSTER_KEY_ROUTE {
        let key = req.extensions().get::<calimero_sealed::PeerKey>().copied();
        internal::known_peer(&node, path, req.headers(), key.map(Extension)).await
    } else {
        Ok(())
    };
    match known {
        Ok(()) => next.run(req).await,
        Err(refusal) => refusal.into_response(),
    }
}

/// Refuse a client's JSON body past [`MAX_JSON_BODY_BYTES`] or [`MAX_JSON_VALUES`] with
/// `413 TOO_LARGE`, before any extractor parses it.
async fn cap_json_body(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let path = req.uri().path();
    let exempt =
        path != CLUSTER_KEY_ROUTE && ["/internal/", "/ops/"].iter().any(|p| path.starts_with(p));
    let many_values = req
        .extensions()
        .get::<axum::extract::MatchedPath>()
        .is_some_and(|m| MANY_VALUES_ROUTES.contains(&m.as_str()));
    let json = req
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| {
            let t = t.trim_start().to_ascii_lowercase();
            t.starts_with("application/json") || t.contains("+json")
        });
    if exempt || !json {
        return next.run(req).await;
    }
    if req
        .headers()
        .get(axum::http::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok()?.parse::<usize>().ok())
        .is_some_and(|n| n > MAX_JSON_BODY_BYTES)
    {
        return json_too_large().into_response();
    }
    let (parts, body) = req.into_parts();
    match axum::body::to_bytes(body, MAX_JSON_BODY_BYTES).await {
        Ok(bytes) => {
            if !many_values {
                if let Err(refusal) = json_fits(&bytes) {
                    return refusal.into_response();
                }
            }
            next.run(axum::extract::Request::from_parts(
                parts,
                axum::body::Body::from(bytes),
            ))
            .await
        }
        Err(_) => json_too_large().into_response(),
    }
}

/// Client requests a node serves at once by default (merod's
/// `--max-inflight-requests`): past it a request is answered `503` at once.
/// Load past what a node can serve made one in the scale test queue until its
/// latency reached tens of seconds and its rate fell to a few percent
/// ([core performance](https://github.com/calimero-network/core/blob/master/docs/design/core-performance.md)).
pub const MAX_INFLIGHT_REQUESTS: usize = 512;

/// Admit a client request within the node's bound of requests at once
/// (`Node::inflight`), else answer `503 UNAVAILABLE` at once, which clients
/// retry. The cluster's own traffic (`internal/*`: Raft, forwards), health,
/// the attestation and the operator's routes are never refused here: shedding
/// them would make an overloaded cluster lose its leaders.
///
/// A sealed request reaches here with its body already read and opened by the sealed layer.
/// A plain request (a `--dev` node only) takes its slot before its body is read, so a client
/// sending one slowly holds a slot meanwhile: a development node's concern only, which no
/// node serving sealed requests has.
async fn admit(
    State(node): State<Arc<Node>>,
    req: axum::extract::Request,
    next: axum::middleware::Next,
) -> axum::response::Response {
    let clients = is_a_clients(req.uri().path());
    if let Some(refusal) = crate::connections::turned_away(&req) {
        return refusal;
    }
    if let Some(reserved) = req.extensions().get::<crate::connections::Reserved>() {
        if internal::peer_only(&node, req.headers()).is_ok()
            || operator(&node, req.headers()).is_ok()
        {
            reserved.proven();
        }
    }
    let Some(limit) = node.inflight.as_ref().filter(|_| clients) else {
        return next.run(req).await;
    };
    let Ok(_permit) = Arc::clone(limit).try_acquire_owned() else {
        crate::metrics::request_shed();
        return ApiError::unavailable_now(
            "this node is serving as many requests as it takes; retry shortly",
        )
        .into_response();
    };
    next.run(req).await
}

/// Whether `path` is a client's: not the cluster's own, the operator's, health or attestation.
fn is_a_clients(path: &str) -> bool {
    !(path.starts_with("/internal")
        || path.starts_with("/ops")
        || path == "/health"
        || path == "/attestation")
}

/// A new id people type as an argument (accounts, apps, organizations, teams,
/// upgrade runs, API keys): `N` random bytes in base64url that never start
/// with `-`, which a command line (meroctl) would read as a flag.
fn typed_id<const N: usize>() -> String {
    loop {
        let id = b64url(&random::<N>());
        if !id.starts_with('-') {
            return id;
        }
    }
}

#[cfg(test)]
mod tests {
    use calimero_sealed::SealedSession;

    use super::{
        admit_pending, api_key_shaped, site_admits, typed_id, AppOrigin, Ceremonies, Pending,
        SystemState, UnknownApiKeys, MAX_ACCOUNT_CHALLENGES, MAX_CEREMONIES_PER_SESSION,
        MAX_CHALLENGES_PER_ACCOUNT, MAX_PENDING_CHALLENGES, MAX_UNKNOWN_API_KEYS,
    };

    #[test]
    fn any_limit_that_is_not_one_to_the_most_is_bad_limit() {
        for bad in ["abc", "-1", "0", "101", "1.5", ""] {
            let uri: axum::http::Uri = format!("/x?limit={bad}").parse().unwrap();
            let q = axum::extract::Query::<super::PageQuery>::try_from_uri(&uri)
                .unwrap_or_else(|e| panic!("limit={bad:?} is refused as {e}, not BAD_LIMIT"));
            assert_eq!(q.limit().unwrap_err().code, "BAD_LIMIT", "limit={bad:?}");
        }
        let uri: axum::http::Uri = "/x?limit=100".parse().unwrap();
        let q = axum::extract::Query::<super::PageQuery>::try_from_uri(&uri).unwrap();
        assert_eq!(q.limit().unwrap(), 100);
    }

    /// A site's passkey answers on its own frontend alone; one made elsewhere (the cluster's, or
    /// A site's passkey answers on its own site alone; the cluster's anywhere but a registered
    /// origin, whose rp-id is its own.
    #[test]
    fn a_sites_passkey_answers_on_its_own_site_alone() {
        let at = |site: &str, rp_id: Option<&str>| AppOrigin {
            package: "p".into(),
            origin: "https://a.example.com".into(),
            rp_id: rp_id.map(Into::into),
            registration: "r".into(),
            site: site.into(),
            earlier_sites: Vec::new(),
        };
        let mine = at("deployment:d:1:p:s", None);
        assert!(site_admits(Some("deployment:d:1:p:s"), Some(&mine)));
        for elsewhere in [None, Some(at("deployment:d:2:p:s", None))] {
            assert!(!site_admits(Some("deployment:d:1:p:s"), elsewhere.as_ref()));
        }
        assert!(site_admits(None, None));
        assert!(site_admits(None, Some(&mine)));
        assert!(!site_admits(
            None,
            Some(&at("origin:r:https://a.example.com", Some("a.example.com")))
        ));
    }

    /// A passkey made on a package's host before a handover answers on the same host after it:
    /// the site it was made for is one the package had under a key that handed it on.
    #[test]
    fn a_passkey_made_before_a_handover_answers_on_the_same_site() {
        let key = |n: u8| {
            let k = ed25519_dalek::SigningKey::from_bytes(&[n; 32]);
            calimero_bundle::derive_signer_id_did_key(&k.verifying_key().to_bytes())
        };
        let mut s = SystemState::default();
        let record = serde_json::from_value(serde_json::json!({
            "name": "p", "signerId": key(2), "owner": "a", "versions": {},
            "previousSigners": [key(1)], "handovers": 1 }))
        .unwrap();
        let _prev = s.packages.records.insert("p".into(), record);
        let site = crate::app_host::Site {
            package: "p".into(),
            deployment: None,
        };
        let before = format!("package:p:{}", key(1));
        let now = AppOrigin {
            package: "p".into(),
            origin: "https://p.example.com".into(),
            rp_id: None,
            registration: String::new(),
            site: s.served_site(&site).unwrap(),
            earlier_sites: s.served_sites_before(&site),
        };
        assert!(site_admits(Some(&before), Some(&now)));
        assert!(site_admits(
            Some(&format!("package:p:{}", key(2))),
            Some(&now)
        ));
        assert!(!site_admits(
            Some(&format!("package:p:{}", key(3))),
            Some(&now)
        ));
        assert!(!site_admits(
            Some(&format!("package:q:{}", key(1))),
            Some(&now)
        ));
    }

    /// A served site is named by what a unit reusing its name cannot reproduce: the package's
    /// publisher, and a deployment's creation and the package it serves.
    #[test]
    fn a_served_site_is_not_the_site_of_a_unit_reusing_its_name() {
        let mut s = SystemState::default();
        let package = |s: &mut SystemState, name: &str, signer: &str| {
            let record = serde_json::from_value(serde_json::json!({
                "name": name, "signerId": signer, "owner": "a", "versions": {} }))
            .unwrap();
            let _prev = s.packages.records.insert(name.into(), record);
        };
        package(&mut s, "p", "did:key:one");
        package(&mut s, "q", "did:key:one");
        let deployment = |created: u64| {
            serde_json::from_value(serde_json::json!({ "id": "d", "name": "d",
                "owner": { "account": "a" }, "apps": {}, "createdBy": "a",
                "createdAt": created }))
            .unwrap()
        };
        let _prev = s.deployments.records.insert("d".into(), deployment(1));
        let site = |s: &SystemState, package: &str, deployment: Option<&str>| {
            s.served_site(&crate::app_host::Site {
                package: package.into(),
                deployment: deployment.map(Into::into),
            })
            .unwrap()
        };
        let own = site(&s, "p", None);
        let deployed = site(&s, "p", Some("d"));
        assert_ne!(own, deployed);
        assert_ne!(deployed, site(&s, "q", Some("d")), "another package");
        package(&mut s, "p", "did:key:two");
        assert_ne!(
            own,
            site(&s, "p", None),
            "the name freed and taken by another publisher"
        );
        package(&mut s, "p", "did:key:one");
        let _prev = s.deployments.records.insert("d".into(), deployment(2));
        assert_ne!(
            deployed,
            site(&s, "p", Some("d")),
            "the deployment made anew"
        );
    }

    /// Every key the node makes passes the shape check that refuses a token
    /// before its system read; nothing else of the `cal_` prefix does.
    #[test]
    fn every_made_api_key_is_shaped_and_junk_is_not() {
        for _ in 0..1000 {
            let (key, _hash) = calimero_identity::new_api_key();
            assert!(api_key_shaped(&key), "{key}");
        }
        let made = calimero_identity::new_api_key().0;
        for junk in [
            "cal_",
            "cal_short",
            &made[..made.len() - 1],
            &format!("{made}A"),
            &format!("cal_{}", "!".repeat(43)),
            &format!("cax_{}", &made[4..]),
        ] {
            assert!(!api_key_shaped(junk), "{junk}");
        }
    }

    /// The missing-key memory holds what it was given and stops growing at
    /// its bound rather than evicting a fresh entry.
    #[test]
    fn unknown_api_keys_are_bounded() {
        let keys = UnknownApiKeys::default();
        assert!(!keys.holds("h0"));
        for i in 0..MAX_UNKNOWN_API_KEYS + 10 {
            keys.add(format!("h{i}"));
        }
        assert!(keys.holds("h0"));
        assert!(!keys.holds(&format!("h{MAX_UNKNOWN_API_KEYS}")));
    }

    fn sign_up(expires: u64) -> Pending {
        Pending::Register {
            challenge: [0; 32],
            name: String::new(),
            expires,
        }
    }

    fn step_up(account: &str, expires: u64) -> Pending {
        Pending::Confirm {
            challenge: [0; 32],
            app: "app".to_owned(),
            method: "m".to_owned(),
            args: Vec::new(),
            nonce: String::new(),
            account: account.to_owned(),
            expires,
            carry: None,
        }
    }

    /// The sealed session numbered `n`.
    fn session(n: u64) -> Option<SealedSession> {
        let mut id = [0; 16];
        id[..8].copy_from_slice(&n.to_be_bytes());
        Some(SealedSession(id))
    }

    /// Hold `p`, begun in `from`, under the id it answers.
    fn put(
        c: &mut Ceremonies,
        p: Pending,
        from: Option<SealedSession>,
        now: u64,
    ) -> Result<String, u16> {
        admit_pending(c, &p, from, now).map_err(|e| e.status)?;
        let id = format!("1.{}", c.next);
        c.insert(id.clone(), p, from);
        Ok(id)
    }

    fn anonymous(c: &Ceremonies) -> usize {
        let held = c
            .held
            .values()
            .filter(|h| h.pending.account().is_none())
            .count();
        assert_eq!(held, c.anonymous, "the anonymous count is the store's");
        held
    }

    fn contains(c: &Ceremonies, id: &str) -> bool {
        c.get(id).is_some()
    }

    /// Anonymous ceremonies have their own pool: filling it never blocks an
    /// account's step-up or passkey add, and expired ones free it.
    #[test]
    fn a_full_anonymous_pool_does_not_block_an_accounts_step_up() {
        let mut c = Ceremonies::default();
        for n in 0..MAX_PENDING_CHALLENGES as u64 {
            assert!(put(&mut c, sign_up(100), session(n), 0).is_ok());
        }
        assert!(put(&mut c, step_up("alice", 100), None, 0).is_ok());
        // Expired ones free the pool.
        assert!(put(&mut c, sign_up(200), session(0), 100).is_ok());
        assert_eq!(anonymous(&c), 1);
    }

    /// One session's begins past its share displace its own oldest, never
    /// another session's ceremony.
    #[test]
    fn one_session_only_displaces_its_own_ceremonies() {
        let mut c = Ceremonies::default();
        let alice = put(&mut c, sign_up(100), session(1), 0).unwrap();
        let flood: Vec<String> = (0..MAX_PENDING_CHALLENGES)
            .map(|_| put(&mut c, sign_up(100), session(2), 0).unwrap())
            .collect();
        assert!(contains(&c, &alice), "alice's sign-in is still open");
        assert_eq!(anonymous(&c), 1 + MAX_CEREMONIES_PER_SESSION);
        // The flood keeps its newest.
        let kept = &flood[flood.len() - MAX_CEREMONIES_PER_SESSION..];
        assert!(kept.iter().all(|id| contains(&c, id)));
        assert!(!contains(&c, &flood[0]));
    }

    /// A flood spread over many sessions fills the pool, and then each new
    /// begin displaces the oldest of the session holding the most, oldest
    /// first among equals: a ceremony begun after the flood filled the pool
    /// outlives the flood's next `MAX_PENDING_CHALLENGES - 1` begins.
    #[test]
    fn a_full_pool_displaces_the_biggest_holder_then_the_oldest() {
        let mut c = Ceremonies::default();
        // Two ceremonies per flooding session fill the pool.
        let per = 2;
        let sessions = (MAX_PENDING_CHALLENGES / per) as u64;
        for n in 0..sessions {
            for _ in 0..per {
                assert!(put(&mut c, sign_up(100), session(100 + n), 0).is_ok());
            }
        }
        assert_eq!(anonymous(&c), MAX_PENDING_CHALLENGES);
        // Alice holds one: a flooding session holding two loses its oldest.
        let alice = put(&mut c, sign_up(100), session(1), 0).unwrap();
        assert_eq!(anonymous(&c), MAX_PENDING_CHALLENGES);
        assert!(contains(&c, &alice));
        // Then a fresh session per begin, as the handshake limit allows:
        // the oldest ceremonies go first, never alice's while older ones remain.
        for n in 0..MAX_PENDING_CHALLENGES as u64 - 1 {
            assert!(put(&mut c, sign_up(100), session(1_000_000 + n), 0).is_ok());
            assert!(contains(&c, &alice), "after {n} more begins");
        }
        assert_eq!(anonymous(&c), MAX_PENDING_CHALLENGES);
        // Now the oldest, hers goes next.
        assert!(put(&mut c, sign_up(100), session(2_000_000), 0).is_ok());
        assert!(!contains(&c, &alice));
    }

    fn held_by(c: &Ceremonies, account: &str) -> usize {
        c.held
            .values()
            .filter(|h| h.pending.account() == Some(account))
            .count()
    }

    /// One account holds at most its share: past it, its next step-up
    /// displaces its own oldest, never another account's.
    #[test]
    fn one_account_cannot_hold_more_than_its_share() {
        let mut c = Ceremonies::default();
        let alice = put(&mut c, step_up("alice", 100), None, 0).unwrap();
        let own: Vec<String> = (0..MAX_CHALLENGES_PER_ACCOUNT * 4)
            .map(|_| put(&mut c, step_up("mallory", 100), None, 0).unwrap())
            .collect();
        assert_eq!(held_by(&c, "mallory"), MAX_CHALLENGES_PER_ACCOUNT);
        assert!(contains(&c, &alice), "alice's step-up is still open");
        assert!(contains(&c, &own[own.len() - 1]));
        assert!(!contains(&c, &own[0]));
        assert!(put(&mut c, sign_up(100), session(1), 0).is_ok());
    }

    /// Many accounts that fill the accounts' pool never lock another account
    /// out: its step-up displaces the oldest of the account holding the most.
    #[test]
    fn a_full_accounts_pool_still_admits_a_new_accounts_step_up() {
        let mut c = Ceremonies::default();
        let accounts = MAX_ACCOUNT_CHALLENGES / MAX_CHALLENGES_PER_ACCOUNT;
        let mut first = None;
        for n in 0..accounts {
            for _ in 0..MAX_CHALLENGES_PER_ACCOUNT {
                let id = put(&mut c, step_up(&format!("a{n}"), 100), None, 0).unwrap();
                first.get_or_insert(id);
            }
        }
        assert_eq!(c.held.len(), MAX_ACCOUNT_CHALLENGES);
        let alice = put(&mut c, step_up("alice", 100), None, 0).unwrap();
        assert_eq!(c.held.len(), MAX_ACCOUNT_CHALLENGES);
        assert!(
            !contains(&c, &first.unwrap()),
            "the oldest of a biggest holder went"
        );
        assert_eq!(held_by(&c, "a0"), MAX_CHALLENGES_PER_ACCOUNT - 1);
        // Fresh accounts keep being admitted, and alice's outlives the
        // oldest held by the accounts that hold more.
        for n in 0..accounts as u64 {
            assert!(put(&mut c, step_up(&format!("b{n}"), 100), None, 0).is_ok());
            assert!(contains(&c, &alice), "after {n} more step-ups");
        }
    }

    /// An id people type never starts with `-`, which `meroctl` would read as a flag, and an
    /// operator secret may be granted to it.
    #[test]
    fn a_typed_id_never_starts_with_a_dash() {
        for _ in 0..10_000 {
            let id = typed_id::<16>();
            assert!(!id.starts_with('-'), "{id}");
            assert_eq!(id.len(), crate::system::TYPED_ID_CHARS);
            assert!(crate::system::Grantee::Org(id).is_well_formed());
        }
    }

    /// The warning for a Raft message without an addressee is given once, then
    /// not again within `NO_TARGET_WARN_EVERY`, however many arrive at once.
    #[test]
    fn the_no_target_warning_is_given_at_most_once_a_minute() {
        let due: usize = std::thread::scope(|s| {
            let threads: Vec<_> = (0..16)
                .map(|_| {
                    s.spawn(|| {
                        (0..1_000)
                            .filter(|_| super::no_target_warning_due())
                            .count()
                    })
                })
                .collect();
            threads.into_iter().map(|t| t.join().unwrap_or(0)).sum()
        });
        assert_eq!(due, 1);
    }
}
