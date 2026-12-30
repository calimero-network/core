//! `meroctl ops`: the operator's commands, with `--ops-token`. The Ops API
//! has no read path into apps' data: counts, placement, releases, packages,
//! quotas, backups and metrics only. Decisions the deployment gave the
//! operator (`merod --release-approvals/--app-upgrades/--outbound-approvals
//! operator`) are made here; the node refuses the others.

use calimero_client::pages::all_pages;
use calimero_client::recovery::Header;
use std::collections::BTreeMap;
use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::PathBuf;
use std::time::Duration;

use calimero_client::types::{
    AppNotCompared, BuildStatus, DifferenceSighting, OpenDifference, OpsOrgUpgradeRequest,
    OpsPoolsSetRequestPoolsValue, OpsPricesSetRequestTable, OpsQuotasSetRequest,
    OpsRecoverRequestCodeItem, OpsRecoverRequestSystem, OpsRegisterNodeRequestRole,
    OpsRestoreRequest, OpsRestoreRequestRecovery, OpsUpgradeRequest,
};
use calimero_client::{Client, OperatorSigner};
use clap::{Subcommand, ValueEnum};
use ed25519_dalek::{Signer, SigningKey};
use eyre::WrapErr;
use serde::Serialize;
use serde_json::{json, Value};
use time::format_description::well_known::Rfc3339;
use time::OffsetDateTime;

use crate::env::{json_arg, read_file, to_json, Env};

/// What a registered node is for (`POST /ops/nodes`).
#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum NodeRole {
    /// Holds apps and the cluster key.
    Replica,
    /// Only runs compute: never a member, replica or key holder.
    Job,
}

impl NodeRole {
    fn wire(self) -> OpsRegisterNodeRequestRole {
        match self {
            Self::Replica => OpsRegisterNodeRequestRole::Replica,
            Self::Job => OpsRegisterNodeRequestRole::Job,
        }
    }
}

#[derive(Debug, Subcommand)]
pub enum OpsCmd {
    /// Node, Raft group and directory counts.
    Status,
    /// The cluster's name and identity key: what `merod run --job-node --cluster-identity`
    /// takes, so a job node serves only this cluster.
    Cluster,
    /// Prometheus metrics (text).
    Metrics,
    /// Where every instance's replicas are, and each node's zone, release and
    /// instance count (ids and counts only), for rebalancing.
    Placement,
    /// Register a node so the system group admits it (it joins as a learner,
    /// and becomes a voter while the system group has fewer than 3).
    AddNode {
        id: u64,
        /// Its URL.
        addr: String,
        #[arg(long, default_value = "")]
        zone: String,
        #[arg(long, value_enum, default_value_t = NodeRole::Replica)]
        role: NodeRole,
        /// The compute pool of a job node (`ops set-pools`); none is the default pool.
        #[arg(long, default_value = "")]
        pool: String,
    },
    /// Remove a node from the cluster once no instance keeps a replica on it
    /// (run against the system leader; another node names it).
    RemoveNode {
        id: u64,
    },
    /// Drain a node before its instances move, so they can go onto the nodes that stay even where
    /// those are fewer than 3. Nothing is removed; `add-node` for the same node ends the drain.
    DrainNode {
        id: u64,
    },
    /// Move an instance to these replica node ids.
    Move {
        #[arg(value_name = "INSTANCE")]
        context: String,
        #[arg(long, value_delimiter = ',')]
        replicas: Vec<u64>,
    },
    /// The differences between instances' replicas that wait for the operator's decision, also
    /// where the replicas agree again. `notCompared` names the instances whose leader's last
    /// comparison lacked a replica, since when, why and which node is missing. Asks each node.
    Differences,
    /// Decide which state was right where an instance's replicas differed (`ops differences`).
    /// Shows the index and which nodes agreed there, and asks before it signs. It proves nothing
    /// and replaces nothing: move the instance off the others with `ops move`.
    DigestDifference {
        #[arg(value_name = "INSTANCE")]
        context: String,
        /// The node id of a replica that was right.
        #[arg(long, required_unless_present = "none_right")]
        right: Option<u64>,
        /// No replica was right: taken once the instance was restored from a backup. Or, once each
        /// difference shown is decided, sign off that there were more than shown (`full`).
        #[arg(long, conflicts_with_all = ["right", "index"])]
        none_right: bool,
        /// The Raft group, where more than one of the instance's has a difference.
        #[arg(long = "raft", value_name = "ID")]
        group: Option<u64>,
        /// The log index, where the node differed at more than one.
        #[arg(long)]
        index: Option<u64>,
        /// Sign without asking: what a script needs.
        #[arg(long)]
        yes: bool,
    },
    /// Write encrypted snapshots of the instances this node leads, and of the
    /// system group when it leads it.
    Backup {
        /// Every Raft group this node holds, leader or not: what a node of a
        /// cluster that lost its majority still has (disaster recovery).
        #[arg(long)]
        all: bool,
    },
    /// Build the state an instance had at the end of a minute, from the full copies and packs in
    /// this node's `--backup-dir`, and wait for it. It stays on this node for a day unless the
    /// quota `restoreFilesKeptHours` says longer, and the instance is not changed: `ops restore INSTANCE --built NAME` restores it.
    Build {
        #[arg(value_name = "INSTANCE")]
        context: String,
        /// The minute, by any time in it: RFC 3339 (`2026-12-24T18:30:00Z`) or Unix seconds.
        #[arg(long, value_parser = minute_of)]
        minute: u64,
        /// The founding of the cluster it is of, where backups of more than one are there.
        #[arg(long)]
        founding: Option<String>,
        /// Take a state the replicas are not known to have agreed on.
        #[arg(long)]
        unproven: bool,
        /// Build from the uploaded backups that were brought back to this node for the request ID,
        /// and from nothing else.
        #[arg(long, value_name = "ID")]
        brought_back: Option<String>,
    },
    /// Restore an instance from a sealed backup in this node's `--backup-dir`
    /// (`{backup-dir}/{app}/{name}`); this node seeds it and becomes its
    /// first replica. Everything the instance wrote after the backup is lost.
    /// A secret changed while it runs may be lost too, and one answered `503`
    /// may still apply later: check the instance's secrets afterwards.
    Restore {
        #[arg(value_name = "INSTANCE")]
        context: String,
        /// The backup's file name; the newest one when left out.
        #[arg(long, conflicts_with = "recovery_key_file")]
        backup: Option<String>,
        /// Restore a state built on this node instead (`ops build`), by its name.
        #[arg(long, value_name = "NAME", conflicts_with_all = ["backup", "recovery_key_file"])]
        built: Option<String>,
        /// Take a built state that nothing proves (`-unproven` in its name).
        #[arg(long, requires = "built")]
        unproven: bool,
        /// Restore from the node's recovery disk instead (`--recover-from`,
        /// else `--recovery-dir`), with the operator's backup key: the file's
        /// signature and attestation are checked here, and its data key is
        /// opened here; the key never leaves this machine but for that file's.
        #[arg(long)]
        recovery_key_file: Option<PathBuf>,
        /// The recovery file's name; the instance's newest when left out.
        #[arg(long, requires = "recovery_key_file")]
        recovery_file: Option<String>,
        /// Restore with the backup's secret values: without it the instance
        /// keeps its present ones, and is not restored where they cannot be read.
        #[arg(long)]
        use_backup_secrets: bool,
    },
    /// The operator's backup key, or set it (`--public-key`, 64 hex): the
    /// X25519 key every instance's recovery-disk backups are sealed to where
    /// the operator upgrades apps.
    BackupKey {
        #[arg(long)]
        public_key: Option<String>,
    },
    /// Make a backup key pair: the private half (hex) into `--out` (mode
    /// 0600, keep it off every node), the public half printed for
    /// `ops backup-key --public-key`.
    RecoveryKeygen {
        #[arg(long)]
        out: PathBuf,
    },
    /// Found the cluster again from its recovery disk, on a founder started
    /// with `merod run --bootstrap --recover-from DIR`: the newest `system`
    /// file and every code file, each checked and opened here with the
    /// operator's backup key. Then restore each instance with
    /// `ops restore INSTANCE --recovery-key-file`.
    Recover {
        #[arg(long)]
        key_file: PathBuf,
    },
    /// The compute pools and the runs each takes at once.
    Pools,
    /// Set the compute pools, JSON `{ name: { runsPerNode, maxMemoryMib } }`.
    SetPools {
        pools: String,
    },
    /// The operator's price table, `{}` until one is set.
    Prices,
    /// Set the price table, JSON `{ version, fuelPerVcpuSecond, vcpuSecond, gibSecond,
    /// connectorGib, storageGibMonth, egressGib }`; the version must be the current one plus one.
    SetPrices {
        table: String,
    },
    /// Whether accounts may make joint accounts.
    JointAccounts,
    /// Turn the making of joint accounts `on` or `off`; those already made are unaffected.
    SetJointAccounts {
        #[arg(action = clap::ArgAction::Set, value_parser = clap::builder::BoolishValueParser::new())]
        allowed: bool,
    },
    Quotas,
    /// Replace the quotas with this JSON.
    SetQuotas {
        quotas: String,
    },
    /// Approve (or `--withdraw`) a mero-tee release for every app, where the
    /// operator holds release approvals.
    Release {
        version: String,
        #[arg(long)]
        withdraw: bool,
    },
    /// Approve URL prefixes a package's publisher may call out to,
    /// cluster-wide, where the operator holds outbound approvals.
    Outbound {
        #[arg(long)]
        package: String,
        #[arg(long = "prefix")]
        prefixes: Vec<String>,
        #[arg(long)]
        replace: bool,
    },
    /// Installed packages.
    Packages,
    /// Install a package for the operator's upgrades: `PACKAGE@VERSION`
    /// from the registry, or a signed `.mpk` with `--path`.
    Install {
        #[arg(value_name = "PACKAGE[@VERSION]", required_unless_present = "path")]
        coords: Option<String>,
        #[arg(long)]
        version: Option<String>,
        #[arg(long, conflicts_with = "coords")]
        path: Option<PathBuf>,
    },
    /// Uninstall a package (or one version) the operator installed.
    Uninstall {
        package: String,
        #[arg(long)]
        version: Option<String>,
    },
    /// Update an instance to a release, where the operator holds app upgrades.
    Upgrade {
        #[arg(value_name = "INSTANCE")]
        context: String,
        #[arg(long)]
        version: Option<String>,
        #[arg(long)]
        package: Option<String>,
        #[arg(long)]
        service: Option<String>,
        #[arg(long, conflicts_with_all = ["version", "package"])]
        bundle: Option<String>,
        #[arg(long)]
        migrate: Option<String>,
        /// Go on where no restore point can be taken: the upgrade cannot be undone then.
        #[arg(long)]
        without_restore_point: bool,
    },
    /// Update an organization's instances (or one team's) to a release, where
    /// the operator holds app upgrades. Follow it with `meroctl team upgrade status`.
    #[command(name = "upgrade-org")]
    UpgradeNamespace {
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
    },
}

