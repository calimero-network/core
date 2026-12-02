//! Restoring an app from its sealed backup (`POST /ops/apps/{app}/restore`,
//! `crate::backup`).
//!
//! The log records the operator's decision (`SystemCmd::RestoreApp`): the app
//! moves to a new group, on the bundle the backup's state runs, with this node,
//! which holds the backup, as its seed and first replica. The seed then
//!
//! 1. forms the new group alone (`ensure_app_group` names only the seed as a
//!    voter while the restore is under way) and leads it;
//! 2. replaces the group's empty state with the backup's rows, sealed again
//!    for the new group (`calimero_log::Group::replace_state`);
//! 3. appends `componentRestored`, so the new group's run ids continue past
//!    every term the restored state carries (`ComponentHead::id_term_base`);
//! 4. builds a snapshot through that entry and purges its log through it, so
//!    a replica added from now on can only catch up from that snapshot;
//! 5. hands the others the bundle and blobs, adds them as learners and makes
//!    them voters, as a move does;
//! 6. records `FinishRestore`, and the app takes calls again.
//!
//! The old group is stopped on every replica once the directory names the new
//! one (`Node::reconcile`), so nothing written to the old group after the
//! backup survives: the restore is a rollback of that app to the backup, which
//! is why it is the operator's signed decision. A seed that stops half way
//! leaves the restore under way (calls answer `409 APP_RESTORING`); sending
//! the restore again starts over in a newer group.
//!
//! A cluster is founded again from its backups the same way, one level up
//! ([`Node::refound`], `merod run --bootstrap --restore-from DIR`): the
//! founder takes the cluster's own K_c from the copy kept for its release
//! (`backup::cluster_key_from`), forms the system group alone, seeds it with
//! the newest system backup, made the state of the new fleet
//! (`system::refound`), snapshots and purges its log, and the other nodes join
//! as registered learners, catching up from that snapshot. Every app then
//! waits for its own backup (`PendingRestore::AWAITING_BACKUP`).

use std::collections::BTreeSet;
use std::time::Duration;

use calimero_log::{Group, GroupId, NodeId};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tracing::info;
use zeroize::Zeroizing;

use super::{Node, SYSTEM_GROUP};
use crate::app::AppMachine;
use crate::backup::Found;
use crate::component::ComponentCmd;
use crate::error::ApiError;
use crate::system::{normalize_addr, SystemCmd, SystemState};
use crate::types::{AppRecord, NodeRecord, NodeRole};

/// How long the seed waits for its new group to elect it, for a snapshot and
/// for the purge.
pub const SEED_WAIT: Duration = Duration::from_secs(30);

/// How long the seed waits for each other replica to catch up as a learner.
pub const JOIN_WAIT: Duration = Duration::from_secs(120);

/// What a call or view of an app under restore answers.
pub const APP_RESTORING: &str = "APP_RESTORING";

impl Node {
    /// `409 APP_RESTORING` while `app` is being restored: its new group holds
    /// the backup on the seed alone, or not yet. Judged on fresh system state,
    /// so a node that has not applied the restore's end yet does not refuse.
    pub(crate) async fn refuse_while_restoring(&self, app: &AppRecord) -> Result<(), ApiError> {
        if app.restore.is_none() {
            return Ok(());
        }
        let _caught_up = self.sys_fresh().await;
        if self.sys(|s| s.apps.get(&app.app_id).is_none_or(|a| a.restore.is_none())) {
            return Ok(());
        }
        Err(ApiError::new(
            409,
            APP_RESTORING,
            "this app is being restored from a backup; retry once the restore answers",
        ))
    }
}

