//! The backup pass: writing each group this node backs up into `--backup-dir`, and what the pass
//! found there. The files' bytes are [`super::backup_files`]', the packs [`super::pieces`]'
//! ([Backups](https://calimero-network.github.io/core/protocol/operator/#backups)).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;
use std::time::Duration;

use calimero_log::types::LogId;
use calimero_log::{Group, GroupId};
use tracing::{info, warn};

use super::pieces::Applied;
use super::{applied_here, backup_files, off_workers, Node};
use crate::app::AppMachine;
use crate::backup::pack::History;
use crate::backup::{reason, CheckedGroup, Covered, SegmentHash};
use crate::cluster_key::is_being_founded;
use crate::system::cluster_version::Feature;
use crate::system::SystemMachine;

/// How often an organization none of whose backed up rows changed is backed up again, so that the
/// age of its newest backup tells whether it is still backed up.
const ORGANIZATION_EVERY: Duration = Duration::from_secs(24 * 60 * 60);

impl Node {
    /// Write encrypted snapshots of the app groups this node leads, and of
    /// the system group when it leads it (`Self::back_up`).
    /// Then copy the bytes of files the backups there wait for.
    pub async fn backup(&self) -> eyre::Result<crate::backup::BackupReport> {
        self.back_up_with_files(false).await
    }

    /// [`Self::backup`] of every group this node holds, leader or not: what a
    /// node of a cluster that lost a majority (no leader anywhere) still has,
    /// for founding the cluster again (`node::restore`).
    #[cfg(feature = "testing")]
    pub async fn backup_everything(&self) -> eyre::Result<crate::backup::BackupReport> {
        self.back_up_with_files(true).await
    }

    /// The states alone, for one who asks and waits (`everything`: of every group held, leader or
    /// not): the bytes of files they lack are noted, and the next [`Self::backup`] copies them.
    pub async fn backup_states(
        &self,
        everything: bool,
    ) -> eyre::Result<crate::backup::BackupReport> {
        let (report, failed) = self.back_up(everything).await?;
        self.answer_backup(report, failed)
    }

    async fn back_up_with_files(
        &self,
        everything: bool,
    ) -> eyre::Result<crate::backup::BackupReport> {
        let (report, mut failed) = self.back_up(everything).await?;
        for (app, e) in self.copy_backup_segments().await {
            if !failed.iter().any(|(subject, _)| *subject == app) {
                failed.push((app, e));
            }
        }
        self.answer_backup(report, failed)
    }

    fn answer_backup(
        &self,
        report: crate::backup::BackupReport,
        failed: Vec<(String, eyre::Report)>,
    ) -> eyre::Result<crate::backup::BackupReport> {
        if let Some((groups, good)) = self.backups_checked().map(|c| c.counts()) {
            if good < groups {
                warn!(groups, good, "not every group's newest backup is good");
            }
        }
        let mut failures = failed.into_iter();
        let Some((first, e)) = failures.next() else {
            return Ok(report);
        };
        let others: Vec<String> = failures.map(|(subject, _)| subject).collect();
        let also = if others.is_empty() {
            String::new()
        } else {
            format!(" (and {}: {})", others.len(), others.join(", "))
        };
        Err(e.wrap_err(format!(
            "backing up {first}{also}; {} other groups were backed up",
            report.backed_up.len()
        )))
    }

