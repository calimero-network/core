//! An app's present secret values over a restore or an undo of an upgrade
//! ([Secrets](https://calimero-network.github.io/core/protocol/secrets/#a-restore-keeps-the-present-values)):
//! the seed reads them from the app's group before the restore is logged, keeps them in its own
//! store, and seeds the new group with them in place of the backup's.

use std::collections::{BTreeMap, HashSet};
use std::sync::PoisonError;
use std::time::Duration;

use calimero_log::PortableRow;
use serde::{Deserialize, Serialize};
use serde_json::json;

use super::Node;
use crate::component::{is_secrets_row, secrets_row, InstanceSecrets};
use crate::error::ApiError;
use crate::system::cluster_version::Feature;
use crate::types::{now_secs, AppRecord, LeftGroup, PendingRestore};

const KEPT_SECRETS: &str = "restore-secrets"; // the row of this node's store
const ASK_WAIT: Duration = Duration::from_secs(10);
/// How long the sweep leaves what a restore kept: longer than from its read to its log entry.
pub(crate) const KEPT_SECRETS_FOR: Duration = Duration::from_secs(600);

/// The secret values a restore seeds an app's new group with.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SeedSecrets {
    /// The app's own, as its group had them when the restore began.
    Present(InstanceSecrets),
    /// The backup's: the caller chose them, or the app was `gone`, with no group to ask.
    Backup { gone: bool },
}

/// [`SeedSecrets`] kept for the restore that takes an app out of group `before`: a logged restore
/// gives the app a new group, so no other one leaves the same.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Kept {
    /// None for an app that was gone: a cluster founded again may give its group's id anew.
    before: Option<u64>,
    /// The nodes that held `before`.
    replicas: Vec<u64>,
    /// The backup's SHA-256.
    source: String,
    /// The request it is kept for, which drops it when refused.
    request: String,
    at: u64,
    /// When the present values were read, until the group left confirmed them once more.
    as_of: Option<u64>,
    /// [`Self::unsure_since`] of an earlier restore, ended or not: the group it filled holds what
    /// it kept, so no read of that group confirms them.
    carried: Option<u64>,
    secrets: SeedSecrets,
}

impl Kept {
    /// Since when a change of the present values may be missing from these.
    fn unsure_since(&self) -> Option<u64> {
        self.carried.or(self.as_of)
    }
}

type AllKept = BTreeMap<String, Vec<Kept>>;

/// What the group of an app answers of its secrets.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct GroupSecrets {
    secrets: InstanceSecrets,
    /// Whether the group runs code: one a restore made and has not seeded yet does not.
    seeded: bool,
}

fn unreachable(why: &str) -> ApiError {
    ApiError::new(
        409,
        "PRESENT_SECRETS_UNREACHABLE",
        &format!(
            "the app's present secret values could not be read, so nothing was restored: {why}. \
             Try again once the app's group answers, or send useBackupSecrets to restore with the \
             secret values of the backup"
        ),
    )
}

/// The one of `kept`, oldest first, for the logged `restore` into `group`: the newest of its
/// backup and choice that left another group. Group ids say no order: each organization counts its own.
fn of_restore<'k>(kept: &'k [Kept], group: u64, restore: &PendingRestore) -> Option<&'k Kept> {
    let source = &restore.source.as_ref()?.sha256;
    let chosen = SeedSecrets::Backup { gone: false };
    (kept.iter().rev())
        .filter(|k| k.before != Some(group) && k.source == *source)
        .find(|k| (k.secrets == chosen) == restore.use_backup_secrets)
}

/// The one of `kept` that node `me` seeds `app` with: none unless it is the seed of the restore
/// under way. Whatever keeps or drops kept values judges by this.
fn needed<'k>(kept: &'k [Kept], app: &AppRecord, me: u64) -> Option<&'k Kept> {
    let under_way = app.restore.as_ref().filter(|r| r.seed == Some(me))?;
    of_restore(kept, app.group, under_way)
}

/// Drop from `kept` what `drops` names, but for what [`needed`] of `app`, gone where `None`.
fn drop_unneeded(
    kept: &mut Vec<Kept>,
    app: Option<&AppRecord>,
    me: u64,
    mut drops: impl FnMut(&Kept) -> bool,
) {
    let needed = app.and_then(|a| needed(kept, a, me));
    let needed = needed.map(|k| k.request.clone());
    kept.retain(|k| Some(&k.request) == needed.as_ref() || !drops(k));
}