/// The bundle and compute component the backed-up state runs, read from its
/// head; reading it opens every frame and row of the backup, so a backup that
/// does not open under this cluster's key, or is cut short, is refused here.
pub(crate) fn backup_code(
    cluster_key: &[u8; 32],
    found: &Found,
) -> Result<(String, Option<String>), crate::backup::BackupError> {
    let bad = |e: &dyn std::fmt::Display| crate::backup::BackupError::Bad(e.to_string());
    let mut head = None;
    calimero_log::read_snapshot_file(
        cluster_key,
        found.group,
        &found.snapshot_id,
        &found.path,
        |key, value| {
            if key == crate::app::rows::HEAD {
                head = Some(value.to_vec());
            }
            Ok(())
        },
    )
    .map_err(|e| bad(&format!("the backup does not open on this cluster: {e:#}")))?;
    let head = head.ok_or_else(|| bad(&"the backup holds no app state"))?;
    let (bundle, compute) = crate::app::backup_code(&head).map_err(|e| bad(&e))?;
    let bundle = bundle.ok_or_else(|| bad(&"the backed-up app never ran a bundle"))?;
    Ok((bundle, compute))
}

/// How long the founder waits for a node of the cluster backed up to answer
/// at its old address, before founding the cluster again.
pub const OLD_NODE_PROBE: Duration = Duration::from_secs(3);

/// The system state a system backup holds: its in-memory machine's checkpoint.
fn system_state_of(cluster_key: &[u8; 32], found: &Found) -> eyre::Result<SystemState> {
    state_of_group(cluster_key, found, SYSTEM_GROUP)
}

/// The state a backup of system-family group `group` (the system group, or a
/// session group) holds: its in-memory machine's checkpoint.
fn state_of_group(cluster_key: &[u8; 32], found: &Found, group: u64) -> eyre::Result<SystemState> {
    if found.group != group {
        eyre::bail!("{} is not a backup of group {group}", found.name);
    }
    let mut data = None;
    calimero_log::read_snapshot_file(
        cluster_key,
        found.group,
        &found.snapshot_id,
        &found.path,
        |key, value| {
            if key == calimero_log::machine::CHECKPOINT_KEY {
                data = Some(value.to_vec());
            }
            Ok(())
        },
    )?;
    let data = data.ok_or_else(|| eyre::eyre!("{} holds no system state", found.name))?;
    Ok(crate::stored::read(&data)?)
}

/// Refuse a system backup an earlier release than the sharded system group wrote: it holds
/// organizations no tenant group holds, which no group of this release serves (their every
/// write would wait and be refused as on the wrong shard). 1.0.0-rc.40 is a hard cutover
/// ([Format versions](https://calimero-network.github.io/core/protocol/storage/#format-versions)).
fn refuse_unsharded(state: &SystemState) -> eyre::Result<()> {
    let unsharded = state
        .orgs
        .keys()
        .filter(|o| !state.tenant_groups.contains_key(*o))
        .count();
    if unsharded > 0 {
        eyre::bail!(
            "the system backup holds {unsharded} organization(s) with no tenant group: an earlier \
             release than 1.0.0-rc.40 wrote it, before the system group was sharded (a hard \
             cutover), and this release does not read it; recreate the cluster"
        );
    }
    Ok(())
}