pub async fn run(cmd: OpsCmd, env: &Env) -> eyre::Result<Value> {
    let token = env
        .ops_token
        .as_deref()
        .ok_or_else(|| eyre::eyre!("ops commands need --ops-token"))?;
    let client = &env.client;
    client.use_api_key(token).await;
    let ops = client.ops();
    let key = operator_key(env)?;
    let sign = |message: &[u8]| {
        key.as_ref()
            .map(|k| k.sign(message).to_bytes().to_vec())
            .unwrap_or_default()
    };
    let operator: Option<&OperatorSigner<'_>> = key.is_some().then_some(&sign);
    Ok(match cmd {
        OpsCmd::Status => {
            let mut whole = ops.status(None, None).await?;
            while let Some(next) = whole.next.take() {
                let more = ops.status(Some(&next), None).await?;
                whole.items.extend(more.items);
                whole.next = more.next;
            }
            to_json(&whole)?
        }
        OpsCmd::Cluster => to_json(&ops.cluster().await?)?,
        OpsCmd::Metrics => {
            print!("{}", ops.metrics().await?);
            return Ok(Value::Null);
        }
        OpsCmd::Placement => to_json(&ops.placement().await?)?,
        OpsCmd::AddNode {
            id,
            addr,
            zone,
            role,
            pool,
        } => {
            let pool = (!pool.is_empty()).then_some(pool.as_str());
            decided(
                ops.register_node(id, &addr, Some(&zone), pool, Some(role.wire()), operator)
                    .await,
            )?
        }
        OpsCmd::RemoveNode { id } => {
            // Node removal runs on the system leader.
            let id = id.to_string();
            match ops.remove_node(&id, operator).await {
                Err(e) => match leader_of(&e) {
                    Some(leader) => {
                        let at = env.at(&leader)?;
                        at.use_api_key(token).await;
                        decided(at.ops().remove_node(&id, operator).await)?
                    }
                    None => decided::<()>(Err(e))?,
                },
                Ok(v) => to_json(&v)?,
            }
        }
        OpsCmd::DrainNode { id } => decided(ops.drain_node(&id.to_string(), operator).await)?,
        OpsCmd::Move { context, replicas } => {
            match ops.set_replicas(&context, replicas.clone(), operator).await {
                // Replica moves run on the context's leader.
                Err(e) => match leader_of(&e) {
                    Some(leader) => {
                        let at = env.at(&leader)?;
                        at.use_api_key(token).await;
                        decided(at.ops().set_replicas(&context, replicas, operator).await)?
                    }
                    None => decided::<()>(Err(e))?,
                },
                Ok(v) => to_json(&v)?,
            }
        }
        OpsCmd::Differences => differences(env, client, token).await?,
        OpsCmd::DigestDifference {
            context,
            right,
            none_right: _,
            group,
            index,
            yes,
        } => {
            let app = env.app(&context).await?;
            let known = ops.differences().await?;
            let of = Decision::pick(&known.items, &app, group, index, right)?;
            let stdin = std::io::stdin();
            of.confirm(yes, stdin.is_terminal(), &mut stdin.lock())?;
            let decided_on = ops.digest_difference(
                &app,
                of.item.group,
                of.seen(),
                of.side.map(|(s, _)| s.index),
                of.side.map(|(_, digest)| digest),
                operator,
            );
            decided(decided_on.await)?
        }
        OpsCmd::Backup { all } => to_json(&ops.backup(all.then_some(true)).await?)?,
        OpsCmd::Build {
            context,
            minute,
            founding,
            unproven,
            brought_back,
        } => {
            let from = (founding.as_deref(), brought_back.as_deref());
            let built = build(client, &context, minute, from, unproven).await?;
            notes(&built).for_each(|note| eprintln!("{note}"));
            built
        }
        OpsCmd::Restore {
            context,
            recovery_key_file: Some(key_file),
            recovery_file,
            use_backup_secrets,
            ..
        } => {
            let backups = use_backup_secrets.then_some(true);
            let secret = read_secret(&key_file)?;
            let files = recovery_files(env, client).await?;
            let (name, header) = app_file(files, &context, recovery_file.as_deref())
                .ok_or_else(|| eyre::eyre!("no recovery file of {context} on that node"))?;
            let key = calimero_client::recovery::open_key(&header, &secret)?;
            let recovery = OpsRestoreRequestRecovery {
                file: name,
                key: hex::encode(*key),
            };
            decided(
                ops.restore(
                    &context,
                    OpsRestoreRequest {
                        recovery: Some(recovery),
                        use_backup_secrets: backups,
                        ..Default::default()
                    },
                    operator,
                )
                .await,
            )?
        }
        OpsCmd::Restore {
            context,
            backup,
            use_backup_secrets,
            built,
            unproven,
            ..
        } => {
            // What the node says of its last build; it checks the state itself.
            if let (Some(name), Ok(last)) = (&built, ops.build_status(&context).await) {
                notes_of(name, &last).for_each(|note| eprintln!("{note}"));
            }
            let restore = OpsRestoreRequest {
                backup,
                built,
                unproven: unproven.then_some(true),
                use_backup_secrets: use_backup_secrets.then_some(true),
                ..Default::default()
            };
            decided(ops.restore(&context, restore, operator).await)?
        }
        OpsCmd::BackupKey { public_key: None } => to_json(&ops.backup_key().await?)?,
        OpsCmd::BackupKey {
            public_key: Some(key),
        } => decided(
            ops.set_backup_key(&key.to_ascii_lowercase(), operator)
                .await,
        )?,
        OpsCmd::RecoveryKeygen { out } => {
            let (secret, public) = calimero_client::recovery::new_keypair();
            write_secret(&out, &hex::encode(*secret))?;
            json!({ "publicKey": hex::encode(public), "secretKeyFile": out })
        }
        OpsCmd::Recover { key_file } => {
            use calimero_client::recovery::Kind;
            let secret = read_secret(&key_file)?;
            let files = recovery_files(env, client).await?;
            let open = |name: &str, header: &Header| -> eyre::Result<(String, String)> {
                let key = calimero_client::recovery::open_key(header, &secret)?;
                Ok((name.to_owned(), hex::encode(*key)))
            };
            let (name, header) = files
                .iter()
                .rfind(|(_, h)| h.kind == Kind::System)
                .ok_or_else(|| eyre::eyre!("no system file on that node's recovery disk"))?;
            let (file, key) = open(name, header)?;
            let code = files
                .iter()
                .filter(|(_, h)| h.kind == Kind::Code)
                .map(|(n, h)| open(n, h).map(|(file, key)| OpsRecoverRequestCodeItem { file, key }))
                .collect::<eyre::Result<Vec<_>>>()?;
            to_json(
                &ops.recover(OpsRecoverRequestSystem { file, key }, Some(code))
                    .await?,
            )?
        }
        OpsCmd::Pools => to_json(&ops.pools_get().await?)?,
        OpsCmd::SetPools { pools } => {
            let pools: BTreeMap<String, OpsPoolsSetRequestPoolsValue> =
                serde_json::from_value(json_arg(&pools)?)?;
            decided(ops.pools_set(pools, operator).await)?
        }
        OpsCmd::Prices => to_json(&ops.prices_get().await?)?,
        OpsCmd::SetPrices { table } => {
            let table: OpsPricesSetRequestTable = serde_json::from_value(json_arg(&table)?)?;
            decided(ops.prices_set(table, operator).await)?
        }
        OpsCmd::JointAccounts => to_json(&ops.joint_accounts_get().await?)?,
        OpsCmd::SetJointAccounts { allowed } => {
            decided(ops.joint_accounts_set(allowed, operator).await)?
        }
        OpsCmd::Quotas => to_json(&ops.quotas_get().await?)?,
        OpsCmd::SetQuotas { quotas } => {
            // The body is closed: a key it does not list is refused here,
            // named, rather than dropped and the rest sent.
            let quotas: OpsQuotasSetRequest =
                serde_json::from_value(json_arg(&quotas)?).wrap_err("not a quota change")?;
            decided(ops.quotas_set(quotas, operator).await)?
        }
        OpsCmd::Release { version, withdraw } => {
            decided(ops.release(&version, Some(!withdraw), operator).await)?
        }
        OpsCmd::Outbound {
            package,
            prefixes,
            replace,
        } => decided(
            ops.outbound(
                &package,
                Some(crate::namespace::prefixes(&prefixes)),
                Some(replace),
                operator,
            )
            .await,
        )?,
        OpsCmd::Packages => json!({
            "items": all_pages(|c| async move {
                let p = ops.package_list(c.as_deref(), None).await?;
                Ok((p.items, p.next))
            })
            .await?
        }),
        OpsCmd::Install {
            coords,
            version,
            path,
        } => match (path, coords) {
            (Some(path), _) => to_json(&ops.package_upload(read_file(&path)?).await?)?,
            (None, Some(coords)) => {
                let (package, version) = crate::app::split_coords(&coords, version)?;
                to_json(&ops.package_install(&package, &version).await?)?
            }
            (None, None) => unreachable!("clap requires one"),
        },
        OpsCmd::Uninstall { package, version } => match version {
            Some(v) => to_json(&ops.package_version_uninstall(&package, &v).await?)?,
            None => to_json(&ops.package_uninstall(&package).await?)?,
        },
        OpsCmd::Upgrade {
            context,
            version,
            package,
            service,
            bundle,
            migrate,
            without_restore_point,
        } => {
            let body = OpsUpgradeRequest {
                bundle,
                package,
                version,
                service,
                migrate,
                without_restore_point: without_restore_point.then_some(true),
            };
            decided(ops.upgrade(&context, body, operator).await)?
        }
        OpsCmd::UpgradeNamespace {
            namespace,
            package,
            version,
            group,
            cascade,
            migrate,
            without_restore_point,
        } => {
            let body = OpsOrgUpgradeRequest {
                package,
                version,
                team: group,
                cascade: Some(cascade),
                migrate,
                without_restore_point: without_restore_point.then_some(true),
                confirm: None,
            };
            let mut run = signed(ops.org_upgrade(&namespace, body, operator).await)?;
            while let Some(next) = run.next.take() {
                let more = ops
                    .org_upgrade_status(&namespace, &run.run_id, Some(&next), None)
                    .await?;
                run.items.extend(more.items);
                run.next = more.next;
            }
            to_json(&run)?
        }
    })
}