    /// What the last backup pass found in `--backup-dir` (`None`: none ended yet).
    pub(crate) fn backups_checked(&self) -> Option<Arc<crate::backup::Checked>> {
        self.backups_checked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    pub(super) fn tell_checked(&self, checked: crate::backup::Checked) {
        *self
            .backups_checked
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(Arc::new(checked));
    }

    /// Write backups into `--backup-dir`: a snapshot of each group this node
    /// leads (all of them with `everything`), each with its manifest
    /// ([`crate::backup`]), and beside them K_c wrapped under this node's K_r
    /// (once per release, `backup::keep_cluster_key`) and, with the system
    /// group's, the code its state names (`backup::keep_code`). Answers what
    /// it did with each group ([`crate::backup::BackupReport`]).
    ///
    /// It lists the groups first, then backs each up in turn, last the apps whose replica installs
    /// a snapshot, each once that ended ([`Self::copy_to_back_up`]). A group the node
    /// stopped holding meanwhile (an organization's tenant group it is no longer
    /// meant to hold, an app deleted or moved off) fails its snapshot with the
    /// group stopped: that group is skipped and named, as is one another node leads
    /// by then ([`Self::still_ours`]) or whose leader answered while this node's copy was
    /// behind, and the rest are backed up. Any other group's
    /// failure (a full disk) fails the backup, once the rest have been tried. A group whose
    /// Raft core stopped is backed up as far as it has applied
    /// ([operator](https://github.com/calimero-network/core/blob/master/docs/src/content/docs/protocol/operator.mdx#backups)).
    /// So does a copy of K_c that does not open. Whatever failed, the pass ends by checking each
    /// group's newest backup in the directory ([`crate::backup::check_newest`]) for
    /// [`Self::backups_checked`].
    ///
    /// A backup is the group's snapshot file as the log wrote it, or the system group's rows of it
    /// compressed ([`Self::back_up_as_copy`]): streamed
    /// from disk, sealed frame by frame, never the whole state in memory.
    /// Its file work (the copy, the kept code and cluster key, each synced)
    /// runs off the async workers ([`off_workers`]).
    async fn back_up(
        &self,
        everything: bool,
    ) -> eyre::Result<(crate::backup::BackupReport, Vec<(String, eyre::Report)>)> {
        let mut report = crate::backup::BackupReport::default();
        let Some(dir) = self.config.backup_dir.clone() else {
            return Ok((report, Vec::new()));
        };
        // Its empty state, written last at a low index, would leave unclear which backup is the
        // newest.
        if self.sys(is_being_founded) {
            eyre::bail!("this node holds no cluster yet: it has nothing to back up");
        }
        // One backup at a time on this node: two of one snapshot share its temporary file.
        let _one = self.backing_up.lock().await;
        let release = self.own_release();
        self.check_backup_dir(&dir, &release).await?;
        let (kept, written_at) = off_workers(|| {
            let kept = crate::backup::keep_cluster_key(
                &dir,
                &release,
                &self.config.storage_key,
                &self.cluster_key,
            );
            (kept, crate::backup::key_copy_written_at(&dir, &release))
        });
        let last = self.backups_checked();
        let mut checked = crate::backup::Checked {
            at: 0,
            key_copy: crate::backup::KeyCopy {
                release,
                written_at,
                good: kept.is_ok(),
            },
            groups: BTreeMap::new(),
        };
        let listed = self.backup_groups(everything);
        let ours: Vec<_> = (listed.iter().map(|i| self.still_ours(i, everything))).collect();
        #[cfg(feature = "testing")]
        crate::testing::backup_listed(&dir).await;
        let mut failed: Vec<(String, eyre::Report)> = Vec::new();
        if let Err(e) = kept {
            warn!("the cluster key's copy in the backup directory is not good; the backup goes on");
            failed.push((crate::backup::KEYS.to_owned(), e));
        }
        // Asked together: a pass on a node cut off from every leader waits once, not once each.
        let fresh = futures_util::future::join_all(listed.iter().map(|item| async move {
            match item {
                Listed::Root => Some(self.sys_fresh().await),
                Listed::Session(k, _) => Some(self.session_group_fresh(*k).await),
                Listed::Tenant(org, _) => self.tenant_fresh_with(org, Duration::ZERO).await,
                Listed::App(..) => Some(true),
            }
        }))
        .await;
        if !everything {
            failed.extend(self.write_pieces(&dir, &listed).await);
            // Only now: of a group this node leads since, the pass took over what was kept.
            self.forget_silent_leaders();
        }
        let in_pieces = self.backs_apps_up_in_pieces();
        let mut covered: Vec<Covered> = Vec::new();
        let mut beside: BTreeMap<String, crate::backup::GroupBackup> = BTreeMap::new();
        let mut until = None;
        for ((item, ours), fresh) in listed.iter().zip(ours).zip(fresh) {
            let caught_up = fresh == Some(true);
            let subject = item.subject();
            // Its leader answered, and is another node: that one backs it up.
            if fresh.is_some() && !everything && self.led_elsewhere(item) {
                if !caught_up {
                    info!(
                        group = item.group(),
                        "skipped backing up a group left to its leader, which this node is behind"
                    );
                    report.skipped.push(subject);
                }
                continue;
            }
            // Asked after the catch-up above, which may have brought the first of it.
            if self.holds_nothing_of(item) {
                info!(
                    group = item.group(),
                    "skipped backing up a group this node holds nothing of yet"
                );
                report.skipped.push(subject);
                continue;
            }
            if let (Listed::App(app, g), false, true) = (item, everything, in_pieces) {
                if !ours() {
                    report.skipped.push(subject);
                    continue;
                }
                let before = last.as_ref().and_then(|l| l.groups.get(app));
                let found = off_workers(|| self.checked_pieces(app, g, before));
                // Its whole states go on until there is a full copy: until then they are all there is.
                if !before.is_some_and(CheckedGroup::is_of_states)
                    || !self.awaits_first_copy(app, g)
                {
                    let _none = checked.groups.insert(subject.clone(), found);
                    report.backed_up.push(subject);
                    continue;
                }
                let _none = beside.insert(subject.clone(), found.found);
            }
            let mut fault = (!caught_up).then_some(reason::BEHIND);
            if !caught_up {
                warn!(
                    group = item.group(),
                    "backing up a group this node could not bring up to its leader"
                );
            }
            let done = match item {
                Listed::Root => {
                    let done =
                        (self.back_up_group(&dir, &subject, &self.system, ours, || Ok(()))).await;
                    if matches!(done, Ok(Some(_))) {
                        if let Err(e) = off_workers(|| self.keep_code(&dir)) {
                            failed.push(("code".to_owned(), e));
                            fault = Some(reason::FAILED);
                        }
                    }
                    done
                }
                // Each session group from this node's replica brought up to its
                // group's leader (whoever leads it: the session groups' leadership
                // moves as it spreads over the voters, and a group backed up only by
                // its leader could be backed up by no one). A cluster founded again
                // folds their sessions into root's state (`Node::refound`).
                Listed::Session(_, g) => {
                    self.back_up_group(&dir, &subject, g, ours, || Ok(())).await
                }
                Listed::Tenant(_, g) => {
                    let found = last.as_ref().and_then(|l| l.group(&subject));
                    let unclear =
                        found.is_some_and(|f| f.reason.as_deref() == Some(reason::UNCLEAR));
                    let ours = || ours() && self.still_holds(item);
                    self.back_up_organization(&dir, &subject, g, unclear, ours)
                        .await
                }
                Listed::App(_, g) => {
                    let before = last.as_ref().and_then(|l| l.groups.get(&subject));
                    let waited = self.waits_of(&subject);
                    let hold = || {
                        let segments = g.read_local(|m, _| {
                            let hashes = m.listed_segments().cloned();
                            hashes
                                .map(SegmentHash::try_from)
                                .collect::<eyre::Result<_>>()
                        })?;
                        off_workers(|| self.hold_for_backup(&dir, &subject, segments, before))
                    };
                    // Checked again here: a restore or an undo may have moved the app to a new
                    // group since the list was taken, and this group's snapshot is not the app's.
                    let done = if ours() {
                        match self.copy_to_back_up(item, g, &mut until).await {
                            Ok(true) => self.back_up_group(&dir, &subject, g, ours, hold).await,
                            // No backup to name yet.
                            Ok(false) => {
                                let (applied, stopped) = (applied_here(g), self.is_stopped(item));
                                warn!(
                                    group = item.group(),
                                    applied,
                                    stopped,
                                    "nothing to back up of an app this node has no copy of yet"
                                );
                                report.behind.push(crate::backup::BehindGroup {
                                    subject: subject.clone(),
                                    index: None,
                                    applied,
                                });
                                covered.push(Covered {
                                    subject,
                                    group: g.id(),
                                    app: true,
                                    index: None,
                                    fault: Some(if stopped {
                                        reason::STOPPED
                                    } else {
                                        reason::BEHIND
                                    }),
                                });
                                continue;
                            }
                            Err(e) => Err(e),
                        }
                    } else {
                        Ok(None)
                    };
                    // Not written, and no later pass will. An error may come after it was.
                    let gone = || {
                        let there = || CheckedGroup::is_followed(before, &dir, &subject, g.id());
                        done.is_err() && !self.still_holds(item) && !off_workers(there)
                    };
                    if matches!(done, Ok(None)) || gone() {
                        if let Ok(waited) = waited {
                            off_workers(|| self.release_hold(&dir, &subject, waited));
                        }
                    }
                    done
                }
            };
            if self.is_stopped(item) {
                fault = Some(reason::STOPPED);
            } else if item.group().is_some_and(|g| self.differs(g)) {
                fault = Some(reason::DIFFERS);
            }
            let index = match done {
                Ok(None) => {
                    info!(
                        group = item.group(),
                        "skipped backing up a group that is not this node's to back up now"
                    );
                    report.skipped.push(subject);
                    continue;
                }
                Ok(Some((index, written))) => {
                    report.written += usize::from(written);
                    if !caught_up {
                        report.behind.push(crate::backup::BehindGroup {
                            subject: subject.clone(),
                            index: Some(index),
                            applied: match item {
                                Listed::Root => applied_here(&self.system),
                                Listed::Session(_, g) | Listed::Tenant(_, g) => applied_here(g),
                                Listed::App(_, g) => applied_here(g),
                            },
                        });
                    }
                    report.backed_up.push(subject.clone());
                    Some(index)
                }
                Err(e) if !self.still_holds(item) => {
                    let error_kind = crate::log_safe::kind(e.as_ref());
                    info!(
                        group = item.group(),
                        error_kind = %error_kind,
                        "skipped backing up a group this node stopped holding"
                    );
                    report.skipped.push(subject);
                    continue;
                }
                Err(e) => {
                    let error_kind = crate::log_safe::kind(e.as_ref());
                    warn!(group = item.group(), error_kind = %error_kind, "a group was not backed up; the backup goes on");
                    let why = if e.is::<backup_files::NoRoom>() {
                        reason::LOW_DISK
                    } else {
                        reason::FAILED
                    };
                    failed.push((subject.clone(), e));
                    fault = fault.filter(|f| *f == reason::STOPPED).or(Some(why));
                    None
                }
            };
            covered.push(Covered {
                subject,
                group: item.group().unwrap_or(self.system.id()),
                app: matches!(item, Listed::App(..)),
                index,
                fault,
            });
        }
        for c in covered {
            let newest = off_workers(|| {
                let last = last.as_ref().and_then(|l| l.groups.get(&c.subject));
                crate::backup::check_newest(&dir, &self.cluster_key, &c, last)
            });
            let mut unreadable = newest.damaged.is_some() && newest.found.index == c.index;
            if !newest.newest_opens() {
                let at = dir.join(&c.subject);
                let opens = |name: &str| {
                    let whole =
                        crate::backup::opens_whole(&at, &self.cluster_key, &c.subject, name, false);
                    matches!(whole, Ok(Some(_)))
                };
                let damaged = newest.damaged.as_deref();
                unreadable |= off_workers(|| self.backups_written.recheck(&at, damaged, opens));
            }
            if unreadable {
                report.unreadable.push(c.subject.clone());
            }
            let mut newest = newest;
            if c.app && in_pieces {
                newest.keep_segments();
            }
            if let Some(found) = beside.remove(&c.subject) {
                newest.found = found;
            }
            let _none = checked.groups.insert(c.subject, newest);
        }
        failed.extend(off_workers(|| self.note_backup_segments(&dir, checked)));
        Ok((report, failed))
    }

    /// Refuses `dir` as it is while it holds another cluster's backups, or a newer system backup
    /// than this node can write. A node that lags catches up first.
    async fn check_backup_dir(&self, dir: &std::path::Path, release: &str) -> eyre::Result<()> {
        use crate::backup::{check_none_newer, check_ours, SYSTEM};
        let (storage_key, cluster_key) = (&self.config.storage_key, &self.cluster_key);
        for subject in off_workers(|| check_ours(dir, release, storage_key, cluster_key))? {
            warn!(
                subject,
                "no backup of a group in the backup directory opens with this cluster's key: \
                 they are damaged, or another cluster's"
            );
        }
        let none_newer = || {
            off_workers(|| check_none_newer(dir, SYSTEM, self.system.id(), self.system.applied()))
        };
        if none_newer().is_err() {
            let _caught_up = self.sys_fresh().await;
        }
        none_newer()
    }

    /// Whether the Raft core of a group a backup listed is stopped here, so its snapshot stays
    /// where it stopped.
    fn is_stopped(&self, item: &Listed) -> bool {
        match item {
            Listed::Root => self.system.stopped(),
            Listed::Session(_, g) | Listed::Tenant(_, g) => g.stopped(),
            Listed::App(_, g) => g.stopped(),
        }
        .is_some()
    }

    /// The groups a backup takes, in the order it takes them: with `everything`
    /// every one, else those [`Self::backs_up`] says: the system group, each session group, each
    /// tenant group (its metadata, pending invites and used proofs are in no other backup: root
    /// mirrors its other records), then the app groups, each only while it is the group its
    /// app is in here ([`Self::serves_app`]). A group a restore or an undo moved its
    /// app out of is held until the next reconcile drops it, beside the app's new
    /// group: its snapshot is not the app's state, and is not backed up under the app.
    pub(super) fn backup_groups(&self, everything: bool) -> Vec<Listed> {
        let mut listed = vec![Listed::Root];
        listed.extend(
            self.hosted_sessions_by_shard()
                .into_iter()
                .map(|(k, g)| Listed::Session(k, g)),
        );
        // Judged below with the lock released: `backs_up` takes it again.
        let tenants = self
            .tenants
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone();
        listed.extend(tenants.into_iter().map(|(o, g)| Listed::Tenant(o, g)));
        let mut groups: Vec<Arc<Group<AppMachine>>> = self
            .apps
            .read()
            .map(|a| a.values().cloned().collect())
            .unwrap_or_default();
        listed.retain(|item| everything || self.backs_up(item));
        groups.sort_by_key(|g| g.installing());
        for g in groups {
            let Some(app_id) = self.served_app(&g) else {
                continue;
            };
            let item = Listed::App(app_id, g);
            if everything || self.backs_up(&item) {
                listed.push(item);
            }
        }
        listed
    }

    /// Whether this node backs `item` up while its cluster has its leaders: an app group's and a
    /// tenant group's own leader, the system group's for that group and the session groups. The
    /// system group's leader also stands in for a tenant group it is meant to hold, unless
    /// another leader answers ([`Self::led_elsewhere`]); below
    /// [`Self::tenant_leaders_back_up`] it alone backs up tenant groups, every one it holds. A node
    /// that was told it is removed backs up none.
    fn backs_up(&self, item: &Listed) -> bool {
        if self.was_told_removed() {
            return false;
        }
        let leads_system = self.system_status().is_leader;
        match item {
            Listed::Root | Listed::Session(..) => leads_system,
            Listed::Tenant(..) if !self.tenant_leaders_back_up() => leads_system,
            Listed::Tenant(org, g) => {
                g.status().is_leader || (leads_system && self.meant_to_hold(org))
            }
            Listed::App(_, g) => g.status().is_leader,
        }
    }

    /// Whether every node runs a release whose tenant leaders back their groups up.
    fn tenant_leaders_back_up(&self) -> bool {
        self.feature_logged(crate::system::cluster_version::Feature::TenantLeaderBackups)
    }

    /// Whether `item` is a tenant group its own leader backs up, another node: judged once that
    /// leader answered, as the one a replica names may be long gone.
    fn led_elsewhere(&self, item: &Listed) -> bool {
        matches!(item, Listed::Tenant(_, g) if !g.status().is_leader)
            && self.tenant_leaders_back_up()
    }

    /// Whether `item` is a tenant or session group this node has applied nothing of and does not
    /// lead: its empty state, written last, would leave unclear which backup is the newest.
    fn holds_nothing_of(&self, item: &Listed) -> bool {
        match item {
            Listed::Session(_, g) | Listed::Tenant(_, g) => {
                g.applied() == 0 && !g.status().is_leader
            }
            Listed::Root | Listed::App(..) => false,
        }
    }

    /// Whether `item` is an app whose restore is not done: its group may hold a part of the backup.
    fn is_being_filled(&self, item: &Listed) -> bool {
        matches!(item, Listed::App(_, g) if self.sys_machine(|m| {
            m.app_of_group(g.id()).is_some_and(|a| a.restore.is_some())
        }))
    }

    /// Asked again just before `item`, just listed, is written: whether it is still this node's to
    /// back up, and no other leader was elected since. A node that lost the group would write an
    /// older state later than its new leader.
    pub(super) fn still_ours<'a>(
        &'a self,
        item: &'a Listed,
        everything: bool,
    ) -> impl Fn() -> bool + Send + 'a {
        let leader = |item: &Listed| match item {
            Listed::Tenant(_, g) => {
                let s = g.status();
                (!s.is_leader).then_some((s.leader?, s.term))
            }
            _ => None,
        };
        let before = leader(item);
        move || {
            let served = !matches!(item, Listed::App(_, g) if !self.serves_app(g));
            let elected = || leader(item).filter(|l| Some(*l) != before).is_some();
            let ours = || self.backs_up(item) && !(self.tenant_leaders_back_up() && elected());
            served && !self.is_being_filled(item) && (everything || ours())
        }
    }

    /// Whether `g`, the group of `item`, has something of its app to back up, which a replica
    /// still getting its first copy has not. Waits until no install holds its state, so the
    /// backup is of the newer copy: all the waits of one backup end at `until`, set by the
    /// first, within a client's own timeout.
    async fn copy_to_back_up(
        &self,
        item: &Listed,
        g: &Group<AppMachine>,
        until: &mut Option<tokio::time::Instant>,
    ) -> eyre::Result<bool> {
        while g.installing() && self.still_holds(item) {
            let now = tokio::time::Instant::now();
            let until = *until.get_or_insert(now + self.request_wait() * 2);
            eyre::ensure!(now < until, "its replica still installs a snapshot");
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        eyre::ensure!(
            self.still_holds(item),
            "this node stopped holding the group"
        );
        Ok(g.status().is_leader || g.read_local(|m, _| m.component_bundle().is_some()))
    }

    /// Whether app group `g` is the group its app is in, with this node one of its
    /// replicas: what keeps it held here (`Node::reconcile`).
    pub(super) fn serves_app(&self, g: &Group<AppMachine>) -> bool {
        self.served_app(g).is_some()
    }

    /// The app [`Self::serves_app`] says `g` is the group of.
    fn served_app(&self, g: &Group<AppMachine>) -> Option<String> {
        self.sys_machine(|m| {
            let app = m.app_of_group(g.id())?;
            (app.replicas.contains(&self.config.node_id)).then(|| app.app_id.clone())
        })
    }

    /// Whether this node still holds the group a backup listed, as that same
    /// replica: one dropped (and maybe hosted again since) is not, nor an app
    /// group its app moved out of ([`Self::serves_app`]).
    fn still_holds(&self, item: &Listed) -> bool {
        match item {
            Listed::Root => true,
            Listed::Session(k, g) => self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(k)
                .is_some_and(|h| Arc::ptr_eq(h, g)),
            Listed::Tenant(org, g) => self
                .tenants
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(org)
                .is_some_and(|h| Arc::ptr_eq(h, g)),
            Listed::App(_, g) => {
                self.apps
                    .read()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .get(&g.id())
                    .is_some_and(|h| Arc::ptr_eq(h, g))
                    && self.serves_app(g)
            }
        }
    }

    /// Back up group `g` of `subject` (an app id, or `backup::SYSTEM`) into `dir`, as this node
    /// has applied it: the index of the backup there now, and whether it wrote one (`false`: one
    /// of that state is there already, and good). `None`, with nothing written, when the group is
    /// not `ours` once the snapshot is there. `hold` is called before a snapshot is taken, and
    /// again after it if more was applied meanwhile.
    async fn back_up_group<M: calimero_log::Machine>(
        &self,
        dir: &std::path::Path,
        subject: &str,
        g: &Group<M>,
        ours: impl Fn() -> bool,
        hold: impl Fn() -> eyre::Result<()>,
    ) -> eyre::Result<Option<(u64, bool)>> {
        if !ours() {
            return Ok(None);
        }
        let (at, applied) = (dir.join(subject), applied_here(g));
        if off_workers(|| self.backups_written.holds(&at, g.id(), applied)) {
            return Ok(Some((applied, false)));
        }
        off_workers(|| self.room_for_copy(dir, g.id()))?;
        hold()?;
        #[cfg(feature = "testing")]
        crate::testing::backup_listed(&at).await;
        let (last, snapshot_id, file) = self.fresh_snapshot(g).await?;
        let index = last.map_or(0, |l| l.index);
        #[cfg(feature = "testing")]
        crate::testing::copy_sealed(&at).await;
        if index > applied {
            hold()?;
        }
        if !ours() {
            return Ok(None);
        }
        if subject == crate::backup::SYSTEM && self.feature_logged(Feature::CompressedSystemBackups)
        {
            return self.back_up_as_copy(dir, subject, g, last, (&snapshot_id, &file));
        }
        let manifest = crate::backup::Manifest {
            format: crate::backup::FORMAT,
            merod: crate::RELEASE_VERSION.to_owned(),
            release: self.own_release(),
            app: subject.to_owned(),
            group: g.id(),
            index,
            snapshot_id,
            sha256: String::new(),
            written_at: crate::types::now_secs(),
            node: self.config.node_id,
        };
        off_workers(|| {
            let wrote = crate::backup::write(dir, &self.cluster_key, &file, &manifest)?;
            let id = crate::backup::stored_id(subject, &manifest.snapshot_id);
            let name = crate::backup::file_name(index, g.id(), &id);
            let sealed = at.join(format!("{name}{}", crate::backup::MANIFEST_SUFFIX));
            let files = vec![at.join(name), sealed];
            self.backups_written
                .note(at, (g.id(), g.status().term), index, files);
            Ok(Some((index, wrote)))
        })
    }

    /// Keeps the sealed file of `g`'s state as of `last` in `dir` as a compressed full copy.
    fn back_up_as_copy<M: calimero_log::Machine>(
        &self,
        dir: &std::path::Path,
        subject: &str,
        g: &Group<M>,
        last: Option<LogId>,
        file: (&str, &std::path::Path),
    ) -> eyre::Result<Option<(u64, bool)>> {
        let of = History {
            app: subject.to_owned(),
            group: g.id(),
            founding: (self.founding_id())
                .ok_or_else(|| eyre::eyre!("this node holds no cluster yet"))?,
        };
        let last = last.ok_or_else(|| eyre::eyre!("nothing is applied of the group"))?;
        off_workers(|| {
            // When it is written, as every backup of a whole state says.
            let at = Applied {
                at: crate::types::now_secs(),
                guessed: true,
            };
            let (name, wrote, _) = self.copy_sealed(dir, &of, file, last, &at, None)?;
            let at = dir.join(subject);
            let sealed = at.join(format!("{name}{}", crate::backup::MANIFEST_SUFFIX));
            let files = vec![at.join(name), sealed];
            self.backups_written
                .note(at, (g.id(), g.status().term), last.index, files);
            Ok(Some((last.index, wrote)))
        })
    }

    /// Back up organization group `g` of `subject` into `dir`, as [`Self::back_up_group`] does, but
    /// only the rows a founding reads of it (`SystemMachine::founding_rows`), and only once one of
    /// them changed or [`ORGANIZATION_EVERY`] passed: the index answered is the backup's.
    /// While it is `unclear` which backup is the newest, once the group moved, to be past the others.
    async fn back_up_organization(
        &self,
        dir: &std::path::Path,
        subject: &str,
        g: &Group<SystemMachine>,
        unclear: bool,
        ours: impl Fn() -> bool,
    ) -> eyre::Result<Option<(u64, bool)>> {
        #[cfg(feature = "testing")]
        if crate::testing::WHOLE_ORGANIZATIONS.get(&self.config.data_dir) == Some(true) {
            return self.back_up_group(dir, subject, g, ours, || Ok(())).await;
        }
        let at = dir.join(subject);
        #[cfg(feature = "testing")]
        crate::testing::backup_listed(&at).await;
        let every = ORGANIZATION_EVERY;
        #[cfg(feature = "testing")]
        let every =
            (crate::testing::ORGANIZATION_BACKUP_EVERY.get(&self.config.data_dir)).unwrap_or(every);
        off_workers(|| {
            // Taken before the state is read: a change of leader meanwhile makes the next pass write.
            let term = g.status().term;
            let last = self.backups_written.lately(&at, g.id(), term, every);
            let (index, rows) = g.read_local(|m, applied| {
                let unchanged = |last: &u64| {
                    *last == applied || !unclear && !m.founding_rows_changed_since(*last)
                };
                match last.filter(unchanged) {
                    Some(last) => Ok((last, None)),
                    None => m.founding_rows().map(|rows| (applied, Some(rows))),
                }
            })?;
            // Asked once they are read: of a group dropped meanwhile some may be gone.
            if !ours() {
                return Ok(None);
            }
            let Some(rows) = rows else {
                return Ok(Some((index, false)));
            };
            // The rows, and the backup made of them.
            let bytes: usize = rows.iter().map(|(k, v)| 2 * (k.len() + v.len())).sum();
            let fits = backup_files::leaves_room(dir, bytes.try_into()?);
            eyre::ensure!(fits, backup_files::NoRoom);
            let written_at = crate::types::now_secs();
            let node = self.config.node_id;
            let manifest = crate::backup::Manifest {
                format: crate::backup::FORMAT,
                merod: crate::RELEASE_VERSION.to_owned(),
                release: self.own_release(),
                app: subject.to_owned(),
                group: g.id(),
                index,
                // One written again at the same index, or by another node, is another backup.
                snapshot_id: format!("{index}-{node}-{written_at}"),
                sha256: String::new(),
                written_at,
                node,
            };
            let name = crate::backup::write_rows(dir, &self.cluster_key, &rows, &manifest)?;
            let sealed = at.join(format!("{name}{}", crate::backup::MANIFEST_SUFFIX));
            let files = vec![at.join(name), sealed];
            self.backups_written.note(at, (g.id(), term), index, files);
            Ok(Some((index, true)))
        })
    }

    /// Keep in `dir` the code the system state names that this node holds:
    /// every bundle and package, by hash ([`crate::backup::keep_code`]).
    fn keep_code(&self, dir: &std::path::Path) -> eyre::Result<()> {
        let hashes: BTreeSet<String> = self.sys(|s| {
            s.packages
                .bundles
                .keys()
                .cloned()
                .chain(
                    s.packages
                        .records
                        .values()
                        .flat_map(|p| p.versions.values().map(|v| v.mpk.clone())),
                )
                .collect()
        });
        let code = dir.join(crate::backup::CODE);
        for hash in hashes {
            if code.join(&hash).exists() {
                continue;
            }
            if let Some(bytes) = self.engine.get_blob(&hash)? {
                let _kept = crate::backup::keep_code(dir, &self.cluster_key, &hash, &bytes)?;
            }
        }
        Ok(())
    }
}

/// A group [`Node::back_up`] listed, and what tells whether the node still holds it.
pub(super) enum Listed {
    /// The system group (root), which a node never stops holding.
    Root,
    /// The session group of shard `k`.
    Session(u32, Arc<Group<SystemMachine>>),
    /// An organization's tenant group.
    Tenant(crate::types::OrgId, Arc<Group<SystemMachine>>),
    /// An app's group, under the app's id.
    App(String, Arc<Group<AppMachine>>),
}

impl Listed {
    /// The subject its backup is written under in `--backup-dir`.
    fn subject(&self) -> String {
        match self {
            Self::Root => crate::backup::SYSTEM.to_owned(),
            Self::Session(k, _) => crate::backup::session_subject(*k),
            Self::Tenant(org, _) => crate::backup::tenant_subject(org),
            Self::App(app, _) => app.clone(),
        }
    }

    /// The group's id, for the operator's log (`None`: the system group).
    fn group(&self) -> Option<GroupId> {
        match self {
            Self::Root => None,
            Self::Session(_, g) | Self::Tenant(_, g) => Some(g.id()),
            Self::App(_, g) => Some(g.id()),
        }
    }
}