impl Node {
    /// On the founder of a cluster founded again (`--bootstrap
    /// --restore-from DIR`), while its system state is empty: seed the system
    /// group, which it is the only member of, with the newest system backup in
    /// `DIR`, made the state of this fleet (`system::refound`), and make that
    /// the only way the other nodes catch up.
    ///
    /// Refused, leaving the state empty, when the backup is not this
    /// release's to read, when it names another governance or operator key
    /// than this node's configuration (the node attests its governance), or
    /// while a replica node of the cluster backed up still answers at an
    /// address the new fleet does not reuse: two live clusters must never
    /// share one K_c.
    pub(crate) async fn refound(&self) -> eyre::Result<()> {
        let Some(dir) = self.config.restore_from.clone() else {
            return Ok(());
        };
        let key = self.cluster_key;
        let found =
            super::off_workers(|| crate::backup::find(&dir, &key, crate::backup::SYSTEM, None))?;
        found.check_release(env!("CARGO_PKG_VERSION"))?;
        let mut state = super::off_workers(|| system_state_of(&key, &found))?;
        refuse_unsharded(&state)?;
        // The sessions the session groups held, folded into root's state: each
        // moves back into its group on its first refresh.
        for k in 0..crate::system::shard::SESSION_SHARDS {
            let subject = crate::backup::session_subject(k);
            let group = crate::system::shard::session_group(k);
            let Ok(session) = super::off_workers(|| {
                crate::backup::find(&dir, &key, &subject, None)
                    .map_err(|e| eyre::eyre!("{e}"))
                    .and_then(|f| state_of_group(&key, &f, group))
            }) else {
                continue;
            };
            crate::system::fold_sessions(&mut state, &session);
        }
        // Each tenant group's pending invites and used proofs, put back once
        // the new fleet has seeded it (`Node::restore_tenant`).
        let tenants: Vec<(String, u64)> = state
            .tenant_groups
            .iter()
            .map(|(o, g)| (o.clone(), *g))
            .collect();
        for (org, group) in tenants {
            let subject = crate::backup::tenant_subject(&org);
            let Ok(tenant) = super::off_workers(|| {
                crate::backup::find(&dir, &key, &subject, None)
                    .map_err(|e| eyre::eyre!("{e}"))
                    .and_then(|f| state_of_group(&key, &f, group))
            }) else {
                continue;
            };
            let invites: Vec<(String, crate::types::Invite)> = tenant
                .invites
                .into_iter()
                .filter(|(_, i)| i.org == org)
                .collect();
            let used: Vec<String> = tenant.used_proofs.into_iter().collect();
            if !invites.is_empty() || !used.is_empty() {
                let _prev = self
                    .tenant_restores
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .insert(org, (invites, used));
            }
        }
        self.check_same_deployment(&state)?;
        self.refuse_while_old_nodes_answer(&state).await?;
        let code = super::off_workers(|| crate::backup::code(&dir, &key))?;
        for (hash, bytes) in code {
            self.disk().put_blob(&hash, &bytes)?;
        }
        let (apps, accounts) = self.seed_system(state).await?;
        info!(
            backup = %found.name,
            index = found.index,
            apps,
            accounts,
            "founded the cluster again from its system backup; restore each app from its own"
        );
        Ok(())
    }

    /// The state's governance and operator key are this founder's: the
    /// node attests its governance, and the operator key is who may restore.
    fn check_same_deployment(&self, state: &SystemState) -> eyre::Result<()> {
        if state.governance.clone().unwrap_or_default() != self.config.governance {
            eyre::bail!(
                "the backed-up cluster was deployed with governance {:?}; start the founder with \
                 the same flags",
                state.governance.clone().unwrap_or_default()
            );
        }
        let operator = self.operator_key().map(|k| k.key);
        if state.operator_key.as_ref().map(|k| &k.key) != operator.as_ref() {
            eyre::bail!(
                "the backed-up cluster's operator key is {:?}; start the founder with that \
                 --operator-key",
                state.operator_key.as_ref().map(|k| &k.key)
            );
        }
        Ok(())
    }

    /// Seed the system group, which this founder is the only member of, with
    /// `state` made the state of this fleet (`system::refound`), and make
    /// that the only way the other nodes catch up. Answers how many apps and
    /// accounts it holds.
    async fn seed_system(&self, mut state: SystemState) -> eyre::Result<(usize, usize)> {
        let founders: Vec<NodeRecord> = self
            .config
            .peers
            .iter()
            .map(|(id, addr)| NodeRecord {
                id: *id,
                addr: addr.clone(),
                zone: String::new(),
                role: NodeRole::Replica,
                pool: String::new(),
            })
            .collect();
        crate::system::refound(&mut state, &founders, self.config.replicas);
        let counts = (state.apps.len(), state.accounts.len());
        let data = crate::stored::row(&state)?;
        super::off_workers(|| self.system.replace_machine_data(&data))?;
        let index = self.system.applied();
        self.system.snapshot_through(index, SEED_WAIT).await?;
        self.system.purge_log_through(index, SEED_WAIT).await?;
        Ok(counts)
    }

