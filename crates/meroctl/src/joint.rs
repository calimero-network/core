//! `meroctl joint`: accounts several accounts hold together, which act only when enough of
//! their members approve
//! ([Joint accounts](https://calimero-network.github.io/core/protocol/identities/#joint-accounts)).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use calimero_client::types::{JointAccount, JointApprovals};
use calimero_client::{Approver, Joint, JointExport, KeySigner};
use calimero_identity::joint_key;
use clap::{Args, Subcommand};
use eyre::WrapErr;
use serde_json::{json, Map, Value};

use crate::env::{to_json, DevPasskey, Env};

/// How this member approves. With neither, approve on the node's account page (`/account`).
#[derive(Debug, Args)]
pub struct ApproveWith {
    /// Approve with this passkey file (development clusters).
    #[arg(long)]
    dev_passkey: Option<PathBuf>,
    /// Approve with your registered signing key: a shell command that reads the message on
    /// stdin and prints its base64 signature.
    #[arg(long, value_name = "COMMAND")]
    signer: Option<String>,
}

/// The signing key to register, in place of your passkey for this account's approvals.
#[derive(Debug, Args)]
pub struct NewKey {
    /// A P-256 or Ed25519 public key (PEM, or base64 of its DER), kept in a KMS, an HSM or a
    /// hardware token. Fixed once accepted. Needs `--signer`, which shows that it signs.
    #[arg(long, value_name = "FILE", requires = "signer")]
    key: Option<PathBuf>,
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
        key: NewKey,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Accept one you are a member of.
    Accept {
        account: String,
        #[command(flatten)]
        key: NewKey,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Approve a waiting action (`list` shows its `id`; the only one when left out). The member
    /// who proposed it then sends their command again to carry it out.
    Approve {
        account: String,
        action: Option<String>,
        #[command(flatten)]
        with: ApproveWith,
    },
    /// Upgrade an instance it owns: approved, and done once enough members ran this.
    Upgrade {
        account: String,
        instance: String,
        #[arg(long)]
        version: String,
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

/// A signing key behind a shell command.
struct CommandSigner(String);

impl CommandSigner {
    fn run(&self, message: &[u8]) -> eyre::Result<String> {
        let mut child = Command::new("sh")
            .args(["-c", &self.0])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .wrap_err("the signer did not start")?;
        // Closed when dropped here, so the command reads to the end.
        let wrote = child.stdin.take().expect("piped").write_all(message);
        let out = child.wait_with_output()?;
        if !out.status.success() {
            eyre::bail!("the signer failed ({})", out.status);
        }
        // A command that signed without reading it all signed something else.
        wrote.wrap_err("the signer did not read the message")?;
        let signature = String::from_utf8(out.stdout)
            .wrap_err("the signer printed no base64")?
            .split_whitespace()
            .collect::<String>();
        eyre::ensure!(!signature.is_empty(), "the signer printed nothing");
        Ok(signature)
    }
}

impl KeySigner for CommandSigner {
    fn sign(&mut self, message: &[u8], action: &Value) -> eyre::Result<String> {
        eprintln!("signing an approval of {action}");
        self.run(message)
    }
}

/// The passkey and signer of one command, and the passkey's file written back after it.
struct With {
    passkey: DevPasskey,
    signer: Option<CommandSigner>,
}

impl With {
    fn load(with: ApproveWith) -> eyre::Result<Self> {
        Ok(Self {
            passkey: DevPasskey::load(with.dev_passkey.as_deref())?,
            signer: with.signer.map(CommandSigner),
        })
    }

    fn approver(&mut self) -> Approver<'_> {
        Approver {
            passkey: self.passkey.get(),
            signer: self.signer.as_mut().map(|s| s as &mut dyn KeySigner),
        }
    }

    /// The `key` a request registers: `file`'s, with its signature naming this member.
    async fn key(&self, env: &Env, file: Option<&Path>) -> eyre::Result<Option<Value>> {
        let (Some(file), Some(signer)) = (file, &self.signer) else {
            return Ok(None);
        };
        let text = std::fs::read_to_string(file).wrap_err_with(|| file.display().to_string())?;
        let public =
            joint_key::canonical(&text).map_err(|e| eyre::eyre!("{}: {e}", file.display()))?;
        let me = env.client.auth().me().await?.account_id;
        let message = joint_key::proof_message(&me);
        let proof = signer.run(&message)?;
        joint_key::verify(&public, &message, &proof)
            .map_err(|e| eyre::eyre!("the signer does not sign with {}: {e}", file.display()))?;
        Ok(Some(json!({ "publicKey": public, "proof": proof })))
    }
}

fn waits(w: &JointApprovals) -> Value {
    json!({ "done": false, "approvedBy": w.approved_by, "needed": w.needed, "expiresAt": w.expires_at })
}

fn outcome(sent: Joint<Value>) -> Value {
    match sent {
        Joint::Done(result) => json!({ "done": true, "result": result }),
        Joint::Waiting(w) => waits(&w),
    }
}

/// `fields` without the absent ones.
fn body(fields: Value) -> Map<String, Value> {
    match fields {
        Value::Object(m) => m.into_iter().filter(|(_, v)| !v.is_null()).collect(),
        _ => Map::new(),
    }
}

pub async fn run(cmd: JointCmd, env: &Env) -> eyre::Result<Value> {
    let client = &env.client;
    let post = async |path: String, fields: Value, whom: (&str, Option<&str>), with: &mut With| {
        client
            .joint_request(&path, body(fields), whom, with.approver())
            .await
    };
    match cmd {
        JointCmd::List => to_json(&client.auth().joint_list().await?),
        JointCmd::Create {
            name,
            mut members,
            threshold,
            key,
            with,
        } => {
            let mut with = With::load(with)?;
            let me = client.auth().me().await?.account_id;
            if !members.contains(&me) {
                members.push(me);
            }
            let key = with.key(env, key.key.as_deref()).await?;
            let fields =
                json!({ "name": name, "members": members, "threshold": threshold, "key": key });
            let made = post("joint-accounts".into(), fields, ("", None), &mut with).await;
            with.passkey.save()?;
            Ok(match made? {
                Joint::Done(v) => v,
                Joint::Waiting(w) => waits(&w),
            })
        }
        JointCmd::Accept { account, key, with } => {
            let mut with = With::load(with)?;
            let key = with.key(env, key.key.as_deref()).await?;
            let path = format!("joint-accounts/{account}/accept");
            let done = post(path, json!({ "key": key }), (&account, None), &mut with).await;
            with.passkey.save()?;
            let _accepted = done?;
            Ok(json!({ "accountId": account, "accepted": true }))
        }
        JointCmd::Approve {
            account,
            action,
            with,
        } => {
            let listed = client.auth().joint_list().await?.items;
            let action = waiting_action(&listed, &account, action.as_deref())?;
            let mut with = With::load(with)?;
            let done = client
                .joint_approve(&account, &action, with.approver())
                .await;
            with.passkey.save()?;
            Ok(waits(&done?))
        }
        JointCmd::Upgrade {
            account,
            instance,
            version,
            with,
        } => {
            let app = env.app(&instance).await?;
            let mut with = With::load(with)?;
            let fields = json!({ "version": version, "jointAccount": account });
            let whom = (account.as_str(), Some(app.as_str()));
            let done = post(format!("apps/{app}/upgrade"), fields, whom, &mut with).await;
            with.passkey.save()?;
            Ok(outcome(done?))
        }
        JointCmd::Transfer {
            account,
            instance,
            to,
            with,
        } => {
            let app = env.app(&instance).await?;
            let mut with = With::load(with)?;
            let fields = json!({ "to": to, "jointAccount": account });
            let whom = (account.as_str(), Some(app.as_str()));
            let done = post(format!("apps/{app}/transfer"), fields, whom, &mut with).await;
            with.passkey.save()?;
            Ok(outcome(done?))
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
            let mut with = With::load(with)?;
            let export = JointExport {
                account: &account,
                to: to.as_deref(),
            };
            let done = match reference {
                Some(id) => file(env, (&app, &id), &out, export, with.approver()).await,
                None => whole(env, &app, &out, export, with.approver(), allow_incomplete).await,
            };
            with.passkey.save()?;
            done
        }
    }
}

/// The id of `account`'s waiting action `named`, or of its only one.
fn waiting_action(
    listed: &[JointAccount],
    account: &str,
    named: Option<&str>,
) -> eyre::Result<String> {
    if let Some(id) = named {
        return Ok(id.to_owned());
    }
    let found = listed
        .iter()
        .find(|a| a.account_id == account)
        .ok_or_else(|| eyre::eyre!("you are no member of joint account {account}"))?;
    match found.actions.as_slice() {
        [only] => Ok(only.id.clone()),
        [] => eyre::bail!("no action waits on {account}"),
        many => eyre::bail!(
            "{} actions wait on {account}; name one: {}",
            many.len(),
            many.iter()
                .map(|a| a.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

async fn whole(
    env: &Env,
    app: &str,
    out: &Path,
    export: JointExport<'_>,
    approver: Approver<'_>,
    allow_incomplete: bool,
) -> eyre::Result<Value> {
    let sent = env.client.export_app_jointly(app, out, export, approver);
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
    approver: Approver<'_>,
) -> eyre::Result<Value> {
    let mut waiting = None;
    let done = crate::part::write_atomically(out, async |file| {
        let sent = env
            .client
            .export_ref_jointly(app, id, file, export, approver);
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