/// The operator's recovery files on that node, by name, each checked
/// here: the node's signature over its header and the attestation of the key
/// that made it, under this client's trust policy.
async fn recovery_files(env: &Env, client: &Client) -> eyre::Result<Vec<(String, Header)>> {
    let listed = client.ops().recovery_files(Some("operator")).await?;
    let mut out = Vec::new();
    for f in listed.files {
        let name = f.name;
        let signature: [u8; 64] = hex::decode(&f.signature)?
            .try_into()
            .map_err(|_| eyre::eyre!("{name}: the signature is not 64 bytes"))?;
        let header = calimero_client::recovery::verify_header(f.header.as_bytes(), &signature)
            .map_err(|e| eyre::eyre!("{name}: {e}"))?;
        calimero_client::recovery::verify_attestation(&header, &env.trust.policy())
            .await
            .map_err(|e| eyre::eyre!("{name}: not written by an attested node: {e}"))?;
        out.push((name, header));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

/// The recovery file of `app` named `wanted`, else its newest.
fn app_file(
    mut files: Vec<(String, Header)>,
    app: &str,
    wanted: Option<&str>,
) -> Option<(String, Header)> {
    let prefix = format!("app-{app}.");
    files.retain(|(n, _)| wanted.map_or_else(|| n.starts_with(&prefix), |w| n == w));
    calimero_client::recovery::sort_oldest_first(&mut files, |(_, h)| h);
    files.pop()
}

/// A backup key's private half, from the file `ops recovery-keygen` wrote.
fn read_secret(file: &std::path::Path) -> eyre::Result<zeroize::Zeroizing<[u8; 32]>> {
    let text = zeroize::Zeroizing::new(std::fs::read_to_string(file)?);
    let bytes = zeroize::Zeroizing::new(hex::decode(text.trim())?);
    let key: [u8; 32] = bytes
        .as_slice()
        .try_into()
        .map_err(|_| eyre::eyre!("{}: not a 32-byte hex key", file.display()))?;
    Ok(zeroize::Zeroizing::new(key))
}

/// Write a secret to a file of its own, readable by its owner alone.
fn write_secret(file: &std::path::Path, text: &str) -> eyre::Result<()> {
    use std::io::Write;
    let mut options = std::fs::OpenOptions::new();
    let _o = options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _o = options.mode(0o600);
    }
    let mut f = options
        .open(file)
        .map_err(|e| eyre::eyre!("{}: {e} (it is never overwritten)", file.display()))?;
    f.write_all(text.as_bytes())?;
    Ok(())
}

/// The operator's key, from `--operator-key-file` (32-byte seed, hex): it
/// signs the decisions the node asks the operator to sign (`428
/// OPERATOR_SIGNATURE_REQUIRED`, naming the statement).
fn operator_key(env: &Env) -> eyre::Result<Option<SigningKey>> {
    let Some(file) = env.operator_key_file.as_ref() else {
        return Ok(None);
    };
    let seed: [u8; 32] = hex::decode(std::fs::read_to_string(file)?.trim())?
        .try_into()
        .map_err(|_| eyre::eyre!("{}: not a 32-byte hex key", file.display()))?;
    Ok(Some(SigningKey::from_bytes(&seed)))
}

/// The Unix minute of a time: RFC 3339, or Unix seconds.
fn minute_of(time: &str) -> Result<u64, String> {
    let seconds = time.parse::<u64>().or_else(|_| {
        let at = OffsetDateTime::parse(time, &Rfc3339).map_err(|e| {
            format!("neither RFC 3339 (2026-12-24T18:30:00Z) nor Unix seconds: {e}")
        })?;
        u64::try_from(at.unix_timestamp()).map_err(|_| "before 1970".to_owned())
    })?;
    Ok(seconds / 60)
}

/// `minute` as `--minute` takes it.
fn time_of(minute: u64) -> String {
    second_of(minute.saturating_mul(60))
}

fn second_of(seconds: u64) -> String {
    let at = i64::try_from(seconds).ok();
    at.and_then(|at| OffsetDateTime::from_unix_timestamp(at).ok())
        .and_then(|at| at.format(&Rfc3339).ok())
        .unwrap_or_else(|| seconds.to_string())
}

/// How old the last pack that tells of an app may be beside the newest one, in minutes: a node's
/// packs name each app it backs up every ten.
const TOLD_WITHIN: u64 = 30;
/// How often a build is asked after, once its request got no answer.
const BUILD_POLL: Duration = Duration::from_secs(2);
/// How many of these in a row may go unanswered.
const BUILD_POLLS_LOST: u32 = 30;

/// Builds the state of `minute` and waits for it, however long that takes.
async fn build(
    client: &Client,
    context: &str,
    minute: u64,
    (founding, brought_back): (Option<&str>, Option<&str>),
    unproven: bool,
) -> eyre::Result<Value> {
    let ops = client.ops();
    let before = match ops.build_status(context).await {
        Err(e) if e.code() == Some("NOT_FOUND") => None,
        last => Some(last?),
    };
    let unproven = unproven.then_some(true);
    let asked = ops.build(context, minute, founding, unproven, brought_back);
    match asked.await {
        Ok(built) => to_json(&built),
        Err(e) if e.code().is_some() => Err(not_built(&e.to_string(), e.details())),
        // A request takes only so long; the build goes on without it.
        Err(e) => match ended(before.as_ref(), minute, BUILD_POLL, || {
            ops.build_status(context)
        })
        .await?
        {
            Some(how) => how,
            None => Err(e.into()),
        },
    }
}

/// How the build of `minute` that began after `before` ended, by what `ask` answers;
/// `None`: none began.
///
/// # Errors
/// The node does not say, or it built something else meanwhile: how this one ended is not known.
async fn ended<F>(
    before: Option<&BuildStatus>,
    minute: u64,
    every: Duration,
    ask: impl Fn() -> F,
) -> eyre::Result<Option<eyre::Result<Value>>>
where
    F: Future<Output = calimero_client::Result<BuildStatus>>,
{
    let (mut ours, mut lost) = (None, 0);
    loop {
        let last = match ask().await {
            // A connection that breaks off says no more of the build than one that is refused.
            Err(e) if (e.is_unavailable() || e.code().is_none()) && lost < BUILD_POLLS_LOST => {
                lost += 1;
                tokio::time::sleep(every).await;
                continue;
            }
            last => last?,
        };
        lost = 0;
        let began = last.started_at;
        // Times are whole seconds: one that began in the same second ended otherwise.
        let is_same = |b: &&BuildStatus| {
            let ended = (b.minute, b.ended_at) == (last.minute, last.ended_at);
            b.started_at == began && (b.running || ended)
        };
        if before.filter(is_same).is_some() {
            return Ok(None);
        }
        if last.minute != minute || *ours.get_or_insert(began) != began {
            eyre::bail!(
                "the node was asked for another state of this app meanwhile, that of {}: how this \
                 build ended is not known, so ask for it again",
                time_of(last.minute)
            );
        }
        if let Some(built) = &last.built {
            return Ok(Some(to_json(built)));
        }
        if let Some(why) = &last.error {
            let text = format!("{}: {}", why.error, why.message);
            return Ok(Some(Err(not_built(&text, why.details.as_ref()))));
        }
        tokio::time::sleep(every).await;
    }
}

/// What to know of a state that was `built` before it is restored.
fn notes(built: &Value) -> impl Iterator<Item = String> {
    let unchecked = built["segmentsUnchecked"] == true;
    let unchecked = unchecked.then(|| {
        "note: the build's time was over before it looked for the segments of the state's files"
            .to_owned()
    });
    [
        not_whole(built),
        without_packs(built),
        told_until(built),
        unchecked,
    ]
    .into_iter()
    .flatten()
}

/// The same for the state `name`, if it is what the `last` build came to.
fn notes_of(name: &str, last: &BuildStatus) -> impl Iterator<Item = String> {
    let built = last.built.as_ref().filter(|built| built.name == name);
    let built = built.and_then(|built| to_json(built).ok());
    built.into_iter().flat_map(|built| notes(&built))
}

/// What a state that was `built` may lack of its minute, if anything.
fn not_whole(built: &Value) -> Option<String> {
    let as_of = built["asOf"].as_u64()?;
    let minute = built["minute"].as_u64()?;
    let whole = as_of / 60 > minute;
    let lacks = if as_of / 60 < minute {
        "may hold nothing of the minute itself"
    } else {
        "may lack what came after that in the minute"
    };
    let later = built["laterIndex"].as_u64();
    let later = later.map(|last| format!("; the app had entry {last} by then, and it lacks that"));
    (!whole || later.is_some()).then(|| {
        format!(
            "note: the state holds everything up to {}, and {lacks}{}",
            second_of(as_of),
            later.unwrap_or_default()
        )
    })
}

/// Up to when the packs tell of the app, where the newest pack is of long after that.
fn told_until(built: &Value) -> Option<String> {
    let newest = built["newestMinute"].as_u64()?;
    let by_node = built["namedUntil"].as_object()?;
    let last = by_node.values().filter_map(Value::as_u64).max()?;
    (newest.saturating_sub(last) > TOLD_WITHIN).then(|| {
        format!(
            "note: the packs at hand tell of the app up to {}, and the newest is of {}: what was \
             found about the app after that is not known here",
            time_of(last),
            time_of(newest)
        )
    })
}

/// Which voters' packs of the minute were not at hand, if any, for a state that was `built`.
fn without_packs(built: &Value) -> Option<String> {
    let nodes = |of: &str| built[of].as_array().map(Vec::as_slice).unwrap_or_default();
    let packs = nodes("packsFrom");
    let missing = nodes("voters").iter().filter(|node| !packs.contains(node));
    let missing: Vec<_> = missing.map(ToString::to_string).collect();
    (!missing.is_empty()).then(|| {
        format!(
            "note: no pack of node {} was at hand for that minute, which may have ended after the \
             last entry built here",
            missing.join(", ")
        )
    })
}

/// Why nothing was built, and the nearest minutes to ask for instead.
fn not_built(why: &str, details: Option<&Value>) -> eyre::Report {
    let near = |side: &str| details?["nearest"][side].as_u64().map(time_of);
    match (near("before"), near("after")) {
        (None, None) => eyre::eyre!("{why}"),
        (before, after) => {
            let near: Vec<_> = before.into_iter().chain(after).collect();
            eyre::eyre!(
                "{why}\nto be had instead: --minute {}",
                near.join(" or --minute ")
            )
        }
    }
}

/// `GET /ops/differences` of every replica node in one answer: the open differences, those only one
/// node has, and the instances each leader has not compared. `unanswered`: the nodes that did not
/// say, whose leaders' instances are missing from `notCompared`.
async fn differences(env: &Env, client: &Client, token: &str) -> eyre::Result<Value> {
    let ops = client.ops();
    let whole = ops.differences().await?;
    let mut items = shown_by(whole.node, &whole.items, false)?;
    let nodes = ops.status(None, Some(1)).await?.nodes;
    let mut unanswered = Vec::new();
    let mut not_compared = led_by(whole.node, &whole.not_compared)?;
    for node in nodes {
        if node.id == whole.node || !matches!(node.role, calimero_client::types::NodeRole::Replica)
        {
            continue;
        }
        let asked = async {
            let at = env.at(&node.addr)?;
            at.use_api_key(token).await;
            eyre::Ok(at.ops().differences().await?)
        };
        match asked.await {
            Ok(there) => {
                items.extend(shown_by(there.node, &there.items, true)?);
                not_compared.extend(led_by(there.node, &there.not_compared)?);
            }
            Err(e) => unanswered.push(json!({ "node": node.id, "error": e.to_string() })),
        }
    }
    Ok(json!({
        "fresh": whole.fresh, "recorded": whole.recorded, "items": items,
        "notCompared": not_compared, "unanswered": unanswered,
    }))
}

/// `items` as `node` answers them, those only it has with its id: the node to decide at once the
/// app left that group. `only`: leave out what every node shows.
fn shown_by(node: u64, items: &[OpenDifference], only: bool) -> eyre::Result<Vec<Value>> {
    let shown = |item: &OpenDifference| {
        let mut shown = to_json(item)?;
        if !item.logged {
            shown["node"] = json!(node);
        }
        Ok(shown)
    };
    let items = items.iter().filter(|i| !(only && i.logged));
    items.map(shown).collect()
}

/// Each of `apps` with the node that leads it.
fn led_by(leader: u64, apps: &[AppNotCompared]) -> eyre::Result<Vec<Value>> {
    let with = |app| {
        let mut app = to_json(app)?;
        app["leader"] = json!(leader);
        Ok(app)
    };
    apps.iter().map(with).collect()
}

/// What `ops digest-difference` is about to sign.
#[derive(Debug)]
struct Decision<'a> {
    item: &'a OpenDifference,
    /// The sighting decided on and the digest that was right; none: no replica was right.
    side: Option<(&'a DifferenceSighting, &'a str)>,
}