    /// On the founder of a cluster founded again from a recovery disk
    /// (`--bootstrap --recover-from DIR`), while its system state is empty:
    /// open the operator's `system` file `system` in `DIR/operator/` and its
    /// `code` files with the keys the operator sent (its own: it holds them),
    /// put the code in this node's store, and seed the system group with the
    /// state as [`Self::refound`] does, after the same checks. Answers
    /// `{ apps, accounts, index }`.
    pub(crate) async fn recover_system(
        &self,
        system: (&str, &[u8; 32]),
        code: &[(String, [u8; 32])],
    ) -> Result<SystemRecovered, ApiError> {
        use crate::recovery_disk::{self as disk, Kind};
        use crate::system::BackupHolder;
        let refused =
            |e: eyre::Report| ApiError::bad_request("BAD_RECOVERY_FILE", &format!("{e:#}"));
        let Some(dir) = self.config.recover_from.clone() else {
            return Err(ApiError::new(
                409,
                "NOT_RECOVERING",
                "this node was not started with --bootstrap --recover-from",
            ));
        };
        if !self.sys(|s| s.governance.is_none() && s.accounts.is_empty()) {
            return Err(ApiError::new(
                409,
                "NOT_RECOVERING",
                "this cluster's system state is not empty",
            ));
        }
        let at = disk::holder_dir(&dir, &BackupHolder::Operator);
        let (name, key) = system;
        let opened =
            super::off_workers(|| disk::read(&disk::path_in(&at, name)?)).map_err(refused)?;
        self.check_recovery_attestation(name, &opened.header)
            .await?;
        let h = &opened.header;
        if h.kind != Kind::System || h.holder != BackupHolder::Operator {
            return Err(refused(eyre::eyre!(
                "{name} is not the operator's system file"
            )));
        }
        if h.cluster != self.config.cluster {
            return Err(refused(eyre::eyre!(
                "{name} is cluster {}'s; start the founder with --cluster {}",
                h.cluster,
                h.cluster
            )));
        }
        let index = h.index;
        let body = super::off_workers(|| opened.whole(key)).map_err(refused)?;
        let state: SystemState = serde_json::from_slice(&body)
            .map_err(|e| refused(eyre::eyre!("{name} holds no system state: {e}")))?;
        self.check_same_deployment(&state)
            .map_err(|e| ApiError::new(409, "OTHER_DEPLOYMENT", &format!("{e:#}")))?;
        self.refuse_while_old_nodes_answer(&state)
            .await
            .map_err(|e| ApiError::new(409, "OLD_CLUSTER_ANSWERS", &format!("{e:#}")))?;
        for (file, key) in code {
            let opened =
                super::off_workers(|| disk::read(&disk::path_in(&at, file)?)).map_err(refused)?;
            self.check_recovery_attestation(file, &opened.header)
                .await?;
            let Some(hash) = opened
                .header
                .hash
                .clone()
                .filter(|_| opened.header.kind == Kind::Code)
            else {
                return Err(refused(eyre::eyre!("{file} is not a code file")));
            };
            let bytes = super::off_workers(|| opened.whole(key)).map_err(refused)?;
            if hex::encode(ring::digest::digest(&ring::digest::SHA256, &bytes)) != hash {
                return Err(refused(eyre::eyre!(
                    "{file} does not hold the code it names"
                )));
            }
            self.disk()
                .put_blob(&hash, &bytes)
                .map_err(|e| ApiError::internal(&e.to_string()))?;
        }
        let (apps, accounts) = self
            .seed_system(state)
            .await
            .map_err(|e| ApiError::unavailable(&format!("{e:#}")))?;
        info!(file = %name, index, apps, accounts, "founded the cluster again from its recovery disk; restore each app from its own file");
        Ok(SystemRecovered {
            apps: apps as u64,
            accounts: accounts as u64,
            index,
        })
    }

