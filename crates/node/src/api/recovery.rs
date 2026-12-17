//! The API's routes for account and organization recovery.

#[allow(
    clippy::wildcard_imports,
    reason = "the handlers moved here from `api.rs` read its items"
)]
use super::*;

/// Create (or replace) the account's recovery code: approved with a passkey
/// over the code's public key (412 first), as an API key is over its hash.
/// The first request makes the code and keeps it with the challenge; the
/// retry logs only its public key and answers the code, once. The
/// account holder's, on the cluster's own origin: never a package-bound
/// session or an API key.
async fn recovery_create(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let code = calimero_identity::new_recovery_code();
    let key =
        recovery_key_of(&code).ok_or_else(|| ApiError::internal("a malformed recovery code"))?;
    let c = consent_minted(
        &node,
        &p,
        &format!("account:{account}"),
        "__set_recovery",
        &json!({ "recoveryKey": key }),
        Some(json!(code)),
        body.and_then(|Json(b)| b.confirm),
    )
    .await?;
    // The retry logs the code the approval names, made by the first request.
    let code = c
        .carry
        .as_ref()
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| ApiError::bad_request("WRONG_CHALLENGE", "not a recovery approval"))?;
    let recovery_key = recovery_key_of(&code)
        .filter(|k| c.args == json!({ "recoveryKey": k }))
        .ok_or_else(|| {
            ApiError::bad_request("WRONG_CHALLENGE", "the approval was for a different call")
        })?;
    let out = node
        .sys_write(&SystemCmd::SetAccountRecoveryKey {
            account,
            recovery_key,
            consent: c.consent,
            at: recovery_now(&node),
        })
        .await?;
    // A replacement that waits: the code works once the change finishes.
    let pending = super::auth::ChangeStarted::from_answer(&out).pending;
    Ok(Json(json!(RecoveryCode { code, pending })))
}