/// `fill`'s rows with the secret values of `secrets` in place of its own.
pub(crate) fn stage_with(
    secrets: &SeedSecrets,
    stage: &mut dyn FnMut(PortableRow) -> eyre::Result<()>,
    fill: impl FnOnce(&mut dyn FnMut(PortableRow) -> eyre::Result<()>) -> eyre::Result<()>,
) -> eyre::Result<()> {
    let SeedSecrets::Present(present) = secrets else {
        return fill(stage);
    };
    fill(&mut |row| {
        if is_secrets_row(&row) {
            return Ok(());
        }
        stage(row)
    })?;
    secrets_row(present)?.map_or(Ok(()), stage)
}

impl Node {
    /// Before a restore of `app_id` from backup `source` is logged, on its seed: keep what it
    /// seeds the new group with. `409 PRESENT_SECRETS_UNREACHABLE` where the app's group does not
    /// confirm its present values and the caller did not choose the backup's (`use_backup`).
    /// `request` names it for [`Self::forget_secrets_of`]. Answers what the restore's entry says.
    pub(crate) async fn hold_secrets(
        &self,
        app_id: &str,
        (source, request): (&str, &str),
        use_backup: bool,
    ) -> Result<LeftGroup, ApiError> {
        let begun = now_secs();
        let (app, _org) = self
            .app_now(app_id, &[])
            .await
            .map_err(|e| unreachable(&e.message))?;
        #[cfg(feature = "testing")]
        if crate::testing::secrets_not_held(&self.config.data_dir) {
            return Ok(LeftGroup {
                group: app.group,
                secrets_as_of: None,
            });
        }
        let (secrets, as_of, carried) = if use_backup {
            (SeedSecrets::Backup { gone: false }, None, None)
        } else {
            self.present_secrets(&app, begun).await?
        };
        let kept = Kept {
            before: (secrets != SeedSecrets::Backup { gone: true }).then_some(app.group),
            replicas: app.replicas.clone(),
            source: source.to_owned(),
            request: request.to_owned(),
            at: now_secs(),
            as_of,
            carried,
            secrets,
        };
        let secrets_as_of = kept.unsure_since();
        self.edit_kept(|all| all.entry(app_id.to_owned()).or_default().push(kept))?;
        Ok(LeftGroup {
            group: app.group,
            secrets_as_of,
        })
    }

    /// [`Self::hold_secrets`] for a restore a test logs by itself from the backup `source`.
    #[cfg(feature = "testing")]
    pub async fn hold_secrets_for_test(&self, app_id: &str, source: &str) -> Result<u64, ApiError> {
        let left = self.hold_secrets(app_id, (source, "test"), false).await?;
        Ok(left.group)
    }

    /// The group that a restore of `app_id` out of group `from` as `restore` was logged into, by a
    /// confirmed read of its record: a write sent again is refused though its first try was logged.
    pub(crate) async fn logged_into(
        &self,
        app_id: &str,
        from: u64,
        restore: &PendingRestore,
    ) -> Option<u64> {
        let (now, _org) = Box::pin(self.app_now(app_id, &[])).await.ok()?;
        (now.group != from && now.restore.as_ref() == Some(restore)).then_some(now.group)
    }

    /// `app`'s present secret values, confirmed by its group's leader, with [`Kept::as_of`], which
    /// is `begun`, and [`Kept::carried`]. Only what the cluster's state says, never a group that
    /// does not answer, makes an app one that is gone.
    async fn present_secrets(
        &self,
        app: &AppRecord,
        begun: u64,
    ) -> Result<(SeedSecrets, Option<u64>, Option<u64>), ApiError> {
        let as_of = Some(begun);
        if let Some(under_way) = &app.restore {
            if under_way.source.is_none() {
                return Ok((SeedSecrets::Backup { gone: true }, None, None));
            }
            // A restore that stopped: its group may hold nothing yet.
            let all = self.kept()?;
            let kept = (all.get(&app.app_id)).and_then(|k| needed(k, app, self.config.node_id));
            match kept.map(|k| (&k.secrets, k.unsure_since())) {
                None | Some((SeedSecrets::Backup { gone: false }, _)) => {}
                Some((gone @ SeedSecrets::Backup { .. }, _)) => {
                    return Ok((gone.clone(), None, None));
                }
                // It may still end before this one is logged, and a value change then.
                Some((present, unsure)) => return Ok((present.clone(), as_of, unsure)),
            }
        }
        let answer = self.ask_secrets_in_time(app, false).await?;
        let answer =
            answer.ok_or_else(|| unreachable("no leader of the app's group confirmed them"))?;
        if app.restore.is_some() && !answer.seeded {
            return Err(unreachable(
                "an earlier restore of the app is running or stopped, and this node does not hold \
                 the values it keeps. Wait until that one ended",
            ));
        }
        // The node that seeds it alone knows whether the group left confirmed its values.
        let under_way = app.restore.as_ref().map(|r| r.secrets_as_of);
        let carried = under_way.unwrap_or(app.secrets_as_of);
        Ok((SeedSecrets::Present(answer.secrets), as_of, carried))
    }