    /// A recovery file's header was written by attested hardware: its
    /// signing key is a node's receipt key, attested (`purpose=receipts`)
    /// under the policy this node holds its peers to. The signature itself
    /// was checked when the file was read; this is what makes it a node's.
    pub(crate) async fn check_recovery_attestation(
        &self,
        name: &str,
        header: &crate::recovery_disk::Header,
    ) -> Result<(), ApiError> {
        calimero_client::recovery::verify_attestation(header, &self.config.peer_policy())
            .await
            .map(|_governance| ())
            .map_err(|e| {
                ApiError::bad_request(
                    "UNATTESTED_RECOVERY_FILE",
                    &format!("{name} was not written by an attested node: {e:#}"),
                )
            })
    }

    /// Before a recovery file of `app_id` seeds its group: put every segment
    /// its files list, from beside it in `at`, into this node's store, each
    /// opened with the app's file key the recovery file carries and checked
    /// against its hash. A file sealed before 1.0.0-rc.41 is converted to its
    /// bytes under today's id ([`crate::files::legacy`]); the answer seeds the
    /// group with it ([`Conversion::seed`]). Refused while a segment is missing
    /// or altered: the restored app could not read that file, and its replicas
    /// could not be handed it.
    pub(crate) fn load_recovery_segments(
        &self,
        at: &std::path::Path,
        app_id: &str,
        opened: &crate::recovery_disk::Opened,
        key: &[u8; 32],
    ) -> Result<Conversion, ApiError> {
        use crate::node::recovery_disk::{open_segment, segment_file, segments_of_row};
        let bad = |e: eyre::Report| ApiError::bad_request("BAD_RECOVERY_FILE", &format!("{e:#}"));
        let mut segments = Vec::new();
        let mut old_files = Vec::new();
        let meta = super::off_workers(|| {
            opened.app(key, |row| {
                if let Some((id, file)) = legacy_row(&row)? {
                    old_files.push((id, file));
                } else {
                    segments.extend(segments_of_row(&row)?);
                }
                Ok(())
            })
        })
        .map_err(bad)?;
        let decoded = Zeroizing::new(hex::decode(&meta.file_key).unwrap_or_default());
        let old = <[u8; 32]>::try_from(decoded.as_slice())
            .map(Zeroizing::new)
            .map_err(|_| bad(eyre::eyre!("the app file names no file key")))?;
        // Each segment is read from the recovery disk and stored here, off the async workers.
        let missing = super::off_workers(|| {
            let mut missing = 0_usize;
            for hash in segments {
                if self.engine.get_segment(&hash).ok().flatten().is_some() {
                    continue;
                }
                let sealed = std::fs::read(at.join(segment_file(app_id, &hash)));
                let Some(bytes) = sealed.ok().and_then(|s| open_segment(&old, &hash, &s)) else {
                    missing += 1;
                    continue;
                };
                self.disk()
                    .put_segment(&hash, &bytes)
                    .map_err(|e| ApiError::internal(&e.to_string()))?;
            }
            Ok::<_, ApiError>(missing)
        })?;
        if missing > 0 {
            return Err(ApiError::new(
                409,
                "RECOVERY_SEGMENTS_MISSING",
                &format!(
                    "{missing} segment(s) of {app_id}'s files are missing or altered on the recovery disk"
                ),
            ));
        }
        let mut conversion = Conversion::default();
        let mut unconverted = 0_usize;
        super::off_workers(|| {
            for (old_id, file) in &old_files {
                let read = |hash: &str| {
                    let path = at.join(crate::files::legacy::segment_file(hash));
                    Ok(std::fs::read(path).ok())
                };
                let store = |segment: calimero_sealed::file::Segment| {
                    let hash = hex::encode(segment.hash);
                    if self.engine.get_segment(&hash)?.is_none() {
                        self.disk().put_segment(&hash, &segment.bytes)?;
                    }
                    Ok(())
                };
                match crate::files::legacy::convert(app_id, &old, file, read, store) {
                    Ok(done) => conversion.add(*old_id, done),
                    Err(e) => {
                        unconverted += 1;
                        tracing::warn!(
                            app = %app_id,
                            error = %crate::log_safe::kind(e.as_ref()),
                            "a file sealed before 1.0.0-rc.41 does not convert"
                        );
                    }
                }
            }
        });
        if unconverted > 0 {
            return Err(ApiError::new(
                409,
                "RECOVERY_SEGMENTS_MISSING",
                &format!(
                    "{unconverted} file(s) of {app_id} sealed before 1.0.0-rc.41 are missing, altered or under another key on the recovery disk"
                ),
            ));
        }
        if !conversion.aliases.is_empty() {
            tracing::info!(
                app = %app_id,
                files = conversion.aliases.len(),
                "converted the files a recovery file holds sealed before 1.0.0-rc.41"
            );
        }
        Ok(conversion)
    }

