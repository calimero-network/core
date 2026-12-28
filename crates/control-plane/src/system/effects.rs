//! What an applied system entry may change for live views: the facts a watched view can read
//! through the host (`calimero-app-host`'s `SystemRead`) and who may still hold a watch stream.
//!
//! Every replica applies the same entries, so each node classifies them alike. An entry this
//! module does not name is [`SysEffect::All`]: a new command re-runs every view that read the
//! system until it is classified here, never silently none.

use std::collections::BTreeSet;

use super::tenant_sync::TenantRecord;
use super::{SystemCmd, SystemState};
use crate::types::{AccountId, OrgId, TeamId};

/// What root's mirror of tenant `org` (`MirrorTenant`) may change, judged against `root`'s
/// copy before it applies: the members, teams and grants whose records differ, so a promotion
/// in an organization's tenant group re-runs only the views that read it. A record created or
/// removed, or a changed app, is [`SysEffect::All`]; nothing changed is [`SysEffect::Quiet`].
#[must_use]
pub fn mirror_effect(root: &SystemState, org: &OrgId, records: &[TenantRecord]) -> SysEffect {
    let mut touches = Vec::new();
    let mut changed = false;
    for record in records {
        match record {
            TenantRecord::Org { record } => {
                let (Some(old), Some(new)) = (root.orgs.records.get(org), record.as_deref()) else {
                    return SysEffect::All;
                };
                let o = Some(org.clone());
                let accounts: BTreeSet<&AccountId> = old
                    .members
                    .keys()
                    .chain(new.members.keys())
                    .chain(old.capabilities.keys())
                    .chain(new.capabilities.keys())
                    .chain(old.all_apps.iter())
                    .chain(new.all_apps.iter())
                    .collect();
                for account in accounts {
                    if old.members.get(account) != new.members.get(account) {
                        touches.push(SysTouch::Member {
                            org: o.clone(),
                            account: account.clone(),
                        });
                    }
                    if old.capabilities.get(account) != new.capabilities.get(account)
                        || old.all_apps.contains(account) != new.all_apps.contains(account)
                    {
                        touches.push(SysTouch::Grant {
                            org: o.clone(),
                            account: Some(account.clone()),
                        });
                    }
                }
                if old.default_capabilities != new.default_capabilities {
                    touches.push(SysTouch::Grant {
                        org: o.clone(),
                        account: None,
                    });
                }
                let teams: BTreeSet<&TeamId> = old.teams.keys().chain(new.teams.keys()).collect();
                for team in teams {
                    if old.teams.get(team).map(json) != new.teams.get(team).map(json) {
                        touches.push(SysTouch::Team {
                            org: o.clone(),
                            team: Some(team.clone()),
                            account: None,
                        });
                    }
                }
                changed |= json(old) != json(new);
            }
            TenantRecord::App { id, record, .. } => {
                if root.apps.records.get(id).map(json) != record.as_deref().map(json) {
                    return SysEffect::All;
                }
            }
            TenantRecord::AppInvite { key, record } => {
                changed |= root.apps.app_invites.get(key) != record.as_ref();
            }
        }
    }
    if touches.is_empty() && !changed {
        SysEffect::Quiet
    } else {
        SysEffect::Touches(touches)
    }
}

/// A record by its serialized form, to compare records that do not implement `PartialEq`.
fn json<T: serde::Serialize>(v: &T) -> serde_json::Value {
    serde_json::to_value(v).unwrap_or_default()
}

/// What an applied system entry may change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SysEffect {
    /// Nothing a view reads and nobody's access: a token refreshed, a sign count, a run's
    /// lease, an invite made but not redeemed.
    Quiet,
    /// Someone's access may have ended (a session, passkey, key, link or app invite
    /// revoked); nothing a view reads.
    Access,
    /// These facts, and anyone's access.
    Touches(Vec<SysTouch>),
    /// Anything.
    All,
}

/// One fact an entry may change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SysTouch {
    /// `account`'s membership or role in `org` (`None`: an org the entry does not name).
    Member {
        org: Option<OrgId>,
        account: AccountId,
    },
    /// Team `team` (`None`: any team, e.g. one whose parent moved) of `org`, for `account`
    /// (`None`: everyone in it).
    Team {
        org: Option<OrgId>,
        team: Option<TeamId>,
        account: Option<AccountId>,
    },
    /// Grants on apps (capabilities, app scopes) in `org` for `account` (`None`: everyone).
    Grant {
        org: Option<OrgId>,
        account: Option<AccountId>,
    },
}