    /// [`Self::ask_secrets`] for [`ASK_WAIT`] at most. Refused once this node stops, which waits for
    /// no answer: a restore under way reads them again when it is taken up.
    async fn ask_secrets_in_time(
        &self,
        app: &AppRecord,
        left: bool,
    ) -> Result<Option<GroupSecrets>, ApiError> {
        let wait = ASK_WAIT;
        #[cfg(feature = "testing")]
        let wait = (crate::testing::SECRETS_WAIT.get(&self.config.data_dir)).unwrap_or(wait);
        tokio::select! {
            biased;
            () = self.stopping.cancelled() => {
                Err(ApiError::unavailable("the node is shutting down"))
            }
            asked = tokio::time::timeout(wait, self.ask_secrets(app, left)) => {
                Ok(asked.ok().flatten())
            }
        }
    }

    /// [`Self::secrets_here`], or the first other replica of `app` that answers it.
    async fn ask_secrets(&self, app: &AppRecord, left: bool) -> Option<GroupSecrets> {
        #[cfg(feature = "testing")]
        if crate::testing::secrets_silent(&self.config.data_dir) {
            return None;
        }
        if let Some(here) = self.secrets_here(&app.app_id, app.group, left).await {
            return Some(here);
        }
        let body = json!({ "app": app.app_id, "op": "secrets", "group": app.group, "left": left });
        let asked = self.other_replicas(app).into_iter().map(|addr| {
            let body = &body;
            Box::pin(async move {
                let answer = self.peer_post(&addr, "internal/restore-point", body).await;
                serde_json::from_value::<GroupSecrets>(answer.map_err(drop)?).map_err(drop)
            })
        });
        let first = futures_util::future::select_ok(asked.collect::<Vec<_>>());
        first.await.ok().map(|(answer, _rest)| answer)
    }

    /// The secret values of `app_id`'s group `group` on this replica, as of a round its leader
    /// confirmed; `None` where this node cannot say. `left`: the app left that group. Its leader
    /// alone answers then, once it learned so, and takes no later call or strong read there.
    pub(crate) async fn secrets_here(
        &self,
        app_id: &str,
        group: u64,
        left: bool,
    ) -> Option<GroupSecrets> {
        #[cfg(feature = "testing")]
        if crate::testing::secrets_silent(&self.config.data_dir) {
            return None;
        }
        #[cfg(feature = "testing")]
        if left {
            crate::testing::left_secrets_held(&self.config.data_dir).await;
        }
        if left && self.left_now(app_id, group, (None, None)).await != Some(true) {
            return None;
        }
        let g = self.group_to_read(app_id, group)?;
        let index = if left {
            g.read_strong(|_, applied| applied).await.ok()?
        } else {
            self.app_read_round(&g, app_id).await?
        };
        if !g.wait_applied(index, self.config.read_wait).await {
            return None;
        }
        g.read_local(|m, _| {
            let Ok(secrets) = m.try_instance_secrets() else {
                // Never the error itself: it may quote what does not read.
                tracing::warn!(app = %app_id, "the app's secret values do not read here");
                return None;
            };
            let seeded = m.state.bundle.is_some();
            Some(GroupSecrets { secrets, seeded })
        })
    }

