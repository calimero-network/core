//! `meroctl joint`: accounts several accounts hold together, which act only when enough of
//! their members approve
//! ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).

use std::path::{Path, PathBuf};

use calimero_client::types::{AppUpgradeRequest, JointApprovals};
use calimero_client::{Joint, JointExport, Passkey};
use clap::{Args, Subcommand};
use serde::Serialize;
use serde_json::{json, Value};

use crate::env::{to_json, DevPasskey, Env};

/// How this member approves. Without it, approve on the node's account page (`/account`).
#[derive(Debug, Args)]
pub struct ApproveWith {
    /// Approve with this passkey file (development clusters).
    #[arg(long)]
    dev_passkey: Option<PathBuf>,
}

impl ApproveWith {
    fn load(&self) -> eyre::Result<DevPasskey> {
        DevPasskey::load(self.dev_passkey.as_deref())
    }
}

#[derive(Debug, Subcommand)]
pub enum JointCmd {
    /// Your joint accounts: members, who accepted, and the actions waiting on them.
    #[command(alias = "ls")]
    List,
    /// Make one with other accounts. It does nothing until each of them accepts it.
    Create {
        name: String,
        /// Another member's account id; you are one yourself.
        #[arg(long = "member", required = true)]
        members: Vec<String>,
        /// How many members approve an action (default: all).
        #[arg(long)]
        threshold: Option<u64>,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Accept one you are a member of.
    Accept {
        account: String,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Approve a waiting action, by the `id` `list` shows beside what it does. The member who
    /// proposed it then sends their command again to carry it out.
    Approve {
        account: String,
        #[arg(allow_hyphen_values = true)]
        action: String,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Take back your own approval of an action, by the `id` `list` shows.
    Withdraw {
        account: String,
        #[arg(allow_hyphen_values = true)]
        action: String,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Upgrade an instance it owns: approved, and done once enough members ran this.
    Upgrade {
        account: String,
        instance: String,
        #[arg(long)]
        version: String,
        /// Go on where no restore point can be taken: there is no undo then. Each member approves
        /// it with the upgrade.
        #[arg(long)]
        without_restore_point: bool,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Hand an instance it owns to another account.
    Transfer {
        account: String,
        instance: String,
        /// The account to hand it to.
        #[arg(long)]
        to: String,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Export an instance it owns to one member. Each member runs this naming the same `--to`;
    /// that member's run, once enough approved, writes the data. Approvals are good for one
    /// export.
    Export {
        account: String,
        instance: String,
        /// The member who receives it (default: you).
        #[arg(long)]
        to: Option<String>,
        /// One file of the instance, by id, instead of all of it.
        #[arg(long = "ref", value_name = "ID")]
        reference: Option<String>,
        /// Where the receiving member's run writes it: an empty directory, or a file with `--ref`.
        #[arg(long, short)]
        out: PathBuf,
        /// Accept an export that leaves out files that could not be fetched.
        #[arg(long)]
        allow_incomplete: bool,
        #[command(flatten)]
        with: ApproveWith,
    },
}

fn waits(w: &JointApprovals) -> Value {
    json!({ "done": false, "approvedBy": w.approved_by, "needed": w.needed, "expiresAt": w.expires_at })
}

fn outcome<T: Serialize>(sent: calimero_client::Result<T>) -> eyre::Result<Value> {
    Ok(match Joint::of(sent)? {
        Joint::Done(result) => json!({ "done": true, "result": result }),
        Joint::Waiting(w) => waits(&w),
    })
}

pub async fn run(cmd: JointCmd, env: &Env) -> eyre::Result<Value> {
    let (auth, apps) = (env.client.auth(), env.client.apps());
    match cmd {
        JointCmd::List => to_json(&auth.joint_list().await?),
        JointCmd::Create {
            name,
            mut members,
            threshold,
            with,
        } => {
            let me = auth.me().await?.account_id;
            if !members.contains(&me) {
                members.push(me);
            }
            let mut pk = with.load()?;
            let made = auth.joint_create(&name, members, threshold, pk.get()).await;
            pk.save()?;
            to_json(&made?)
        }
        JointCmd::Accept { account, with } => {
            let mut pk = with.load()?;
            let done = auth.joint_accept(&account, pk.get()).await;
            pk.save()?;
            let _accepted = done?;
            Ok(json!({ "accountId": account, "accepted": true }))
        }
        JointCmd::Approve {
            account,
            action,
            with,
        } => {
            let mut pk = with.load()?;
            let done = auth.joint_approve(&account, &action, pk.get()).await;
            pk.save()?;
            Ok(waits(&done?))
        }
        JointCmd::Withdraw {
            account,
            action,
            with,
        } => {
            let mut pk = with.load()?;
            let done = auth.joint_withdraw(&account, &action, pk.get()).await;
            pk.save()?;
            let _withdrawn = done?;
            Ok(json!({ "accountId": account, "action": action, "withdrawn": true }))
        }
        JointCmd::Upgrade {
            account,
            instance,
            version,
            without_restore_point,
            with,
        } => {
            let app = env.app(&instance).await?;
            let body = AppUpgradeRequest {
                bundle: None,
                package: None,
                version: Some(version),
                service: None,
                migrate: None,
                move_lineage: None,
                joint_account: Some(account),
                without_restore_point: without_restore_point.then_some(true),
            };
            let mut pk = with.load()?;
            let sent = apps.upgrade(&app, body, pk.get()).await;
            pk.save()?;
            outcome(sent)
        }
        JointCmd::Transfer {
            account,
            instance,
            to,
            with,
        } => {
            let app = env.app(&instance).await?;
            let mut pk = with.load()?;
            let sent = apps.transfer(&app, &to, Some(&account), pk.get()).await;
            pk.save()?;
            outcome(sent)
        }
        JointCmd::Export {
            account,
            instance,
            to,
            reference,
            out,
            allow_incomplete,
            with,
        } => {
            let app = env.app(&instance).await?;
            let export = JointExport {
                account: &account,
                to: to.as_deref(),
            };
            let mut pk = with.load()?;
            let done = match reference {
                Some(id) => file(env, (&app, &id), &out, export, pk.get()).await,
                None => whole(env, &app, &out, export, pk.get(), allow_incomplete).await,
            };
            pk.save()?;
            done
        }
    }
}

async fn whole(
    env: &Env,
    app: &str,
    out: &Path,
    export: JointExport<'_>,
    passkey: Option<&mut dyn Passkey>,
    allow_incomplete: bool,
) -> eyre::Result<Value> {
    let sent = env.client.export_app_jointly(app, out, export, passkey);
    Ok(match sent.await? {
        Joint::Done(manifest) => crate::app::exported(&manifest, out, allow_incomplete)?,
        Joint::Waiting(w) => waits(&w),
    })
}

async fn file(
    env: &Env,
    (app, id): (&str, &str),
    out: &Path,
    export: JointExport<'_>,
    passkey: Option<&mut dyn Passkey>,
) -> eyre::Result<Value> {
    let mut waiting = None;
    let done = crate::part::write_atomically(out, async |file| {
        let sent = env
            .client
            .export_ref_jointly(app, id, file, export, passkey);
        match sent.await? {
            Joint::Done(f) => Ok(f),
            Joint::Waiting(w) => {
                waiting = Some(waits(&w));
                eyre::bail!("not approved yet")
            }
        }
    })
    .await;
    match waiting {
        Some(w) => Ok(w),
        None => Ok(json!({ "id": id, "size": done?.size, "path": out.display().to_string() })),
    }
}

#[cfg(test)]
#[allow(
    clippy::unwrap_used,
    reason = "a test panics on a failed step, which is its failure"
)]
mod tests {
    use clap::Parser as _;

    #[derive(clap::Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: super::JointCmd,
    }

    #[test]
    fn an_approval_names_its_action() {
        let parse = |words: &[&str]| Cli::try_parse_from([&["joint", "approve"], words].concat());
        assert!(parse(&["acc"]).is_err(), "whichever one waits by then");
        let named = parse(&["acc", "-id", "--dev-passkey", "f"]).unwrap().cmd;
        assert!(matches!(named, super::JointCmd::Approve { action, .. } if action == "-id"));
        let back = Cli::try_parse_from(["joint", "withdraw", "acc", "-id"]).unwrap();
        assert!(matches!(back.cmd, super::JointCmd::Withdraw { action, .. } if action == "-id"));
    }
}