/// Remove the account's recovery code, approved with a passkey (412 first); where
/// `ChangeWaits` is active it waits, and the answer names the change.
async fn recovery_remove(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult<Json<super::auth::ChangeStarted>> {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    let consent = consent(
        &node,
        &p,
        &format!("account:{account}"),
        "__remove_recovery",
        &json!({}),
        body.and_then(|Json(b)| b.confirm),
    )
    .await?;
    let out = node
        .sys_write(&SystemCmd::RemoveAccountRecoveryKey {
            account,
            consent,
            at: recovery_now(&node),
        })
        .await?;
    Ok(Json(super::auth::ChangeStarted::from_answer(&out)))
}

/// A recovery code's public key, from the code as typed; `None` for what
/// cannot be a code.
fn recovery_key_of(code: &str) -> Option<String> {
    calimero_identity::normalize_recovery_code(code).map(|c| crate::proof::recovery_key(&c))
}

fn wrong_recovery_code() -> ApiError {
    ApiError::unauthenticated(crate::system::UNKNOWN_RECOVERY_CODE)
}

fn recovery_pending(node: &Node, account: &str) -> Option<crate::types::PendingAccountRecovery> {
    node.sys(|s| s.recovery.pending.get(account).cloned())
}

fn account_recovery_pending() -> ApiError {
    crate::node::rejected(crate::system::ACCOUNT_RECOVERY_PENDING)
}

fn no_account_recovery() -> ApiError {
    ApiError::not_found(crate::system::NO_ACCOUNT_RECOVERY_PENDING)
}

pub(super) fn recovery_not_ready(ready_at: u64) -> ApiError {
    crate::node::rejected(crate::system::RECOVERY_NOT_READY)
        .with_details(json!({ "readyAt": ready_at }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoveryBegin {
    code: String,
}

/// Begin a recovery: the code names the account (no account id needed), and
/// the answer is a passkey registration for it. Signed out; a wrong or spent
/// code is `401`, and an account with a recovery under way `409`, both
/// before a challenge is made.
async fn account_recovery_begin(
    State(node): State<Arc<Node>>,
    Json(body): Json<RecoveryBegin>,
) -> ApiResult {
    let key = recovery_key_of(&body.code).ok_or_else(wrong_recovery_code)?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let account = node
        .sys(|s| s.recovery.codes.get(&key).cloned())
        .ok_or_else(wrong_recovery_code)?;
    if !serves(&node, &account) {
        return Err(wrong_node());
    }
    if recovery_pending(&node, &account).is_some() {
        return Err(account_recovery_pending());
    }
    let challenge = random::<32>();
    let id = put_pending(
        &node,
        Pending::RecoverStart {
            challenge,
            account: account.clone(),
            recovery_key: key,
            expires: now_secs() + CHALLENGE_TTL,
        },
        None,
    )?;
    let (name, exclude): (String, Vec<Value>) = node.sys(|s| {
        s.accounts
            .records
            .get(&account)
            .map_or_else(Default::default, |a| {
                (
                    a.name.clone(),
                    a.passkeys
                        .iter()
                        .map(|c| json!({ "type": "public-key", "id": c.id }))
                        .collect(),
                )
            })
    });
    let shown = passkeys::passkey_user_name(
        &name,
        &node.config.cluster,
        &passkeys::cluster_tag(&node),
        None,
    );
    Ok(Json(json!(super::auth::PasskeyChallenge {
        challenge_id: id,
        options: json!({
            "challenge": b64url(&challenge),
            "rp": { "id": node.config.rp_id, "name": "Calimero" },
            "user": { "id": b64url(&random::<16>()), "name": shown, "displayName": shown },
            "pubKeyCredParams": [ { "type": "public-key", "alg": -7 }, { "type": "public-key", "alg": -8 } ],
            "excludeCredentials": exclude,
            "timeout": 60000,
            "attestation": "none",
            "authenticatorSelection": { "residentKey": "required", "userVerification": "required" },
        }),
    })))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoveryStart {
    challenge_id: String,
    code: String,
    registration: Registration,
}

/// Start a recovery: the challenge is spent first, so a wrong code ends the
/// ceremony (begin again), as a failed passkey assertion does. The code must
/// be the one begin named (its public key, compared in constant time); the
/// new passkey must be registered on the cluster's own origins, never an
/// app's frontend, with the user verified. This node signs the start with
/// the code's key; the log spends the code and keeps the new passkey as
/// pending. No passkey is added and no session opens: the answer is the
/// pending recovery (`accountId`, `credentialId`, `startedAt`, `readyAt`).
async fn account_recovery_start(
    State(node): State<Arc<Node>>,
    Json(body): Json<RecoveryStart>,
) -> ApiResult {
    let Pending::RecoverStart {
        challenge,
        account,
        recovery_key,
        ..
    } = take_pending(&node, &body.challenge_id).await?
    else {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not a recovery challenge",
        ));
    };
    let code = calimero_identity::normalize_recovery_code(&body.code)
        .filter(|c| {
            ct_eq(
                crate::proof::recovery_key(c).as_bytes(),
                recovery_key.as_bytes(),
            )
        })
        .ok_or_else(wrong_recovery_code)?;
    let cred = verify_registration(
        &RelyingParty {
            require_uv: true,
            ..rp(&node)
        },
        &challenge,
        &body.registration,
    )
    .map_err(|e| ApiError::bad_request("BAD_REGISTRATION", &e.to_string()))?;
    let at = command_time(&node);
    node.sys_write(&SystemCmd::StartAccountRecovery {
        signature: crate::proof::sign_recover(&code, &account, &cred, at),
        recovery_key,
        account,
        credential: cred,
        at,
    })
    .await
    .map(Json)
    .map_err(|e| {
        if e.message.contains(crate::system::UNKNOWN_RECOVERY_CODE) {
            wrong_recovery_code()
        } else {
            e
        }
    })
}

/// Cancel the recovery under way for the caller's account: a passkey the
/// account already has, approved over the passkey the recovery would add
/// (412 first). Whoever started it learns nothing; the code stays spent.
async fn account_recovery_cancel(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let pending = recovery_pending(&node, &account).ok_or_else(no_account_recovery)?;
    let credential_id = pending.credential.id;
    let consent = consent(
        &node,
        &p,
        &format!("account:{account}"),
        "__cancel_recovery",
        &json!({ "credentialId": credential_id }),
        body.and_then(|Json(b)| b.confirm),
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::CancelAccountRecovery {
            account,
            credential_id,
            consent,
            at: recovery_now(&node),
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoveryFinish {
    /// The account the start answered: lets the first request refuse early
    /// (no recovery, too early) and name the passkey to use. Without it, the
    /// passkey that signs names the recovery.
    #[serde(default)]
    account_id: Option<String>,
    /// The retry after `412 CONFIRM_REQUIRED`: the new passkey's assertion.
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Finish a recovery once its delay passed: signed out, with the passkey the
/// start registered. The first request answers `412` with a sign-in
/// challenge stating the session the finish opens (`session / __sign_in`,
/// as every sign-in's: [`NewSession`]); the retry carries that passkey's
/// assertion, and the log adds the passkey, ends every session the account
/// had and opens this one, in one entry judged at this request's time. The
/// answer is the session.
async fn account_recovery_finish(
    State(node): State<Arc<Node>>,
    sealed: Option<Extension<SealedSession>>,
    Json(body): Json<RecoveryFinish>,
) -> ApiResult<Json<SessionAnswer>> {
    let Some(confirm) = body.confirm else {
        let allow = match &body.account_id {
            Some(account) => {
                crate::node::require_caught_up(node.sys_fresh().await)?;
                let p = recovery_pending(&node, account).ok_or_else(no_account_recovery)?;
                if !serves(&node, account) {
                    return Err(wrong_node());
                }
                if command_time(&node) < p.ready_at {
                    return Err(recovery_not_ready(p.ready_at));
                }
                vec![p.credential.id]
            }
            None => Vec::new(),
        };
        let session = NewSession::new(None);
        let statement = session.sign_in_statement(&[]);
        let challenge = statement.challenge().map_err(ApiError::internal)?;
        let id = put_pending(
            &node,
            Pending::RecoverFinish {
                challenge,
                expires: now_secs() + CHALLENGE_TTL,
                statement,
                session,
                account: body.account_id,
            },
            sealed.map(|Extension(s)| s),
        )?;
        return Err(confirm_required(
            "sign in with the passkey the recovery adds",
            &id,
            &challenge,
            &node.config.rp_id,
            &allow,
        ));
    };
    let Pending::RecoverFinish {
        challenge,
        statement,
        session,
        account: named,
        ..
    } = take_pending(&node, &confirm.challenge_id).await?
    else {
        return Err(ApiError::bad_request(
            "WRONG_CHALLENGE",
            "not a recovery confirmation",
        ));
    };
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let credential_id = &confirm.assertion.credential_id;
    let (account, pending) = node
        .sys(|s| {
            s.recovery
                .pending
                .iter()
                .find(|(a, p)| {
                    p.credential.id == *credential_id && named.as_ref().is_none_or(|n| n == *a)
                })
                .map(|(a, p)| (a.clone(), p.clone()))
        })
        .ok_or_else(no_account_recovery)?;
    if !serves(&node, &account) {
        return Err(wrong_node());
    }
    let at = command_time(&node);
    if at < pending.ready_at {
        return Err(recovery_not_ready(pending.ready_at));
    }
    let _count = verify_assertion(
        &RelyingParty {
            require_uv: true,
            ..rp(&node)
        },
        &challenge,
        &pending.credential,
        &confirm.assertion,
    )
    .map_err(|e| ApiError::unauthenticated(&e.to_string()))?;
    let passkey = pending.credential.id;
    let token = session_token_for(
        &node,
        &account,
        &passkey,
        None,
        None,
        String::new(),
        &session,
    )?;
    let consent = crate::proof::Consent {
        statement,
        assertion: confirm.assertion,
        // A sign-in: its activity entry comes from its session's opening.
        at: 0,
    };
    let record = RefreshRecord {
        opened_at: at,
        ..session.record(&account, &passkey, None, None, String::new())
    };
    let _ok = node
        .sys_write(&SystemCmd::FinishAccountRecovery {
            account: account.clone(),
            at,
            refresh: RefreshGrant {
                hash: session.hash(),
                record: record.clone(),
            },
            consent: super::consent_value(&consent)?,
        })
        .await?;
    // With sessions sharded: the account's earlier sessions, in the session
    // groups, end with the recovery; the one it opened goes into its group.
    // The old sessions end before the new one is put: a session group that does not take
    // the revocation answers `503` (retried in the background), and the person signs in
    // with the passkey the recovery registered.
    let _revoked = node.revoke_sessions_everywhere(&account, at, None).await?;
    node.put_session(&session.hash(), record).await?;
    Ok(session_answer(&account, &token, &session))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoveryKeyBody {
    /// The new key (base64url Ed25519 public key); `null` removes it.
    public_key: Option<String>,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Set, rotate or remove an organization's recovery key: the owner's, with a
/// passkey assertion (412 first). A recovery under way is cancelled. Where
/// `ChangeWaits` is active, rotating or removing a key the organization holds
/// waits, and the answer names the change (`pending`).
async fn recovery_set(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<RecoveryKeyBody>,
) -> ApiResult<Json<RecoveryKeySet>> {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    if node.sys_with_org(&org, |_, o| o.and_then(|o| o.role(&actor))) != Some(OrgRole::Owner) {
        return Err(ApiError::forbidden(crate::system::OWNER_ONLY_RECOVERY));
    }
    if let Some(k) = &body.public_key {
        let _key = calimero_identity::recovery::parse_public(k).map_err(|_| {
            ApiError::bad_request(
                "BAD_RECOVERY_KEY",
                "a recovery key is a base64url Ed25519 public key",
            )
        })?;
    }
    // Only a removal is judged by the rule; a rotation asks no node anything.
    if body.public_key.is_none() && !node.sys(|s| s.may_remove_recovery(&org)) {
        return Err(crate::node::rejected(crate::system::RECOVERY_KEY_REQUIRED));
    }
    let args = json!({ "publicKey": body.public_key });
    let consent = org_consent(&node, &p, &org, "__set_recovery_key", &args, body.confirm).await?;
    let out = node
        .sys_write(&SystemCmd::SetRecoveryKey {
            org,
            public_key: body.public_key,
            at: command_time(&node),
            actor,
            consent,
        })
        .await?;
    Ok(Json(RecoveryKeySet {
        pending: out
            .get("pending")
            .and_then(|p| serde_json::from_value(p.clone()).ok()),
    }))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ChangeBody {
    change: crate::types::AccountChange,
    #[serde(default)]
    confirm: Option<ConfirmBody>,
}

/// Cancel a change of the caller's account under way: a passkey of the account other
/// than one it removes, approved over the change (412 first); judged at this request's
/// time by the passkeys' rank, `403 PASSKEY_TOO_NEW` for one added within the wait or
/// after the change started
/// ([Older passkeys outrank newer ones](https://calimero-network.github.io/core/protocol/identities/#older-passkeys-outrank-newer-ones)).
async fn change_cancel(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<ChangeBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let consent = consent(
        &node,
        &p,
        &format!("account:{account}"),
        "__cancel_change",
        &json!({ "change": body.change }),
        body.confirm,
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::CancelAccountChange {
            account,
            change: body.change,
            consent,
            at: recovery_now(&node),
        })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ChangeFinishBody {
    change: crate::types::AccountChange,
}

/// Finish a change of the caller's account once its wait passed: no passkey, since one
/// approved it when it started; `409 CHANGE_NOT_READY` with `details.readyAt` before then.
/// A passkey's removal ends the sessions it opened.
async fn change_finish(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Json(body): Json<ChangeFinishBody>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let account = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let ready_at = node.sys(|s| {
        let changes = s.accounts.changes.get(&account)?;
        match &body.change {
            crate::types::AccountChange::RemovePasskey { credential_id } => {
                changes.passkeys.get(credential_id).map(|c| c.ready_at)
            }
            crate::types::AccountChange::RecoveryCode => changes.code.as_ref().map(|c| c.ready_at),
        }
    });
    let ready_at =
        ready_at.ok_or_else(|| crate::node::rejected(crate::system::NO_CHANGE_PENDING))?;
    let at = recovery_now(&node);
    if at < ready_at {
        return Err(change_not_ready(ready_at));
    }
    let _ok = node
        .sys_write(&SystemCmd::FinishAccountChange {
            account: account.clone(),
            change: body.change.clone(),
            at,
        })
        .await?;
    if let crate::types::AccountChange::RemovePasskey { credential_id } = &body.change {
        let _revoked = node
            .revoke_sessions_everywhere(&account, at, Some(credential_id))
            .await?;
    }
    Ok(Json(json!({})))
}

pub(super) fn change_not_ready(ready_at: u64) -> ApiError {
    crate::node::rejected(crate::system::CHANGE_NOT_READY)
        .with_details(json!({ "readyAt": ready_at }))
}

/// Cancel the rotation or removal of an organization's recovery key under way: the
/// owner's, with a passkey assertion (412 first).
async fn recovery_key_change_cancel(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    if node.sys_with_org(&org, |_, o| o.and_then(|o| o.role(&actor))) != Some(OrgRole::Owner) {
        return Err(ApiError::forbidden(crate::system::OWNER_ONLY_RECOVERY));
    }
    let confirm = body.and_then(|Json(b)| b.confirm);
    let consent = org_consent(
        &node,
        &p,
        &org,
        "__cancel_recovery_key_change",
        &json!({}),
        confirm,
    )
    .await?;
    let _ok = node
        .sys_write(&SystemCmd::CancelRecoveryKeyChange {
            org,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Finish the rotation or removal of an organization's recovery key once its wait passed:
/// the owner's, from a signed-in session; `409 CHANGE_NOT_READY` before then.
async fn recovery_key_change_finish(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let (role, rotation) = node.sys_with_org(&org, |_, o| {
        (
            o.and_then(|o| o.role(&actor)),
            o.and_then(|o| o.recovery.as_ref())
                .and_then(|r| r.rotation.as_ref())
                .map(|r| r.ready_at),
        )
    });
    if role != Some(OrgRole::Owner) {
        return Err(ApiError::forbidden(crate::system::OWNER_ONLY_RECOVERY));
    }
    let ready_at =
        rotation.ok_or_else(|| crate::node::rejected(crate::system::NO_CHANGE_PENDING))?;
    let at = recovery_now(&node);
    if at < ready_at {
        return Err(change_not_ready(ready_at));
    }
    let _ok = node
        .sys_write(&SystemCmd::FinishRecoveryKeyChange { org, actor, at })
        .await?;
    Ok(Json(json!({})))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct RecoveryStartBody {
    nonce: String,
    signature: String,
}

/// Start handing an organization to the signed-in account, with the recovery
/// key's signature over the organization, this account and `nonce`, made
/// where the seed is (the seed never reaches a node). Any account may try;
/// no organization, no key and a wrong signature answer the same `403`.
async fn recovery_start(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    Json(body): Json<RecoveryStartBody>,
) -> ApiResult {
    let account = holder(&node, &headers).await?.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let key = node.sys(|s| {
        s.orgs
            .records
            .get(&org)
            .and_then(|o| o.recovery.as_ref())
            .map(|r| r.public_key.clone())
    });
    let signed = key.is_some_and(|k| {
        crate::proof::verify_recovery(&k, &org, &account, &body.nonce, &body.signature).is_ok()
    });
    if !signed {
        return Err(ApiError::new(
            403,
            "WRONG_RECOVERY_KEY",
            "the recovery is not signed with this organization's recovery key",
        ));
    }
    let v = node
        .sys_write(&SystemCmd::StartRecovery {
            org,
            account,
            nonce: body.nonce,
            signature: body.signature,
            at: command_time(&node),
        })
        .await?;
    Ok(Json(v))
}

/// Cancel the recovery under way: the owner's, with a passkey assertion.
async fn recovery_cancel(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let (role, pending) = node.sys_with_org(&org, |_, o| {
        (
            o.and_then(|o| o.role(&actor)),
            o.and_then(|o| o.recovery.as_ref())
                .and_then(|r| r.pending.as_ref())
                .map(|p| p.account.clone()),
        )
    });
    if role != Some(OrgRole::Owner) {
        return Err(ApiError::forbidden(crate::system::OWNER_ONLY_RECOVERY));
    }
    let Some(account) = pending else {
        return Err(ApiError::not_found(crate::system::NO_RECOVERY_PENDING));
    };
    let confirm = body.and_then(|Json(b)| b.confirm);
    let args = json!({ "account": account });
    let consent = org_consent(&node, &p, &org, "__cancel_recovery", &args, confirm).await?;
    let _ok = node
        .sys_write(&SystemCmd::CancelRecovery {
            org,
            account,
            actor,
            consent,
        })
        .await?;
    Ok(Json(json!({})))
}

/// Finish a recovery once its delay passed: the account it names, with that
/// account's passkey. The account becomes the organization's owner.
async fn recovery_finish(
    State(node): State<Arc<Node>>,
    headers: HeaderMap,
    Path(org): Path<String>,
    body: Option<Json<ConfirmOnlyBody>>,
) -> ApiResult {
    let p = holder(&node, &headers).await?;
    let actor = p.account()?;
    crate::node::require_caught_up(node.sys_fresh().await)?;
    let pending = node.sys(|s| {
        s.orgs
            .records
            .get(&org)
            .and_then(|o| o.recovery.as_ref())
            .and_then(|r| r.pending.clone())
            .filter(|p| p.account == actor)
    });
    let Some(pending) = pending else {
        return Err(ApiError::not_found(crate::system::NO_RECOVERY_PENDING));
    };
    let at = command_time(&node);
    if at < pending.ready_at {
        return Err(recovery_not_ready(pending.ready_at));
    }
    let confirm = body.and_then(|Json(b)| b.confirm);
    let args = json!({ "org": org });
    let consent = org_consent(&node, &p, &org, "__finish_recovery", &args, confirm).await?;
    let v = node
        .sys_write(&SystemCmd::FinishRecovery {
            org,
            at,
            actor,
            consent,
        })
        .await?;
    Ok(Json(v))
}

/// This area's routes, merged into [`super::router`].
pub(super) fn routes() -> Router<Arc<Node>> {
    Router::new()
        .route(
            "/auth/recovery",
            post(recovery_create).delete(recovery_remove),
        )
        .route("/auth/recovery/begin", post(account_recovery_begin))
        .route("/auth/recovery/start", post(account_recovery_start))
        .route("/auth/recovery/cancel", post(account_recovery_cancel))
        .route("/auth/recovery/finish", post(account_recovery_finish))
        .route("/orgs/{org}/recovery", post(recovery_set))
        .route("/orgs/{org}/recovery/start", post(recovery_start))
        .route("/orgs/{org}/recovery/cancel", post(recovery_cancel))
        .route("/orgs/{org}/recovery/finish", post(recovery_finish))
        .route("/auth/changes/cancel", post(change_cancel))
        .route("/auth/changes/finish", post(change_finish))
        .route(
            "/orgs/{org}/recovery/rotation/cancel",
            post(recovery_key_change_cancel),
        )
        .route(
            "/orgs/{org}/recovery/rotation/finish",
            post(recovery_key_change_finish),
        )
}

/// `POST /auth/recovery`: the account's recovery code, shown once.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RecoveryCode {
    code: String,
    /// The replacement under way, when it waits; left out when the code works now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<crate::types::PendingChangeView>,
}

/// `POST /orgs/{org}/recovery`: the key change under way, when it waits; `null` when it
/// applied at once.
#[derive(Debug, Serialize, Deserialize)]
pub(super) struct RecoveryKeySet {
    /// Left out when the key changed at once, so the answer is the `{}` it was before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pending: Option<crate::types::PendingKeyChange>,
}