    /// Once the restore `app` is under is logged and before its group is filled: take the values of
    /// the group the app left once more, as one may have changed since. Those read before stay
    /// where that group does not confirm them.
    pub(super) async fn read_secrets_again(&self, app: &AppRecord) -> Result<(), ApiError> {
        let all = self.kept()?;
        let kept = (all.get(&app.app_id)).and_then(|k| needed(k, app, self.config.node_id));
        let unsure = kept.filter(|k| k.as_of.is_some());
        let Some((kept, before)) = unsure.and_then(|k| Some((k, k.before?))) else {
            return Ok(());
        };
        let request = kept.request.clone();
        let mut left = app.clone();
        left.group = before;
        left.replicas.clone_from(&kept.replicas);
        let Some(again) = self.ask_secrets_in_time(&left, true).await? else {
            tracing::warn!(
                app = %app.app_id,
                group = app.group,
                "the group an app left did not confirm its secret values once more: one changed as \
                 its restore began may have its older value"
            );
            return Ok(());
        };
        self.edit_kept(|all| {
            let mut kept = all.get_mut(&app.app_id).into_iter().flatten();
            if let Some(k) = kept.find(|k| k.request == request) {
                // A group left before it was seeded never took a change.
                if again.seeded {
                    k.secrets = SeedSecrets::Present(again.secrets);
                }
                k.as_of = None;
            }
        })
    }

    /// Whether this node seeds the restore `app_id` is under and needs no more of the group it left.
    pub(super) fn seed_has_read(&self, app_id: &str) -> bool {
        let all = self.kept().unwrap_or_default();
        let app = self.sys(|s| s.apps.records.get(app_id).cloned());
        let kept = app.and_then(|a| needed(all.get(app_id)?, &a, self.config.node_id));
        kept.is_some_and(|k| k.as_of.is_none())
    }

    /// Since when a change of the secret values kept for the restore `app` is under may be missing
    /// from them; `None` once the group the app left confirmed them. A node that keeps none for it
    /// cannot say.
    pub(super) fn unsure_since(&self, app: &AppRecord) -> Option<u64> {
        let all = self.kept().unwrap_or_default();
        let kept = (all.get(&app.app_id)).and_then(|k| needed(k, app, self.config.node_id));
        kept.map_or_else(
            || app.restore.as_ref().and_then(|r| r.secrets_as_of),
            Kept::unsure_since,
        )
    }

    /// What this node keeps for the logged restore `app` is under, to seed its group with.
    /// Below [`Feature::PresentSecrets`] one may be logged with nothing kept: the backup's then.
    pub(super) fn kept_secrets(&self, app: &AppRecord) -> Result<SeedSecrets, ApiError> {
        let all = self.kept()?;
        let kept = (all.get(&app.app_id)).and_then(|k| needed(k, app, self.config.node_id));
        if let Some(kept) = kept {
            return Ok(kept.secrets.clone());
        }
        if self.feature_logged(Feature::PresentSecrets) {
            return Err(ApiError::new(
                409,
                "PRESENT_SECRETS_UNREACHABLE",
                "the restore is logged, but this node does not hold the app's present secret \
                 values to finish it with. Restore the app from a backup with useBackupSecrets, \
                 which takes the backup's secret values",
            ));
        }
        tracing::warn!(
            app = %app.app_id,
            group = app.group,
            "a restore logged without keeping the app's present secret values takes the backup's"
        );
        Ok(SeedSecrets::Backup { gone: false })
    }

    /// Drop what this node kept to seed `app` with, as its record was before that restore ended.
    pub(super) fn forget_ended_secrets(&self, app: &AppRecord) -> Result<(), ApiError> {
        self.edit_kept(|all| {
            if let Some(kept) = all.get_mut(&app.app_id) {
                let ended = needed(kept, app, self.config.node_id).map(|k| k.request.clone());
                kept.retain(|k| Some(&k.request) != ended.as_ref());
            }
        })
    }

    /// Drop what [`Self::hold_secrets`] kept for `request`, which was refused.
    pub(crate) async fn forget_secrets_of(&self, app_id: &str, request: &str) {
        // Else the sweep drops it.
        let _dropped = self.forget_unneeded(app_id, |k| k.request == request).await;
    }

