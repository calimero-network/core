//! `meroctl team`: an organization's teams, v1's groups (nested, open or
//! restricted), and v1's group upgrades (`team upgrade`), which move an
//! organization's (or one team's) instances to a release.

use std::path::PathBuf;

use calimero_client::types::{OrgUpgradeRequest, Team, TeamSetMemberRequest};
use clap::{Subcommand, ValueEnum};
use serde_json::{json, Value};

use crate::env::{json_arg, to_json, DevPasskey, Env};
use crate::namespace::{org, Join};

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum TeamRole {
    Lead,
    Member,
    ReadOnly,
}

impl TeamRole {
    fn wire(self) -> calimero_client::types::TeamRole {
        match self {
            Self::Lead => calimero_client::types::TeamRole::Lead,
            Self::Member => calimero_client::types::TeamRole::Member,
            Self::ReadOnly => calimero_client::types::TeamRole::ReadOnly,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum GroupCmd {
    Get {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
    },
    /// Rename a team or change who may join it.
    Update {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        #[arg(long)]
        name: Option<String>,
        #[arg(long, value_enum)]
        join: Option<Join>,
    },
    /// Delete a team with the teams below it and the instances only they
    /// admit (with instances there, approved with a passkey).
    Delete {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        /// Keep those instances, without the team's grants: their other grants
        /// stay (named members, guests, anyone, links); with none left, only
        /// their owner reaches them (cluster version 1.0.0-rc.33).
        #[arg(long)]
        keep_apps: bool,
        /// Approve with this passkey file (development clusters).
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    /// Move a team under another (`--top`: to the top of the organization).
    Reparent {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        #[arg(required_unless_present = "top")]
        parent: Option<String>,
        #[arg(long, conflicts_with = "parent")]
        top: bool,
    },
    /// The teams directly below one.
    #[command(name = "subteams")]
    Subgroups {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
    },
    #[command(subcommand)]
    Members(MembersCmd),
    /// Set the team's metadata (JSON).
    Metadata {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        metadata: String,
    },
    /// Set the capabilities every member of the team gets.
    Settings {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        #[arg(long)]
        capabilities: u32,
        /// Approve with this passkey file (development clusters).
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    /// Leave the team.
    Leave {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        /// Approve with this passkey file (development clusters).
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    /// Move the organization's instances (or one team's, `--team`, with
    /// `--cascade` its subtree) to a release, then follow and retry.
    #[command(subcommand)]
    Upgrade(UpgradeCmd),
}

#[derive(Debug, Subcommand)]
pub enum MembersCmd {
    #[command(alias = "ls")]
    List {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
    },
    /// Add a member, or change their role or capabilities.
    #[command(alias = "set-role")]
    Add {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        account: String,
        #[arg(long, value_enum, default_value = "member")]
        role: TeamRole,
        #[arg(long)]
        capabilities: Option<u32>,
        /// Approve with this passkey file (development clusters).
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    #[command(alias = "rm")]
    Remove {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(value_name = "TEAM")]
        group: String,
        account: String,
        /// Approve with this passkey file (development clusters).
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum UpgradeCmd {
    Trigger {
        #[arg(value_name = "ORG")]
        namespace: String,
        #[arg(long)]
        package: String,
        #[arg(long)]
        version: String,
        #[arg(long = "team", value_name = "TEAM")]
        group: Option<String>,
        #[arg(long, requires = "group")]
        cascade: bool,
        #[arg(long)]
        migrate: Option<String>,
        /// Go on where no restore point can be taken: the upgrade cannot be undone then.
        #[arg(long)]
        without_restore_point: bool,
        /// The organization owner's passkey, approving the whole run.
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    Status {
        #[arg(value_name = "ORG")]
        namespace: String,
        run: String,
    },
    /// Run the failed instances of a run again, as a new run.
    Retry {
        #[arg(value_name = "ORG")]
        namespace: String,
        run: String,
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
}

pub async fn run(cmd: GroupCmd, env: &Env) -> eyre::Result<Value> {
    let orgs = env.client.orgs();
    Ok(match cmd {
        GroupCmd::Get { namespace, group } => to_json(&orgs.team_get(&namespace, &group).await?)?,
        GroupCmd::Update {
            namespace,
            group,
            name,
            join,
        } => to_json(
            &orgs
                .team_update(
                    &namespace,
                    &group,
                    name.as_deref(),
                    join.map(Join::wire),
                    None,
                    None,
                )
                .await?,
        )?,
        GroupCmd::Delete {
            namespace,
            group,
            keep_apps,
            dev_passkey,
        } => {
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = orgs
                .team_delete(&namespace, &group, keep_apps.then_some(true), pk.get())
                .await;
            pk.save()?;
            to_json(&out?)?
        }
        GroupCmd::Reparent {
            namespace,
            group,
            parent,
            top: _,
        } => {
            // `parent: null` moves it to the top.
            to_json(
                &orgs
                    .team_update(
                        &namespace,
                        &group,
                        None,
                        None,
                        Some(parent.as_deref()),
                        None,
                    )
                    .await?,
            )?
        }
        GroupCmd::Subgroups { namespace, group } => {
            let below: Vec<Team> = org(env, &namespace)
                .await?
                .teams
                .into_values()
                .filter(|t| t.parent.as_deref() == Some(group.as_str()))
                .collect();
            json!({ "subteams": below })
        }
        GroupCmd::Members(MembersCmd::List { namespace, group }) => {
            let team = orgs.team_get(&namespace, &group).await?;
            json!({ "members": team.members, "readOnly": team.extra.get("readOnly") })
        }
        GroupCmd::Members(MembersCmd::Add {
            namespace,
            group,
            account,
            role,
            capabilities,
            dev_passkey,
        }) => {
            let body = TeamSetMemberRequest {
                account,
                role: Some(role.wire()),
                capabilities: capabilities.map(u64::from),
                ..TeamSetMemberRequest::default()
            };
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = orgs
                .team_set_member(&namespace, &group, body, pk.get())
                .await;
            pk.save()?;
            to_json(&out?)?
        }
        GroupCmd::Members(MembersCmd::Remove {
            namespace,
            group,
            account,
            dev_passkey,
        }) => {
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = orgs
                .team_remove_member(&namespace, &group, &account, pk.get())
                .await;
            pk.save()?;
            to_json(&out?)?
        }
        GroupCmd::Metadata {
            namespace,
            group,
            metadata,
        } => to_json(
            &orgs
                .team_update(
                    &namespace,
                    &group,
                    None,
                    None,
                    None,
                    Some(json_arg(&metadata)?),
                )
                .await?,
        )?,
        GroupCmd::Settings {
            namespace,
            group,
            capabilities,
            dev_passkey,
        } => {
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = orgs
                .capabilities(
                    &namespace,
                    u64::from(capabilities),
                    None,
                    Some(&group),
                    pk.get(),
                )
                .await;
            pk.save()?;
            to_json(&out?)?
        }
        GroupCmd::Leave {
            namespace,
            group,
            dev_passkey,
        } => {
            let account = env.client.auth().me().await?.account_id;
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = orgs
                .team_remove_member(&namespace, &group, &account, pk.get())
                .await;
            pk.save()?;
            to_json(&out?)?
        }
        GroupCmd::Upgrade(UpgradeCmd::Trigger {
            namespace,
            package,
            version,
            group,
            cascade,
            migrate,
            without_restore_point,
            dev_passkey,
        }) => {
            let body = OrgUpgradeRequest {
                package,
                version,
                team: group,
                cascade: Some(cascade),
                migrate,
                without_restore_point: without_restore_point.then_some(true),
                operator_proof: None,
            };
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = orgs.upgrade(&namespace, body, pk.get()).await;
            pk.save()?;
            to_json(&out?)?
        }
        GroupCmd::Upgrade(UpgradeCmd::Status { namespace, run }) => {
            let mut whole = orgs.upgrade_status(&namespace, &run, None, None).await?;
            while let Some(next) = whole.next.take() {
                let more = orgs
                    .upgrade_status(&namespace, &run, Some(&next), None)
                    .await?;
                whole.items.extend(more.items);
                whole.next = more.next;
            }
            to_json(&whole)?
        }
        GroupCmd::Upgrade(UpgradeCmd::Retry {
            namespace,
            run,
            dev_passkey,
        }) => {
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = orgs.upgrade_retry(&namespace, &run, pk.get(), None).await;
            pk.save()?;
            to_json(&out?)?
        }
    })
}
