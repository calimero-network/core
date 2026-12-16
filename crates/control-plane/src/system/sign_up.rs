//! System commands for the sign-up policy and sign-up invites.
//!
//! [`authorize`] judges the proof each carries and [`apply`] applies it;
//! `system.rs` sends a command here by its [`super::Area`]. Each arm of either
//! is one call to a function of its own, in the order of the arms, and each
//! refusal of this area's own rules is a named [`Rejection`] below.
//!
//! This area owns its tables ([`SignUps`]): the cluster's sign-up invites and the accounts
//! made through each deployment. The sign-up policy itself is a field of the governance, and
//! a deployment's sign-up setting a field of its record, which other areas read too.
//!
//! Design: [Areas own their tables](https://github.com/calimero-network/core/blob/master/docs/design/control-plane-code.md#3-areas-own-their-tables)

#[allow(
    clippy::wildcard_imports,
    reason = "the arms moved here from `system.rs` read its items"
)]
use super::*;

/// The sign-up area's tables. [`SystemState`] holds them flattened (`sign_up`), so the state's
/// rows and its JSON are what they were when the invites were its own field: they keep their
/// row name (`sign_up_invites`).
#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignUps {
    /// Cluster sign-up invites (`CreateSignUpInvite`), by the token's Ed25519
    /// public key ([`crate::proof::invite_key`]): what lets someone create an
    /// account where sign-up is `invite` or `closed`. Stored as the state's `sign_up_invites`
    /// field was, and left out when empty, so state from before reads and writes as it did.
    #[serde(
        rename = "signUpInvites",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub invites: TrackedMap<String, SignUpInvite>,
    /// The accounts made through each deployment (`CreateAccount` naming it), by deployment
    /// id: what its sign-up setting's allowance and total are judged against. Left out when
    /// empty, so state from before reads and writes as it did.
    #[serde(
        rename = "deploymentSignUps",
        default,
        skip_serializing_if = "rows::skip::empty_map"
    )]
    pub deployments: TrackedMap<String, DeploymentSignUps>,
}

impl SignUps {
    /// Read `store`: the invites as it holds them ([`SystemState::attach`]).
    pub(super) fn attach(&mut self, store: &rows::Store) {
        self.invites = TrackedMap::load(store, "sign_up_invites");
        self.deployments = TrackedMap::load(store, "deployment_sign_ups");
    }

    /// Hand the invites' changed keys to `store` ([`SystemState::flush`]).
    pub(super) fn flush(&mut self, store: &mut rows::Store) {
        self.invites.flush("sign_up_invites", store);
        self.deployments.flush("deployment_sign_ups", store);
    }

    /// Every invite's row, into `out` ([`SystemState::to_rows`]).
    pub(super) fn write(&self, out: &mut rows::Store) {
        self.invites.write_all("sign_up_invites", out);
        self.deployments.write_all("deployment_sign_ups", out);
    }
}

/// What a sign-up invite's creation or withdrawal answers (`#InviteKey`): its key.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InviteKeyAnswer {
    pub invite_key: String,
}

// This area's refusals. Each is `400 REJECTED`, the kind the bare message it
// names was answered with; the message is what a client reads.

/// A sign-up invite whose issuer is not the actor.
const INVITE_NAMES_ISSUER: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a sign-up invite names who issued it",
);
/// An invite key that is not 32 bytes of hex.
const BAD_INVITE_KEY: Rejection =
    Rejection::new(RejectionKind::Rejected, "an invite key is 32 bytes, hex");
/// A sign-up invite outside 1 to [`MAX_SIGN_UP_INVITE_USES`] uses.
const BAD_INVITE_USES: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a sign-up invite creates 1 to 10000 accounts",
);
/// A sign-up invite that expires no later than it is made.
const INVITE_EXPIRES_BEFORE_MADE: Rejection = Rejection::new(
    RejectionKind::Rejected,
    "a sign-up invite expires after it is made",
);
/// A revocation of a sign-up invite the cluster does not keep.
const NO_SUCH_SIGN_UP_INVITE: Rejection =
    Rejection::new(RejectionKind::Rejected, "no such sign-up invite");