    /// Drop what is kept for `app_id` and `drops` names, but for what the restore under way needs
    /// ([`drop_unneeded`]) by a confirmed read of the app's record. All of it stays without one.
    async fn forget_unneeded(
        &self,
        app_id: &str,
        drops: impl FnMut(&Kept) -> bool,
    ) -> Result<(), ApiError> {
        let app = match Box::pin(self.app_now(app_id, &[])).await {
            Ok((app, _org)) => Some(app),
            Err(e) if e.status == 404 => None,
            Err(e) => return Err(e),
        };
        self.edit_kept(|all| {
            if let Some(kept) = all.get_mut(app_id) {
                drop_unneeded(kept, app.as_ref(), self.config.node_id, drops);
            }
        })
    }

    /// Drop what no restore under way seeded here needs, once it is `older_than` that: another
    /// one took its place, or it was never logged. Two passes in a row must find so, as a write
    /// that waited for its majority may still be logged after the first. An app whose record is
    /// not confirmed is left to later passes.
    pub async fn sweep_kept_secrets(&self, older_than: Duration) {
        let now = now_secs();
        let old = |k: &Kept| now.saturating_sub(k.at) >= older_than.as_secs();
        let all = match self.kept() {
            Ok(all) => all,
            Err(e) => {
                tracing::warn!(code = %e.code, "the secret values kept for restores were not swept");
                return;
            }
        };
        let marks = || (self.unneeded_secrets.lock()).unwrap_or_else(PoisonError::into_inner);
        let before = std::mem::take(&mut *marks());
        let mut found = HashSet::new();
        let with_old = all.iter().filter(|(_, kept)| kept.iter().any(old));
        for app_id in with_old.map(|(app_id, _)| app_id) {
            // Asked only of what is not needed.
            let drops = |k: &Kept| {
                if !old(k) {
                    return false;
                }
                let _new = found.insert(k.request.clone());
                before.contains(&k.request)
            };
            if let Err(e) = self.forget_unneeded(app_id, drops).await {
                tracing::warn!(app = %app_id, code = %e.code, "the secret values kept for its restores were not swept");
            }
        }
        *marks() = found;
    }

    fn kept(&self) -> Result<AllKept, ApiError> {
        // Never the error itself: it may quote what does not read.
        (self.engine.get_node_meta(KEPT_SECRETS))
            .map(Option::unwrap_or_default)
            .map_err(|_| ApiError::internal("the kept secret values do not read"))
    }

