//! `meroctl account`: this account. A person is their account and each
//! passkey is one of their devices (v1's device identities); services use
//! API keys.

use calimero_client::pages::all_pages;
use std::path::PathBuf;

use calimero_client::types::{ApikeyCreateRequest, ApikeyCreateRequestUpgrades};
use calimero_identity::testing::SoftAuthenticator;
use clap::Subcommand;
use serde_json::{json, Value};

use crate::env::{load_dev_passkey, save_passkey, to_json, write_private, DevPasskey, Env};

#[derive(Debug, Subcommand)]
pub enum AccountCmd {
    /// The account, its devices (passkeys), organizations and approvals.
    Show,
    /// What the account uses against its quotas.
    Usage,
    /// The account's devices (passkeys).
    #[command(subcommand)]
    Device(DeviceCmd),
    /// The account's sessions (needs a passkey session).
    #[command(subcommand)]
    Session(SessionCmd),
    /// What the account's passkeys did, newest first: the apps each signed
    /// in to and the changes each approved (needs a passkey session).
    Activity,
    /// API keys for services (need a passkey session to create).
    #[command(subcommand)]
    ApiKey(ApiKeyCmd),
    /// Approve a mero-tee release to hold the account's own instances.
    ApproveRelease {
        version: String,
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    /// Approve URL prefixes a package's publisher may call out to from
    /// the account's own instances.
    Outbound {
        #[arg(long)]
        package: String,
        #[arg(long = "prefix")]
        prefixes: Vec<String>,
        #[arg(long)]
        replace: bool,
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum DeviceCmd {
    #[command(alias = "ls")]
    List,
    /// Add a device: a new file passkey (development clusters), approved
    /// with a device the account already has.
    Add {
        #[arg(long)]
        dev_passkey: PathBuf,
        /// The passkey file of a device the account already has: it
        /// approves the new one.
        #[arg(long)]
        approve_with: PathBuf,
        #[arg(long, default_value = "http://localhost:3000")]
        origin: String,
    },
    /// Name a device ("" clears the name).
    Label {
        /// The passkey's credential id (base64url: it may start with `-`).
        #[arg(allow_hyphen_values = true)]
        credential: String,
        label: String,
    },
    /// Remove a device; its sessions end. Approved with a passkey.
    Revoke {
        /// The passkey's credential id (base64url: it may start with `-`).
        #[arg(allow_hyphen_values = true)]
        credential: String,
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
pub enum SessionCmd {
    /// Its live sessions: the device (passkey) each was opened with, the
    /// package and origin it is bound to, when it opened and was last
    /// active (to within about an hour), and the current one.
    #[command(alias = "ls")]
    List,
    /// End one session (sign it out).
    Revoke {
        /// The session id, as `list` shows it (base64url: it may start
        /// with `-`).
        #[arg(allow_hyphen_values = true)]
        session: String,
    },
}

#[derive(Debug, Subcommand)]
pub enum ApiKeyCmd {
    /// Create a key; it is printed once.
    Create {
        #[arg(long, default_value = "meroctl")]
        label: String,
        /// Only these instances.
        #[arg(long = "instance", value_name = "INSTANCE")]
        contexts: Vec<String>,
        /// Only these methods (`*` for any), comma-separated or repeated;
        /// alone, any instance's.
        #[arg(long, value_delimiter = ',', value_parser = non_empty_name)]
        methods: Vec<String>,
        #[arg(long)]
        read_only: bool,
        #[arg(long)]
        ttl_secs: Option<u64>,
        /// An upgrade key, for CI: it upgrades this instance to signed
        /// releases of its package (`instance update --version`) and does
        /// nothing else. Takes no other scope.
        #[arg(long, conflicts_with_all = ["contexts", "methods", "read_only"])]
        upgrades: Option<String>,
        /// Only this app: every instance of the package, later ones
        /// included, and it creates more. With `--upgrades`: the package
        /// whose releases it may move the instance to (default: the one it
        /// runs).
        #[arg(long, conflicts_with = "contexts")]
        package: Option<String>,
        /// With `--package`: only in this organization.
        #[arg(long, requires = "package", conflicts_with = "upgrades")]
        org: Option<String>,
        /// Approve with this passkey file (development clusters).
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    #[command(alias = "ls")]
    List,
    /// Revoke a key. Approved with a passkey.
    Revoke {
        key_id: String,
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
}

fn non_empty_name(name: &str) -> Result<String, String> {
    match name.trim() {
        "" => Err("a name is empty".to_owned()),
        name => Ok(name.to_owned()),
    }
}

pub async fn run(cmd: AccountCmd, env: &Env) -> eyre::Result<Value> {
    let auth = env.client.auth();
    Ok(match cmd {
        AccountCmd::Show => to_json(&auth.me().await?)?,
        AccountCmd::Usage => to_json(&auth.usage().await?)?,
        AccountCmd::Device(DeviceCmd::List) => {
            let me = auth.me().await?;
            json!({ "devices": me.passkeys, "current": me.passkey_id })
        }
        AccountCmd::Device(DeviceCmd::Add {
            dev_passkey,
            approve_with,
            origin,
        }) => {
            if dev_passkey.exists() {
                eyre::bail!(
                    "{} exists: a new device needs a new file",
                    dev_passkey.display()
                );
            }
            let mut pk = SoftAuthenticator::new("localhost", &origin);
            let mut approver = load_dev_passkey(&approve_with)?;
            let id = env.client.add_passkey(&mut pk, &mut approver).await;
            save_passkey(&approve_with, &approver)?;
            let id = id?;
            write_private(&dev_passkey, &pk.to_json())?;
            json!({ "credential": id, "passkey": dev_passkey })
        }
        AccountCmd::Device(DeviceCmd::Label { credential, label }) => {
            to_json(&auth.passkey_label(&credential, &label).await?)?
        }
        AccountCmd::Device(DeviceCmd::Revoke {
            credential,
            dev_passkey,
        }) => {
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = auth.passkey_remove(&credential, pk.get()).await;
            pk.save()?;
            to_json(&out?)?
        }
        AccountCmd::Session(SessionCmd::List) => json!({
            "items": all_pages(|c| async move {
                let p = auth.sessions_list(c.as_deref(), None).await?;
                Ok((p.items, p.next))
            })
            .await?
        }),
        AccountCmd::Session(SessionCmd::Revoke { session }) => {
            to_json(&auth.session_revoke(&session).await?)?
        }
        AccountCmd::Activity => json!({
            "items": all_pages(|c| async move {
                let p = auth.activity_list(c.as_deref(), None).await?;
                Ok((p.items, p.next))
            })
            .await?
        }),
        AccountCmd::ApiKey(ApiKeyCmd::Create {
            label,
            contexts,
            methods,
            read_only,
            ttl_secs,
            upgrades,
            package,
            org,
            dev_passkey,
        }) => {
            let mut apps = Vec::with_capacity(contexts.len());
            for c in &contexts {
                apps.push(env.app(c).await?);
            }
            let (upgrades, package) = match upgrades {
                Some(context) => {
                    let app = env.app(&context).await?;
                    (Some(ApikeyCreateRequestUpgrades { app, package }), None)
                }
                None => (None, package),
            };
            let body = ApikeyCreateRequest {
                label: Some(label),
                apps: (!apps.is_empty()).then_some(apps),
                package,
                org,
                methods: (!methods.is_empty()).then_some(methods),
                read_only: Some(read_only),
                ttl_secs,
                upgrades,
                ..ApikeyCreateRequest::default()
            };
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = auth.apikey_create(body, pk.get()).await;
            pk.save()?;
            let v = out?;
            json!({ "keyId": v.key_id, "key": v.key })
        }
        AccountCmd::ApiKey(ApiKeyCmd::List) => json!({
            "items": all_pages(|c| async move {
                let p = auth.apikey_list(c.as_deref(), None).await?;
                Ok((p.items, p.next))
            })
            .await?
        }),
        AccountCmd::ApiKey(ApiKeyCmd::Revoke {
            key_id,
            dev_passkey,
        }) => {
            let mut pk = DevPasskey::load(dev_passkey.as_deref())?;
            let out = auth.apikey_revoke(&key_id, pk.get()).await;
            pk.save()?;
            to_json(&out?)?
        }
        AccountCmd::ApproveRelease {
            version,
            dev_passkey,
        } => crate::namespace::approve_release(env, None, &version, dev_passkey).await?,
        AccountCmd::Outbound {
            package,
            prefixes,
            replace,
            dev_passkey,
        } => {
            crate::namespace::outbound(env, None, &package, &prefixes, replace, dev_passkey).await?
        }
    })
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Debug, Parser)]
    struct Cli {
        #[command(subcommand)]
        cmd: ApiKeyCmd,
    }

    fn methods(args: &[&str]) -> Result<Vec<String>, clap::Error> {
        let argv = ["x", "create"].into_iter().chain(args.iter().copied());
        match Cli::try_parse_from(argv)?.cmd {
            ApiKeyCmd::Create { methods, .. } => Ok(methods),
            _ => unreachable!(),
        }
    }

    #[test]
    fn methods_are_comma_separated_or_repeated() {
        assert_eq!(methods(&["--methods", "get,set"]).unwrap(), ["get", "set"]);
        assert_eq!(
            methods(&["--methods", "get", "--methods", "set"]).unwrap(),
            ["get", "set"]
        );
        assert!(methods(&[]).unwrap().is_empty());
    }

    #[test]
    fn an_empty_method_name_is_refused() {
        assert!(methods(&["--methods", "get,,set"]).is_err());
        assert!(methods(&["--methods", ""]).is_err());
    }

    #[test]
    fn a_package_key_names_its_package_and_no_instances() {
        assert!(methods(&["--package", "com.x.chat", "--org", "home"]).is_ok());
        assert!(methods(&["--org", "home"]).is_err());
        assert!(methods(&["--package", "com.x.chat", "--instance", "a"]).is_err());
        assert!(methods(&["--upgrades", "a", "--package", "com.x.chat"]).is_ok());
        assert!(methods(&["--upgrades", "a", "--package", "p", "--org", "home"]).is_err());
    }

    #[test]
    fn an_upgrade_key_takes_no_methods() {
        assert!(methods(&["--upgrades", "notes", "--methods", "get"]).is_err());
    }
}