/// Judge the proof a command of this area carries ([`super::authorize`]).
pub(super) fn authorize(proofs: &Proofs<'_>, cmd: &SystemCmd) -> Result<Option<String>, Rejection> {
    match cmd {
        SystemCmd::SetSignUp {
            policy,
            actor,
            proof,
            consent,
        } => sign_up_consent(
            proofs,
            actor,
            proof.as_ref(),
            consent.as_ref(),
            "__sign_up",
            &json!({ "policy": policy }),
        ),
        SystemCmd::CreateSignUpInvite {
            invite_key,
            invite,
            actor,
            proof,
            consent,
        } => sign_up_consent(
            proofs,
            actor,
            proof.as_ref(),
            consent.as_ref(),
            "__create_sign_up_invite",
            &sign_up_invite_args(invite_key, invite),
        ),
        SystemCmd::RevokeSignUpInvite {
            invite_key,
            actor,
            proof,
            consent,
        } => sign_up_consent(
            proofs,
            actor,
            proof.as_ref(),
            consent.as_ref(),
            "__revoke_sign_up_invite",
            &json!({ "inviteKey": invite_key }),
        ),
        _ => Ok(None),
    }
}

/// The proof of whoever runs the cluster's sign-up (`Proofs::sign_up_proof`:
/// the operator's signature, or the owner's passkey), stating `method` on the
/// cluster with exactly the arguments `stated`.
fn sign_up_consent(
    proofs: &Proofs<'_>,
    actor: &str,
    proof: Option<&Value>,
    consent: Option<&Value>,
    method: &str,
    stated: &Value,
) -> Result<Option<String>, Rejection> {
    let (statement, used) = proofs.sign_up_proof(actor, proof, consent)?;
    proofs.states(&statement, "cluster", method, &|args| args == stated)?;
    Ok(Some(used))
}

/// Apply a command of this area by its own rules, its proof already
/// judged ([`SystemMachine::run_authorized`]).
pub(super) fn apply(m: &mut super::Apply<'_>, cmd: SystemCmd) -> Result<Value, Rejection> {
    let state = &mut *m.state;
    match cmd {
        SystemCmd::SetSignUp { policy, actor, .. } => set_sign_up(state, policy, &actor),
        SystemCmd::CreateSignUpInvite {
            invite_key,
            invite,
            actor,
            ..
        } => create_sign_up_invite(state, invite_key, invite, &actor),
        SystemCmd::RevokeSignUpInvite {
            invite_key, actor, ..
        } => revoke_sign_up_invite(state, invite_key, &actor),
        // SAFETY: `SystemCmd::area` sends a command only to the module of
        // its area, and this match has an arm for each command of it.
        _ => unreachable!("a command of another area reached sign_up::apply"),
    }
}

/// Set the cluster's sign-up policy: whoever runs its sign-up.
fn set_sign_up(state: &mut SystemState, policy: SignUp, actor: &str) -> Result<Value, Rejection> {
    state.runs_sign_up(actor)?;
    let governance = state.governance.as_mut().ok_or(NO_GOVERNANCE)?;
    governance.sign_up = policy;
    Ok(json!({ "governance": governance }))
}

/// Create a sign-up invite: whoever runs the cluster's sign-up, under a new
/// key, within the cluster's bound and an invite's uses and life.
fn create_sign_up_invite(
    state: &mut SystemState,
    invite_key: String,
    invite: SignUpInvite,
    actor: &str,
) -> Result<Value, Rejection> {
    state.runs_sign_up(actor)?;
    if invite.created_by != actor {
        return Err(INVITE_NAMES_ISSUER);
    }
    hex32(&invite_key).ok_or(BAD_INVITE_KEY)?;
    if state.orgs.invites.contains_key(&invite_key)
        || state.sign_up.invites.contains_key(&invite_key)
    {
        return Err(INVITE_EXISTS);
    }
    if state.sign_up.invites.len() >= MAX_SIGN_UP_INVITES {
        return Err(Rejection::quota("sign-up invites"));
    }
    if invite.uses_left == 0 || invite.uses_left > MAX_SIGN_UP_INVITE_USES {
        return Err(BAD_INVITE_USES);
    }
    if invite.expires_at <= invite.created_at {
        return Err(INVITE_EXPIRES_BEFORE_MADE);
    }
    let _prev = state.sign_up.invites.insert(invite_key.clone(), invite);
    Ok(json!(InviteKeyAnswer { invite_key }))
}