    /// Keep code a recovery file holds in this node's store, its hash checked
    /// by the caller; the restore hands it to the other replicas.
    pub(crate) fn put_code(&self, hash: &str, bytes: &[u8]) -> Result<(), ApiError> {
        self.disk()
            .put_blob(hash, bytes)
            .map_err(|e| ApiError::internal(&e.to_string()))
    }

    /// Refuse while a replica node of the cluster backed up, at an address the
    /// new fleet does not reuse, answers as a node of this cluster.
    async fn refuse_while_old_nodes_answer(&self, state: &SystemState) -> eyre::Result<()> {
        let reused: BTreeSet<String> = self
            .config
            .peers
            .values()
            .map(|a| normalize_addr(a))
            .collect();
        for node in state.replica_nodes() {
            if reused.contains(&normalize_addr(&node.addr)) {
                continue;
            }
            let url = format!(
                "{}/attestation?nonce={}",
                node.addr.trim_end_matches('/'),
                hex::encode([0_u8; 32])
            );
            let answer = tokio::time::timeout(OLD_NODE_PROBE, async {
                self.http.get(&url).send().await?.json::<Value>().await
            })
            .await;
            if let Ok(Ok(doc)) = answer {
                if doc["cluster"].as_str() == Some(self.config.cluster.as_str()) {
                    eyre::bail!(
                        "node {} of the cluster backed up still answers at {}: stop every node \
                         of that cluster before founding it again",
                        node.id,
                        node.addr
                    );
                }
            }
        }
        Ok(())
    }

    /// On the seed, once `RestoreApp` put `app_id` in `group`: seed the group
    /// from `found` and grow it to the app's replicas (see the module docs).
    pub(crate) async fn seed_restore(
        &self,
        app_id: &str,
        group: GroupId,
        found: &Found,
    ) -> Result<AppRestored, ApiError> {
        let backup = RestoredFrom {
            name: Some(found.name.clone()),
            index: found.index,
            format: found.format(),
            merod: found.manifest.as_ref().map(|m| m.merod.clone()),
            release: found.manifest.as_ref().map(|m| m.release.clone()),
        };
        self.seed_with(app_id, group, found.index, backup, |g| {
            g.replace_state(found.group, &found.snapshot_id, &found.path)
        })
        .await
    }