impl<'a> Decision<'a> {
    /// The one difference of `app` that the arguments name; more than one is refused, not guessed.
    fn pick(
        items: &'a [OpenDifference],
        app: &str,
        group: Option<u64>,
        index: Option<u64>,
        right: Option<u64>,
    ) -> eyre::Result<Self> {
        // One only the asked node has is decided there, whole, once the app left its group.
        let can = |i: &&OpenDifference| i.logged || right.is_none() && !i.current;
        let of_app = items.iter().filter(|i| i.app == app).filter(can);
        let mut found: Vec<Self> = Vec::new();
        for item in of_app.filter(|i| group.is_none_or(|g| g == i.group)) {
            let Some(right) = right else {
                found.push(Self { item, side: None });
                continue;
            };
            for s in item
                .sightings
                .iter()
                .filter(|s| index.is_none_or(|i| i == s.index))
            {
                let side = s.sides.iter().find(|side| side.nodes.contains(&right));
                let side = side.map(|side| (s, side.digest.as_str()));
                found.extend(side.map(|side| Self {
                    item,
                    side: Some(side),
                }));
            }
        }
        let one = found.pop().ok_or_else(|| {
            eyre::eyre!("no such difference of {app} waits for a decision: see `ops differences`")
        })?;
        if found.is_empty() {
            return Ok(one);
        }
        found.push(one);
        let each: Vec<String> = found.iter().map(ToString::to_string).collect();
        eyre::bail!(
            "more than one difference of {app}: name one with --raft or --index, and look again \
             after each decision\n{}",
            each.join("\n")
        )
    }