/// Revoke a sign-up invite: whoever runs the cluster's sign-up.
fn revoke_sign_up_invite(
    state: &mut SystemState,
    invite_key: String,
    actor: &str,
) -> Result<Value, Rejection> {
    state.runs_sign_up(actor)?;
    let _gone = state
        .sign_up
        .invites
        .remove(&invite_key)
        .ok_or(NO_SUCH_SIGN_UP_INVITE)?;
    Ok(json!(InviteKeyAnswer { invite_key }))
}

/// A sign-up through a deployment whose policy is `none`.
const DEPLOYMENT_TAKES_NONE: &str = "this deployment takes no new accounts";
/// A sign-up through a deployment that never set its sign-up, under the `deployments` policy.
const DEPLOYMENT_NOT_OPENED: &str = "this deployment has not opened sign-up";
/// A sign-up through a deployment the cluster does not have.
const NO_SUCH_SIGN_UP_DEPLOYMENT: &str = "no such deployment";
/// A sign-up naming a deployment that does not offer the app its passkey is made for
/// ([`SystemState::deployment_offered_to`]).
pub const DEPLOYMENT_NOT_OFFERED: &str =
    "this deployment does not offer the app this sign-up comes from";
/// A sign-up through a deployment that is `gated`, without an admission.
pub const ADMISSION_REQUIRED: Rejection = Rejection::new(
    RejectionKind::AdmissionRequired,
    "this deployment admits new accounts through its gate first",
);
/// How far, in minutes, a sign-up's time may be behind the minute its deployment's allowance
/// is counted in and still count in it: the skew between attested nodes' clocks that core
/// takes elsewhere ([`crate::proof::HOLDER_PROOF_SKEW_SECS`]). A sign-up further behind is
/// counted in a window of its own minute, so a node whose clock ran ahead, which moved the
/// window into the future, never holds the others' sign-ups to it.
const SIGN_UP_WINDOW_SKEW_MINUTES: u64 = crate::proof::HOLDER_PROOF_SKEW_SECS / 60;

impl DeploymentSignUps {
    /// The minute a sign-up at `at` (Unix seconds) is counted in, and the sign-ups counted in
    /// it before this one. A later minute starts a window of its own; one at most
    /// [`SIGN_UP_WINDOW_SKEW_MINUTES`] behind the window counts in it, so its allowance
    /// never restarts on a slightly slower clock; one further behind starts its own window.
    /// No sign-up's time is trusted to hold the others back for longer than the skew.
    fn window(&self, at: u64) -> (u64, u32) {
        let minute = at / 60;
        if minute > self.minute || minute.saturating_add(SIGN_UP_WINDOW_SKEW_MINUTES) < self.minute
        {
            (minute, 0)
        } else {
            (self.minute, self.in_minute)
        }
    }
}

impl SystemState {
    /// Whether a sign-up whose first passkey is held to `site` may name `deployment`: only a
    /// deployment that offers the package that site serves ([`Self::deployment_offers_site`]),
    /// so a page cannot spend another app's sign-up allowance nor pass by its own setting. A
    /// sign-up naming no deployment, or whose passkey is the cluster's own (no site: made on
    /// the cluster's sign-in page, which names a deployment on an app's behalf only after the
    /// API checked the app's origin against it), is not judged here: what `apply` verifies is
    /// what the account records.
    ///
    /// Spec: [Sign-up through a deployment](https://calimero-network.github.io/core/protocol/governance/#sign-up-through-a-deployment)
    ///
    /// # Errors
    /// `403 SIGN_UP_REFUSED`: no such deployment, or [`DEPLOYMENT_NOT_OFFERED`].
    pub fn deployment_offered_to(
        &self,
        deployment: Option<&str>,
        site: Option<&str>,
    ) -> Result<(), Rejection> {
        let (Some(id), Some(site)) = (deployment, site) else {
            return Ok(());
        };
        if !self.deployments.records.contains_key(id) {
            return Err(Rejection::sign_up(NO_SUCH_SIGN_UP_DEPLOYMENT));
        }
        if self.deployment_offers_site(id, site) {
            Ok(())
        } else {
            Err(Rejection::sign_up(DEPLOYMENT_NOT_OFFERED))
        }
    }