    /// [`Self::seed_restore`] from what `fill` writes into the new group
    /// (answering how many rows), its state at `from_index` of the group it
    /// came from; `backup` names it in the answer.
    pub(crate) async fn seed_with(
        &self,
        app_id: &str,
        group: GroupId,
        from_index: u64,
        backup: RestoredFrom,
        fill: impl FnOnce(&Group<AppMachine>) -> eyre::Result<u64>,
    ) -> Result<AppRestored, ApiError> {
        let _caught_up = self.sys_fresh().await;
        let app = self
            .sys_until(|s| s.apps.get(app_id).filter(|a| a.group == group).cloned())
            .await
            .ok_or_else(|| ApiError::unavailable("the restore is not in the directory yet"))?;
        let g = self
            .ensure_app_group(&app)
            .await
            .map_err(|e| ApiError::internal(&format!("cannot start the new group: {e:#}")))?;
        let deadline = tokio::time::Instant::now() + SEED_WAIT;
        while !g.status().is_leader {
            if tokio::time::Instant::now() >= deadline {
                return Err(ApiError::unavailable(
                    "the new group did not elect its seed",
                ));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let rows = super::off_workers(|| fill(&g))
            .map_err(|e| ApiError::internal(&format!("cannot seed the new group: {e:#}")))?;
        let marker = crate::component::encode_entry(&ComponentCmd::Restored { from_index });
        let (index, _out) = g
            .write(marker)
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))?;
        let unavailable = |e: eyre::Report| ApiError::unavailable(&format!("{e:#}"));
        g.snapshot_through(index, SEED_WAIT)
            .await
            .map_err(unavailable)?;
        g.purge_log_through(index, SEED_WAIT)
            .await
            .map_err(unavailable)?;
        self.grow_restored(&app, &g).await?;
        let _ok = self
            .sys_write(&SystemCmd::FinishRestore {
                app_id: app_id.to_owned(),
                group,
            })
            .await?;
        info!(app = %app_id, group, index, rows, from_index, "restored an app from its backup");
        Ok(AppRestored {
            app: app_id.to_owned(),
            group,
            rows,
            backup,
            status: g.status(),
        })
    }

    /// Add the restored app's other replicas to its new group, from the
    /// seed's snapshot, and make every replica a voter.
    async fn grow_restored(&self, app: &AppRecord, g: &Group<AppMachine>) -> Result<(), ApiError> {
        let others: Vec<(NodeId, String)> = self.sys(|s| {
            app.replicas
                .iter()
                .skip(1)
                .filter_map(|id| s.nodes.get(id).map(|n| (*id, n.addr.clone())))
                .collect()
        });
        let _held = self
            .hand_over_bytes(app, g, &others, &std::collections::HashSet::new())
            .await?;
        for (id, addr) in others {
            match tokio::time::timeout(JOIN_WAIT, g.add_learner(id, addr)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    return Err(ApiError::unavailable(&format!(
                        "replica {id} could not join the restored group: {e}"
                    )))
                }
                Err(_) => {
                    return Err(ApiError::unavailable(&format!(
                        "replica {id} did not catch up with the restored group within {JOIN_WAIT:?}"
                    )))
                }
            }
        }
        g.change_voters(app.replicas.iter().copied().collect())
            .await
            .map_err(|e| ApiError::unavailable(&e.to_string()))
    }
}

/// What `POST /ops/recover` answers: the apps and accounts the system state was founded with
/// again, and the index of the `system` file it came from.
#[derive(Debug, Serialize, Deserialize)]
pub struct SystemRecovered {
    apps: u64,
    accounts: u64,
    index: u64,
}

/// An app restored from a backup or a recovery file: its new group, the rows seeded, the
/// backup it came from and the group's status once every replica holds it.
#[derive(Debug, Serialize, Deserialize)]
pub struct AppRestored {
    app: String,
    group: u64,
    rows: u64,
    backup: RestoredFrom,
    status: calimero_log::Status,
}

/// The backup an app was restored from: its file name, the app log's index it holds, its
/// format, and the merod and release that wrote it (`null`: not recorded).
#[derive(Debug, Serialize, Deserialize)]
pub struct RestoredFrom {
    pub name: Option<String>,
    pub index: u64,
    pub format: u32,
    pub merod: Option<String>,
    pub release: Option<String>,
}

#[cfg(test)]
mod unsharded_tests {
    use super::*;