    fn seen(&self) -> &str {
        self.side.map_or(&self.item.seen, |(s, _)| &s.seen)
    }

    /// Show it, and go on only with `yes` or a yes typed at the `terminal`.
    fn confirm(
        &self,
        yes: bool,
        terminal: bool,
        input: &mut impl std::io::BufRead,
    ) -> eyre::Result<()> {
        eprintln!("{self}");
        if yes {
            return Ok(());
        }
        eyre::ensure!(
            terminal,
            "nothing signed: pass --yes to decide without being asked"
        );
        eprint!("Sign this decision? [y/N] ");
        std::io::stderr().flush()?;
        let mut said = String::new();
        let _n = input.read_line(&mut said)?;
        eyre::ensure!(matches!(said.trim(), "y" | "Y" | "yes"), "nothing signed");
        Ok(())
    }
}

impl std::fmt::Display for Decision<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let item = self.item;
        write!(f, "instance {} Raft group {}", item.app, item.group)?;
        if self.side.is_none() && !item.sightings.is_empty() {
            write!(f, ": no replica was right")?;
        }
        if self.side.is_none() && item.full {
            let by: Vec<u64> = item.full_by.iter().map(|r| r.node).collect();
            write!(
                f,
                "\n  signed off: it differed more often than shown, by nodes {by:?}"
            )?;
        }
        let decided = |s: &&DifferenceSighting| self.side.is_none_or(|(d, _)| d.seen == s.seen);
        for s in item.sightings.iter().filter(decided) {
            write!(f, "\n  index {}", s.index)?;
            for side in &s.sides {
                let right = self.side.is_some_and(|(_, digest)| digest == side.digest);
                let says = if right { "right" } else { "wrong" };
                write!(
                    f,
                    "\n    {says}: nodes {:?} digest {}",
                    side.nodes, side.digest
                )?;
            }
            let by: Vec<u64> = s.reported.iter().map(|r| r.node).collect();
            if s.confirmed.is_empty() {
                write!(
                    f,
                    "\n    only the word of nodes {by:?}: this settles no node, and one that still \
                     differs is shown again"
                )?;
            } else {
                let own = &s.confirmed;
                write!(
                    f,
                    "\n    reported by nodes {by:?}, nodes {own:?} confirmed their own"
                )?;
            }
        }
        Ok(())
    }
}