/// The effect of `cmd`, decided before it applies (an entry refused at apply changes
/// nothing and is not sent).
#[must_use]
pub fn effect_of(cmd: &SystemCmd) -> SysEffect {
    use SysTouch as T;
    use SystemCmd as C;
    let one = |t: SysTouch| SysEffect::Touches(vec![t]);
    match cmd {
        C::CreateRefresh { .. }
        | C::UseRefresh { .. }
        | C::OpenAppSession { .. }
        | C::SetSignCount { .. }
        | C::SetPasskeyLabel { .. }
        | C::AcquireRun { .. }
        | C::ReleaseRun { .. }
        | C::ChargeFileBytes { .. }
        | C::CreateAccount { invite: None, .. }
        | C::AddPasskey { .. }
        | C::CreateApiKey { .. }
        | C::SetAlias { .. }
        | C::SetBackupKey { .. }
        | C::CreateInvite { .. }
        | C::RevokeInvite { .. }
        | C::CreateAppInvite { .. }
        | C::CreatePublicLink { .. }
        // What a link's visitors may send: read by the body route alone, never a view.
        | C::SetPublicLinkBodies { .. }
        // The websites that may frame an instance's pages: read by the frontend host alone,
        // never a view.
        | C::SetEmbedSites { .. }
        | C::SetAccountRecoveryKey { .. }
        | C::RemoveAccountRecoveryKey { .. }
        | C::StartAccountRecovery { .. }
        | C::CancelAccountRecovery { .. }
        | C::CancelAccountChange { .. }
        // A joint account nobody signs in to reaches nothing yet.
        | C::CreateJointAccount { .. }
        | C::AcceptJointAccount { .. }
        | C::ApproveJointAction { .. }
        // Only that an export's approvals are used.
        | C::SpendJointExport { .. }
        | C::WithdrawJointApproval { .. }
        | C::PutSession { .. }
        | C::MoveSession { .. }
        | C::NoteSignIn { .. }
        | C::SetJointAccounts { .. }
        // Where a frontend is served, which no app reads.
        | C::SetAppNames { .. }
        // Routing and group topology: where records live, not what they say.
        | C::BindInvite { .. }
        | C::UnbindInvite { .. }
        | C::FoundGroup { .. }
        | C::NoteGroupVoters { .. }
        | C::MarkGroupsFormed { .. }
        // A value reaches only a run's outbound requests, which no view sends.
        | C::SetOperatorSecret { .. }
        | C::ClearOperatorSecret { .. }
        | C::GrantOperatorSecret { .. }
        | C::RevokeOperatorSecret { .. }
        // What runs spent with a limited secret: read by the outbound gate, never a view.
        | C::NoteOperatorSecretUse { .. }
        | C::ReportDifference { .. }
        | C::NoteAgreement { .. }
        | C::DecideDifference { .. }
        // Who may sign up through a deployment: read by sign-up alone, never a view.
        | C::SetDeploymentSignUp { .. } => SysEffect::Quiet,
        C::RevokeSession { .. }
        | C::RevokeAllSessions { .. }
        | C::RevokeShardSessions { .. }
        | C::RefreshReused { .. }
        | C::RemovePasskey { .. }
        | C::RevokeApiKey { .. }
        | C::RevokePublicLink { .. }
        | C::RevokeAppInvite { .. }
        | C::FinishAccountRecovery { .. }
        | C::FinishAccountChange { .. } => SysEffect::Access,
        C::SetOrgRole { org, account, .. } | C::RemoveOrgMember { org, account, .. } => {
            one(T::Member {
                org: Some(org.clone()),
                account: account.clone(),
            })
        }
        // The invite names its org and teams in the system state, not in the entry. A
        // sign-up with an invite redeems it (an organization's) or spends it (a cluster's).
        C::RedeemInvite { account, .. }
        | C::CreateAccount {
            account:
                crate::types::Account {
                    account_id: account,
                    ..
                },
            invite: Some(_),
            ..
        } => SysEffect::Touches(vec![
            T::Member {
                org: None,
                account: account.clone(),
            },
            T::Team {
                org: None,
                team: None,
                account: Some(account.clone()),
            },
            T::Grant {
                org: None,
                account: Some(account.clone()),
            },
        ]),
        C::RedeemAppInvite { account, .. } => one(T::Grant {
            org: None,
            account: Some(account.clone()),
        }),
        C::CreateTeam { org, team_id, .. } => one(T::Team {
            org: Some(org.clone()),
            team: Some(team_id.clone()),
            account: None,
        }),
        C::SetTeamMember {
            org, team, account, ..
        } => one(T::Team {
            org: Some(org.clone()),
            team: Some(team.clone()),
            account: Some(account.clone()),
        }),
        C::SetTeamMembers { org, account, .. }
        | C::RemoveTeamMember { org, account, .. }
        | C::RemoveTeamMembers { org, account, .. } => one(T::Team {
            org: Some(org.clone()),
            team: None,
            account: Some(account.clone()),
        }),
        // A team's parent decides who its subteams' members are in: any team of the org.
        C::UpdateTeam { org, .. } | C::DeleteTeam { org, .. } => one(T::Team {
            org: Some(org.clone()),
            team: None,
            account: None,
        }),
        C::SetAllApps { org, account, .. } => one(T::Grant {
            org: Some(org.clone()),
            account: Some(account.clone()),
        }),
        // Who is in an open team follows their capabilities (`Org::in_team`).
        C::SetCapabilities { org, account, .. } => SysEffect::Touches(vec![
            T::Grant {
                org: Some(org.clone()),
                account: Some(account.clone()),
            },
            T::Team {
                org: Some(org.clone()),
                team: None,
                account: Some(account.clone()),
            },
        ]),
        // Defaults reach everyone's capabilities; scoping apps makes app teams, which
        // change the organization's mode and give members rows.
        C::SetDefaultCapabilities { org, .. } | C::ScopeApps { org, .. } => {
            SysEffect::Touches(vec![
                T::Grant {
                    org: Some(org.clone()),
                    account: None,
                },
                T::Team {
                    org: Some(org.clone()),
                    team: None,
                    account: None,
                },
            ])
        }
        _ => SysEffect::All,
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn cmd(v: serde_json::Value) -> SystemCmd {
        serde_json::from_value(v).unwrap()
    }

    #[test]
    fn a_revoked_session_ends_access_and_re_runs_nothing() {
        let revoke =
            cmd(json!({ "op": "revokeSession", "args": { "session": "s", "actor": "ada" } }));
        assert_eq!(effect_of(&revoke), SysEffect::Access);
    }

    #[test]
    fn a_role_change_names_its_member_and_org() {
        let promote = cmd(json!({
            "op": "setOrgRole", "args": { "org": "o", "account": "ada", "role": "admin",
            "actor": "bob", "consent": null }
        }));
        assert_eq!(
            effect_of(&promote),
            SysEffect::Touches(vec![SysTouch::Member {
                org: Some("o".into()),
                account: "ada".into(),
            }])
        );
    }

    /// Membership of an open team follows the member's capabilities, the organization's
    /// defaults and its app teams: a change to any of them may change `in_team`.
    #[test]
    fn capability_and_app_team_changes_touch_team_membership() {
        let team_of = |e: SysEffect, account: Option<&str>| match e {
            SysEffect::Touches(t) => t.contains(&SysTouch::Team {
                org: Some("o".into()),
                team: None,
                account: account.map(Into::into),
            }),
            _ => false,
        };
        let caps = cmd(json!({
            "op": "setCapabilities", "args": { "org": "o", "account": "ada", "capabilities": 1,
            "actor": "bob" }
        }));
        assert!(team_of(effect_of(&caps), Some("ada")));
        let defaults = cmd(json!({
            "op": "setDefaultCapabilities", "args": { "org": "o", "capabilities": 1, "actor": "bob" }
        }));
        assert!(team_of(effect_of(&defaults), None));
        let scope = cmd(json!({
            "op": "scopeApps", "args": { "org": "o", "nonce": "n", "actor": "bob", "consent": null }
        }));
        assert!(team_of(effect_of(&scope), None));
    }

    /// A sign-up with an organization invite joins the organization, as redeeming it does.
    #[test]
    fn a_sign_up_with_an_invite_names_the_new_member() {
        let account = json!({ "accountId": "ada", "name": "Ada", "createdAt": 0, "passkeys": [] });
        let plain = cmd(json!({ "op": "createAccount", "args": { "account": account } }));
        assert_eq!(effect_of(&plain), SysEffect::Quiet);
        let invited = cmd(json!({
            "op": "createAccount", "args": { "account": account,
            "invite": { "inviteKey": "k", "now": 1, "signature": "s" } }
        }));
        let redeem = cmd(json!({
            "op": "redeemInvite", "args": { "invite_key": "k", "account": "ada", "now": 1,
            "signature": "s" }
        }));
        assert_eq!(effect_of(&invited), effect_of(&redeem));
    }

    /// No view reads the operator's secrets or their grants: a value reaches only a run's
    /// outbound requests, which views never send.
    #[test]
    fn an_operator_secret_change_re_runs_nothing() {
        let grantee = crate::system::Grantee::App("a".into());
        let (name, version, proof) = (String::from("API_KEY"), 1, serde_json::Value::Null);
        let changes = [
            SystemCmd::SetOperatorSecret {
                name: name.clone(),
                value: crate::secrets::SecretValue("v".into()),
                packages: ["p".to_owned()].into(),
                signers: ["s".to_owned()].into(),
                hosts: ["h".to_owned()].into(),
                limits: crate::system::SecretLimits::default(),
                at: 0,
                version,
                proof: proof.clone(),
            },
            SystemCmd::ClearOperatorSecret {
                name: name.clone(),
                version,
                proof: proof.clone(),
            },
            SystemCmd::GrantOperatorSecret {
                name: name.clone(),
                grantee: grantee.clone(),
                version,
                proof: proof.clone(),
            },
            SystemCmd::RevokeOperatorSecret {
                name,
                grantee,
                version,
                proof,
            },
        ];
        for change in &changes {
            assert_eq!(effect_of(change), SysEffect::Quiet, "{change:?}");
        }
    }

    #[test]
    fn an_unclassified_entry_touches_everything() {
        let remove = cmd(json!({ "op": "removeNode", "args": { "id": 1, "proof": null } }));
        assert_eq!(effect_of(&remove), SysEffect::All);
    }
}