    /// Whether a sign-up through `deployment` at `at` (Unix seconds, the sign-up's own time),
    /// let in by the cluster's policy as `admission`, is admitted by that deployment's sign-up
    /// setting ([`DeploymentSignUp`]): its policy, its allowance in the minute of `at`
    /// (counted as `DeploymentSignUps::window` says) and its total. An invite admits on its
    /// own: the deployment's setting does not judge an invited sign-up, nor count it. A deployment
    /// that never set one takes no sign-ups under the `deployments` policy and leaves them to
    /// the cluster's policy under any other. A sign-up that names none is the cluster
    /// policy's alone ([`Self::admits_key`]).
    ///
    /// # Errors
    /// `403 SIGN_UP_REFUSED` for an unknown deployment, one that takes none or (under
    /// `deployments`) never set its sign-up, `403 ADMISSION_REQUIRED` for a gated one, `429
    /// QUOTA_EXCEEDED` past its allowance or its total.
    pub fn admits_through(
        &self,
        deployment: Option<&str>,
        admission: Admission,
        at: u64,
    ) -> Result<(), Rejection> {
        let Some(id) = deployment else {
            return Ok(());
        };
        let d = self
            .deployments
            .records
            .get(id)
            .ok_or_else(|| Rejection::sign_up(NO_SUCH_SIGN_UP_DEPLOYMENT))?;
        if admission != Admission::Open {
            return Ok(());
        }
        let Some(setting) = &d.sign_up else {
            return match self.governance().sign_up {
                SignUp::Deployments => Err(Rejection::sign_up(DEPLOYMENT_NOT_OPENED)),
                SignUp::Open | SignUp::Invite | SignUp::Closed => Ok(()),
            };
        };
        match setting.policy {
            DeploymentSignUpPolicy::Open => {}
            // Admissions from a gate the deployment trusts are judged here once they ship
            // (an admission bound to the new passkey's key, its nonce spent at apply); until
            // then a gated deployment admits no one.
            DeploymentSignUpPolicy::Gated => return Err(ADMISSION_REQUIRED),
            DeploymentSignUpPolicy::None => return Err(Rejection::sign_up(DEPLOYMENT_TAKES_NONE)),
        }
        let made = self
            .sign_up
            .deployments
            .get(id)
            .cloned()
            .unwrap_or_default();
        if made.total >= setting.total {
            return Err(Rejection::quota("sign-ups through this deployment"));
        }
        if made.window(at).1 >= self.sign_ups_a_minute(setting) {
            return Err(Rejection::quota(
                "sign-ups through this deployment this minute",
            ));
        }
        Ok(())
    }

    /// The sign-ups through a deployment the log admits in one minute: its allowance on
    /// each replica node.
    fn sign_ups_a_minute(&self, setting: &DeploymentSignUp) -> u32 {
        let removed = &self.fleet.removed_nodes;
        let nodes = self
            .replica_nodes()
            .filter(|n| !removed.contains(&n.id))
            .count()
            .max(1);
        setting
            .per_minute
            .saturating_mul(u32::try_from(nodes).unwrap_or(u32::MAX))
    }

    /// Count an account made through `deployment` at `at`, once [`Self::admits_through`]
    /// admitted it, in the minute [`DeploymentSignUps::window`] puts it in. An invited
    /// sign-up (`admission` other than open) is not the deployment's to count.
    pub(super) fn count_sign_up(
        &mut self,
        deployment: Option<&str>,
        admission: Admission,
        at: u64,
    ) {
        let Some(id) = deployment else {
            return;
        };
        if admission != Admission::Open {
            return;
        }
        let mut made = self
            .sign_up
            .deployments
            .get(id)
            .cloned()
            .unwrap_or_default();
        made.total = made.total.saturating_add(1);
        let (minute, before) = made.window(at);
        made.minute = minute;
        made.in_minute = before.saturating_add(1);
        let _prev = self.sign_up.deployments.insert(id.to_owned(), made);
    }
}