/// An operator decision's answer; asked for the operator's signature without
/// a key to give it, says how to give one.
fn decided<T: Serialize>(out: Result<T, calimero_client::Error>) -> eyre::Result<Value> {
    to_json(&signed(out)?)
}

/// [`decided`], keeping the answer typed.
fn signed<T>(out: Result<T, calimero_client::Error>) -> eyre::Result<T> {
    match out {
        Err(e) if e.code() == Some("OPERATOR_SIGNATURE_REQUIRED") => Err(eyre::eyre!(
            "{e}: pass --operator-key-file (the operator's Ed25519 key)"
        )),
        other => Ok(other?),
    }
}

/// The leader a `421 NOT_LEADER` names, if `e` is one.
fn leader_of(e: &calimero_client::Error) -> Option<String> {
    if e.code() != Some("NOT_LEADER") {
        return None;
    }
    e.details()?["leaderUrl"].as_str().map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two open differences of `a` in group 5 and one of its earlier group 2, one of `b`, and one
    /// of `a` that only one node has.
    fn open() -> Vec<OpenDifference> {
        let sighting = |index: u64, seen: &str, right: &[u64], wrong: &[u64]| {
            json!({ "index": index, "seen": seen, "reported": [{ "node": 1, "at": "" }],
                "confirmed": if index == 30 { vec![] } else { vec![2] }, "sides": [
                { "digest": "aa", "nodes": right }, { "digest": "bb", "nodes": wrong } ] })
        };
        let item = |app: &str, group: u64, logged: bool, sightings: Vec<Value>| {
            json!({ "app": app, "group": group, "current": group == 5, "logged": logged,
                "full": false, "fullBy": [], "seen": format!("all-{group}"), "sightings": sightings })
        };
        let items = json!([
            item(
                "a",
                5,
                true,
                vec![
                    sighting(9, "s9", &[1, 2], &[3]),
                    sighting(30, "s30", &[1], &[2])
                ]
            ),
            item("a", 2, true, vec![sighting(7, "s7", &[4], &[5])]),
            item("b", 8, true, vec![sighting(9, "b9", &[3], &[1])]),
            item("a", 6, false, vec![sighting(4, "s4", &[6], &[7])]),
        ]);
        serde_json::from_value(items).unwrap()
    }

    /// A decision is on the one difference its arguments name: the side the node was on there, or
    /// a whole group's. None and several are refused.
    #[test]
    fn a_decision_names_exactly_one_difference() {
        let items = open();
        let pick = |group, index, right| {
            Decision::pick(&items, "a", group, index, right)
                .map(|d| {
                    (
                        d.item.group,
                        d.seen().to_owned(),
                        d.side.map(|(_, g)| g.to_owned()),
                    )
                })
                .map_err(|e| e.to_string())
        };
        let right =
            |group, seen: &str, digest: &str| Ok((group, seen.to_owned(), Some(digest.to_owned())));
        assert_eq!(pick(None, None, Some(3)), right(5, "s9", "bb"));
        assert_eq!(pick(None, Some(30), Some(1)), right(5, "s30", "aa"));
        assert_eq!(pick(None, None, Some(5)), right(2, "s7", "bb"));
        assert_eq!(pick(Some(2), None, None), Ok((2, "all-2".to_owned(), None)));
        for several in [pick(None, None, Some(1)), pick(None, None, None)] {
            assert!(several.unwrap_err().contains("more than one difference"));
        }
        assert_eq!(pick(Some(6), None, None), Ok((6, "all-6".to_owned(), None)));
        for none in [pick(None, None, Some(6)), pick(Some(5), Some(9), Some(4))] {
            assert!(none.unwrap_err().contains("no such difference"));
        }
    }

    /// What is asked for shows the index and every side with its nodes, and without a terminal
    /// nothing is signed unless `--yes` says so.
    #[test]
    fn a_decision_is_shown_and_needs_a_yes() {
        let items = open();
        let one = Decision::pick(&items, "a", None, Some(9), Some(1)).unwrap();
        let shown = "instance a Raft group 5\n  index 9\n    right: nodes [1, 2] digest aa\n    \
                     wrong: nodes [3] digest bb\n    reported by nodes [1], nodes [2] confirmed their \
                     own";
        assert_eq!(one.to_string(), shown);
        let whole = Decision::pick(&items, "a", Some(5), None, None).unwrap();
        let shown = whole.to_string();
        assert!(shown.contains("no replica was right"), "{shown}");
        assert!(
            shown.contains("index 9") && shown.contains("index 30"),
            "{shown}"
        );
        assert!(!shown.contains("right: nodes"), "{shown}");
        assert_eq!(shown.matches("only the word").count(), 1, "{shown}");
        let confirm = |yes, terminal, mut said: &[u8]| {
            let signs = one.confirm(yes, terminal, &mut said);
            signs.map_err(|e| e.to_string())
        };
        assert_eq!(confirm(true, false, b""), Ok(()));
        let refused = confirm(false, false, b"y\n").unwrap_err();
        assert!(refused.contains("pass --yes"), "{refused}");
        assert_eq!(confirm(false, true, b"y\n"), Ok(()));
        for no in [&b"n\n"[..], b"\n", b""] {
            assert_eq!(confirm(false, true, no), Err("nothing signed".to_owned()));
        }
        let mut full = items[2].clone();
        full.sightings.clear();
        full.full = true;
        full.full_by = serde_json::from_value(json!([{ "node": 4, "at": "" }])).unwrap();
        let full = [full];
        let off = Decision::pick(&full, "b", None, None, None).unwrap();
        let shown = "instance b Raft group 8\n  signed off: it differed more often than shown, by \
                     nodes [4]";
        assert_eq!(off.to_string(), shown);
    }

    /// Those only one node has name it, and from another node's answer only those are taken.
    #[test]
    fn a_difference_only_one_node_has_names_it() {
        let nodes = |only| -> Vec<Value> {
            let shown = shown_by(4, &open(), only).unwrap();
            shown.iter().map(|i| i["node"].clone()).collect()
        };
        assert_eq!(nodes(true), [json!(4)]);
        assert_eq!(
            nodes(false),
            [Value::Null, Value::Null, Value::Null, json!(4)]
        );
    }

    /// A listed recovery file of `app`, by what `ops restore` picks one by.
    fn listed(app: &str, group: u64, index: u64, written_at: u64) -> (String, Header) {
        let header = json!({
            "format": 1, "kind": "app", "holder": { "kind": "operator" }, "cluster": "test",
            "app": app, "group": group, "index": index, "writtenAt": written_at, "merod": "",
            "release": "", "node": 1, "recipient": "", "enc": "", "wrappedKey": "", "size": 0,
            "sha256": "", "bodyBytes": 0, "bodySha256": "", "signingKey": "", "attestation": null,
        });
        let name = format!("app-{app}.{index:020}.0.crb");
        (name, serde_json::from_value(header).unwrap())
    }

    #[test]
    fn a_restore_takes_the_newest_file_of_the_group_written_last() {
        let files = [
            listed("a", 3, 90, 100),
            listed("a", 5, 7, 200),
            listed("a", 5, 8, 150),
            listed("ab", 9, 99, 900),
        ];
        let taken = |app, wanted| app_file(files.to_vec(), app, wanted).map(|(n, _)| n);
        assert_eq!(taken("a", None).as_ref(), Some(&files[2].0));
        assert_eq!(taken("a", Some(&*files[0].0)).as_ref(), Some(&files[0].0));
        assert_eq!(taken("c", None), None);
    }

    #[test]
    fn a_minute_is_named_by_any_time_in_it() {
        assert_eq!(minute_of("1798137000"), Ok(29_968_950));
        assert_eq!(minute_of("2026-12-24T18:30:00Z"), Ok(29_968_950));
        assert_eq!(minute_of("2026-12-24T19:30:59.9+01:00"), Ok(29_968_950));
        assert_eq!(time_of(29_968_950), "2026-12-24T18:30:00Z");
        for bad in ["yesterday", "2026-12-24", "-60", "1969-12-31T23:59:00Z"] {
            assert!(minute_of(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_refused_minute_names_the_times_to_ask_for_instead() {
        let near = |before: Value, after: Value| {
            let details = json!({ "nearest": { "before": before, "after": after } });
            not_built("X: why", Some(&details)).to_string()
        };
        assert_eq!(
            near(json!(29_968_949), json!(29_968_951)),
            "X: why\nto be had instead: --minute 2026-12-24T18:29:00Z or --minute 2026-12-24T18:31:00Z"
        );
        assert_eq!(near(json!(null), json!(null)), "X: why");
        assert_eq!(not_built("X: why", None).to_string(), "X: why");
    }

    #[test]
    fn a_state_that_may_lack_the_end_of_its_minute_says_so() {
        let note = |as_of: u64, later: Option<u64>| {
            not_whole(&json!({ "minute": 29_968_950, "asOf": as_of, "laterIndex": later }))
        };
        let end = 29_968_951 * 60;
        assert_eq!(note(end, None), None);
        let short = note(end - 1, None).unwrap();
        assert!(
            short.contains("up to 2026-12-24T18:30:59Z, and may lack"),
            "{short}"
        );
        assert!(note(end - 9, Some(20))
            .unwrap()
            .contains("had entry 20 by then"));
        // The first second of the minute is of it.
        for (as_of, nothing) in [(end - 60, false), (end - 61, true)] {
            let said = note(as_of, None).unwrap();
            assert_eq!(said.contains("may hold nothing of the minute"), nothing);
        }
    }

    #[test]
    fn packs_that_tell_no_more_of_the_app_are_said() {
        let note = |newest: u64| {
            told_until(&json!({ "newestMinute": newest, "namedUntil": { "1": 50, "2": 100 } }))
        };
        assert_eq!(note(130), None);
        let said = note(131).unwrap();
        assert!(said.contains("up to 1970-01-01T01:40:00Z"), "{said}");
        assert_eq!(notes(&json!({ "segmentsUnchecked": true })).count(), 1);
    }

    #[test]
    fn the_voters_without_a_pack_at_hand_are_named() {
        let note = |packs: &[u64], voters: &[u64]| {
            without_packs(&json!({ "packsFrom": packs, "voters": voters }))
        };
        let missing = note(&[1], &[1, 2, 3]).unwrap();
        assert!(missing.contains("no pack of node 2, 3 was"), "{missing}");
        assert_eq!(note(&[1, 2, 3], &[1, 2, 3]), None);
        assert_eq!(note(&[1], &[]), None);
    }

    #[tokio::test]
    async fn a_build_that_got_no_answer_is_asked_after_until_it_ends() {
        let said = |started_at: u64, more: Value| {
            let mut said = json!({ "running": true, "minute": 1, "startedAt": started_at });
            let more = more.as_object().unwrap().clone();
            said.as_object_mut().unwrap().extend(more);
            serde_json::from_value::<BuildStatus>(said).unwrap()
        };
        let state = json!({
            "name": "n", "sha256": "s", "minute": 1, "founding": "f", "group": 5, "term": 1,
            "index": 9, "at": 70, "asOf": 100, "proven": true, "newestMinute": 2, "namedUntil": { "1": 2 }, "holeAfter": false,
            "packsFrom": [1], "voters": [1, 2, 3], "unread": [], "moreUnread": 0,
            "missingSegments": [], "moreMissing": 0,
        });
        let error = json!({
            "status": 409, "error": "BACKUP_GAP", "message": "why",
            "details": { "nearest": { "before": 0, "after": null } },
        });
        let api = |status, code: &str| {
            let (code, message, details) = (code.to_owned(), "x".to_owned(), Value::Null);
            calimero_client::Error::Api {
                status,
                code,
                message,
                details,
            }
        };
        let hear = async |answers: Vec<calimero_client::Result<BuildStatus>>| {
            let left = std::cell::RefCell::new(answers.into_iter());
            let next = || std::future::ready(left.borrow_mut().next().expect("asked too often"));
            let before = said(7, json!({ "running": false, "endedAt": 7 }));
            ended(Some(&before), 1, Duration::ZERO, next).await
        };
        let ask = async |answers: Vec<BuildStatus>| {
            hear(answers.into_iter().map(Ok).collect()).await.unwrap()
        };
        let runs = || said(8, json!({}));
        let built = said(8, json!({ "running": false, "built": state }));
        let ended = ask(vec![runs(), runs(), built.clone()]).await;
        assert_eq!(ended.unwrap().unwrap()["name"], "n");
        let failed = said(8, json!({ "running": false, "error": error }));
        // A restore repeats what the build said of that state, and of no other.
        assert_eq!(notes_of("n", &built).count(), 2);
        assert_eq!(notes_of("other", &built).count(), 0);
        assert_eq!(notes_of("n", &failed).count(), 0);
        let ended = ask(vec![runs(), failed]).await.unwrap().unwrap_err();
        let expected = "BACKUP_GAP: why\nto be had instead: --minute 1970-01-01T00:00:00Z";
        assert_eq!(ended.to_string(), expected);
        // The one before: none began since.
        let before = said(7, json!({ "running": false, "endedAt": 7 }));
        assert!(ask(vec![before]).await.is_none());
        // One that began in the same second is told apart from it.
        let built = said(7, json!({ "running": false, "endedAt": 8, "built": state }));
        let ended = ask(vec![said(7, json!({})), built]).await;
        assert_eq!(ended.unwrap().unwrap()["name"], "n");

        // Another caller's, of another minute or the same one, is not taken for this one.
        let built = |at, minute: u64| {
            said(
                at,
                json!({ "running": false, "minute": minute, "built": state }),
            )
        };
        for other in [vec![built(9, 2)], vec![runs(), built(9, 1)]] {
            let e = hear(other.into_iter().map(Ok).collect()).await.unwrap_err();
            let e = e.to_string();
            assert!(e.contains("how this build ended is not known"), "{e}");
        }
        // A node that does not answer for a while is asked again, and one that refuses is not.
        let away = || api(503, "UNAVAILABLE");
        let reset = calimero_client::Error::Transport(eyre::eyre!("connection reset"));
        let heard = hear(vec![Err(away()), Ok(runs()), Err(reset), Ok(built(8, 1))]).await;
        assert_eq!(heard.unwrap().unwrap().unwrap()["name"], "n");
        assert!(hear(vec![Err(api(403, "FORBIDDEN"))]).await.is_err());
        let mut all = Vec::new();
        for _poll in 0..=BUILD_POLLS_LOST {
            all.push(Err(away()));
        }
        assert!(hear(all).await.is_err());
    }
}