    /// A system backup from before the sharded system group (an organization no tenant group
    /// holds) is refused, naming the cutover; one where every organization has its group is
    /// read.
    #[test]
    fn a_system_backup_from_before_the_sharded_system_group_is_refused() {
        let mut state = SystemState::default();
        let org: crate::types::Org = serde_json::from_value(serde_json::json!({
            "orgId": "acme", "name": "Acme", "members": {}, "teams": {},
        }))
        .unwrap();
        let _prev = state.orgs.insert("acme".into(), org);
        let e = refuse_unsharded(&state).unwrap_err();
        assert!(e.to_string().contains("1.0.0-rc.40"), "{e}");
        let _prev = state.tenant_groups.insert("acme".into(), 1 << 32);
        refuse_unsharded(&state).unwrap();
    }
}

/// The file a recovery file's row records in the form before 1.0.0-rc.41, by its old id; none for
/// any other row.
fn legacy_row(
    row: &calimero_log::PortableRow,
) -> eyre::Result<Option<([u8; 32], crate::files::legacy::Legacy)>> {
    let calimero_log::PortableRow::Hidden { tag, key, value } = row else {
        return Ok(None);
    };
    let Ok(id) = <[u8; 32]>::try_from(key.as_slice()) else {
        return Ok(None);
    };
    if *tag != crate::app::rows::CBLOB {
        return Ok(None);
    }
    Ok(crate::files::legacy::legacy(value)?.map(|file| (id, file)))
}

/// The files of one recovery file converted from the form before 1.0.0-rc.41: each record under
/// its new id (two old copies of the same bytes are one file, their references added up), and
/// each old id an alias of its new one.
#[derive(Default)]
pub(crate) struct Conversion {
    records: std::collections::BTreeMap<[u8; 32], crate::component::blobs::BlobRecord>,
    aliases: std::collections::BTreeMap<[u8; 32], [u8; 32]>,
}

impl Conversion {
    fn add(&mut self, old: [u8; 32], done: crate::files::legacy::Converted) {
        let _alias = self.aliases.insert(old, done.id);
        match self.records.entry(done.id) {
            std::collections::btree_map::Entry::Vacant(v) => {
                let _new = v.insert(done.record);
            }
            std::collections::btree_map::Entry::Occupied(mut o) => {
                let r = o.get_mut();
                r.refs = r.refs.saturating_add(done.record.refs);
                r.idle_since_ms = r.idle_since_ms.max(done.record.idle_since_ms);
            }
        }
    }

    /// Seed a group with `opened`'s rows, each converted file under its new id beside an alias
    /// row from its old one in place of its old record.
    pub(crate) fn seed(
        &self,
        opened: &crate::recovery_disk::Opened,
        key: &[u8; 32],
        stage: &mut dyn FnMut(calimero_log::PortableRow) -> eyre::Result<()>,
    ) -> eyre::Result<()> {
        use calimero_log::PortableRow;
        let mut kept = std::collections::BTreeSet::new();
        let _meta = opened.app(key, |row| {
            if let PortableRow::Hidden { tag, key, .. } = &row {
                if *tag == crate::app::rows::CBLOB {
                    if let Ok(id) = <[u8; 32]>::try_from(key.as_slice()) {
                        if self.aliases.contains_key(&id) {
                            return Ok(());
                        }
                        let _seen = kept.insert(id);
                    }
                }
            }
            stage(row)
        })?;
        for (id, record) in &self.records {
            // A file already held under its new id keeps that record.
            if kept.contains(id) {
                continue;
            }
            stage(PortableRow::Hidden {
                tag: crate::app::rows::CBLOB,
                key: id.to_vec(),
                value: crate::stored::row(record)?,
            })?;
        }
        for (old, new) in &self.aliases {
            stage(PortableRow::Hidden {
                tag: crate::app::rows::CFALIAS,
                key: old.to_vec(),
                value: new.to_vec(),
            })?;
        }
        Ok(())
    }
}