    fn edit_kept(&self, edit: impl FnOnce(&mut AllKept)) -> Result<(), ApiError> {
        let _one = (self.kept_secrets.lock()).unwrap_or_else(PoisonError::into_inner);
        let mut all = self.kept()?;
        let before = all.len() + all.values().map(Vec::len).sum::<usize>();
        edit(&mut all);
        all.retain(|_, kept| !kept.is_empty());
        if before == 0 && all.is_empty() {
            return Ok(());
        }
        (self.disk().put_node_meta(KEPT_SECRETS, &all))
            .map_err(|_| ApiError::internal("the kept secret values could not be written"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::component::{InstanceSecret, SecretValue};
    use crate::types::RestoreSource;

    const VALUE: &str = "never-shown";

    fn present(value: &str) -> SeedSecrets {
        let secret = InstanceSecret {
            value: SecretValue(value.to_owned()),
            fingerprint: "f".into(),
            set_by: "account:a".into(),
            set_at: 1,
        };
        SeedSecrets::Present([("KEY".to_owned(), secret)].into())
    }

    fn kept(before: Option<u64>, source: &str, secrets: SeedSecrets) -> Kept {
        let source = source.to_owned();
        Kept {
            before,
            replicas: Vec::new(),
            source,
            request: "r".into(),
            at: 0,
            as_of: None,
            carried: None,
            secrets,
        }
    }

    #[test]
    fn a_restore_takes_only_what_was_kept_for_it() {
        let all = [
            kept(Some(5), "a", present("first")),
            kept(Some(7), "a", present("second")),
            kept(Some(7), "a", SeedSecrets::Backup { gone: false }),
            kept(None, "b", SeedSecrets::Backup { gone: true }),
        ];
        let logged = |source: &str, use_backup_secrets| PendingRestore {
            seed: Some(1),
            source: Some(RestoreSource {
                name: "n".into(),
                sha256: source.into(),
                index: 1,
            }),
            use_backup_secrets,
            secrets_as_of: None,
        };
        let of = |group, source, chosen| {
            of_restore(&all, group, &logged(source, chosen)).map(|k| k.secrets.clone())
        };
        assert_eq!(of(7, "a", false), Some(present("first")));
        assert_eq!(of(9, "a", false), Some(present("second")), "the newest");
        assert_eq!(
            of(2, "a", false),
            Some(present("second")),
            "a lower group id"
        );
        let chosen = SeedSecrets::Backup { gone: false };
        assert_eq!(of(9, "a", true), Some(chosen));
        assert_eq!(of(9, "b", true), None, "another choice than the logged one");
        let gone = SeedSecrets::Backup { gone: true };
        assert_eq!(of(9, "b", false), Some(gone));
        let coming = [kept(Some(3), "a", present("now"))];
        let restore = logged("a", false);
        assert!(of_restore(&coming, 3, &restore).is_none(), "still to come");
        assert_eq!(of(9, "c", false), None, "another backup");
    }

    /// The app under restore into group 9 from backup `a`, seeded by node 1.
    fn restoring() -> AppRecord {
        let source = json!({ "name": "n", "sha256": "a", "index": 1 });
        let app = json!({
            "appId": "a", "name": "a", "group": 9, "bundle": "b", "owner": "o", "org": "g",
            "replicas": [1, 2], "createdAt": 0, "restore": { "seed": 1, "source": source },
        });
        serde_json::from_value(app).unwrap()
    }

    fn requested(request: &str, before: u64, source: &str) -> Kept {
        Kept {
            request: request.into(),
            ..kept(Some(before), source, present(request))
        }
    }

    #[test]
    fn only_the_seed_of_a_restore_takes_what_it_kept() {
        let all = [requested("r1", 7, "a")];
        let of = |node| needed(&all, &restoring(), node).map(|k| k.request.as_str());
        assert_eq!(of(1), Some("r1"));
        assert_eq!(
            of(2),
            None,
            "kept there for a request that was never logged"
        );
    }

    #[test]
    fn what_a_logged_restore_needs_is_never_dropped() {
        let left = |app: Option<&AppRecord>, drops: fn(&Kept) -> bool| {
            let mut all = vec![
                requested("stale", 5, "a"),
                requested("logged", 7, "a"),
                requested("other", 7, "b"),
            ];
            drop_unneeded(&mut all, app, 1, drops);
            all.into_iter().map(|k| k.request).collect::<Vec<_>>()
        };
        let app = restoring();
        assert_eq!(left(Some(&app), |_| true), ["logged"]);
        let refused = left(Some(&app), |k| k.request == "logged");
        assert_eq!(refused, ["stale", "logged", "other"], "logged after all");
        let mut ended = restoring();
        ended.restore = None;
        let refused = left(Some(&ended), |k| k.request == "logged");
        assert_eq!(refused, ["stale", "other"]);
        assert!(left(None, |_| true).is_empty(), "the app is gone");
    }

    #[test]
    fn a_state_is_seeded_with_one_set_of_secret_values() {
        let plain = |key: &str| PortableRow::Plain {
            key: key.into(),
            value: b"v".to_vec(),
        };
        let own = |value| {
            let SeedSecrets::Present(all) = present(value) else {
                panic!()
            };
            secrets_row(&all).unwrap().unwrap()
        };
        let seeded = |secrets: &SeedSecrets| {
            let mut rows = Vec::new();
            stage_with(
                secrets,
                &mut |row| {
                    rows.push(row);
                    Ok(())
                },
                |stage| {
                    [plain("a"), own("backup"), plain("b")]
                        .into_iter()
                        .try_for_each(stage)
                },
            )
            .unwrap();
            rows
        };
        let all = [plain("a"), own("backup"), plain("b")];
        assert_eq!(seeded(&SeedSecrets::Backup { gone: false }), all);
        assert_eq!(
            seeded(&present("now")),
            [plain("a"), plain("b"), own("now")]
        );
        let none = SeedSecrets::Present(InstanceSecrets::new());
        assert_eq!(seeded(&none), [plain("a"), plain("b")]);
    }

    #[test]
    fn nothing_that_is_printed_shows_a_secret_value() {
        let SeedSecrets::Present(secrets) = present(VALUE) else {
            panic!()
        };
        let shown = [
            format!("{:?}", kept(Some(1), "s", present(VALUE))),
            format!(
                "{:?}",
                GroupSecrets {
                    secrets,
                    seeded: true
                }
            ),
            unreachable("why").message,
        ];
        assert!(shown.iter().all(|s| !s.contains(VALUE)), "{shown:?}");
    }
}
