//! What the clean-up knows of apps this node backed up and does not now: the full copy the present
//! leader has of each, and since when each other one is deleted.

use std::collections::{BTreeMap, BTreeSet};

use calimero_log::{GroupId, NodeId};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tracing::warn;

use super::super::Node;
use super::lock;
use crate::backup::clean_up::{Keeper, Listing};
use crate::backup::pack::History;
use crate::system::backup_limits::BackupLimits;
use crate::types::AppRecord;

/// The most apps one request asks another node's bases of.
pub(crate) const BASES_PER_ASK: usize = 256;
/// The node's own row of the apps it has backups of, [`Noted`] by app.
const APPS_ROW: &str = "backed-up-apps";

/// What stays known of an app once no record names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Noted {
    /// Its organization, whose own group says whether it was deleted.
    org: String,
    founding: String,
    /// When this node first saw that it was, Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    gone: Option<u64>,
}

type Notes = BTreeMap<String, Noted>;

/// The newest full copy an app's leader has that a restore may start from.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToldBase {
    pub founding: String,
    pub group: GroupId,
    /// The last entry it holds.
    pub index: u64,
}

impl Node {
    /// This node's own base of each of `apps` that it leads, uploaded and whole, whose every replica
    /// just had one state: another node may delete what it covers. For one whose `disk_is_short` it is
    /// the newest there is.
    pub async fn told_bases(
        &self,
        apps: &[String],
        disk_is_short: bool,
    ) -> BTreeMap<String, ToldBase> {
        let founding = self
            .founding_id()
            .filter(|_| self.backs_apps_up_in_pieces())
            .filter(|_| self.uploads().is_some_and(|u| u.has_any()));
        let (Some(dir), Some(founding)) = (&self.config.backup_dir, founding) else {
            return BTreeMap::new();
        };
        // Whoever asks next finds each copy read.
        let _one_reads = self.clean_up.telling.lock().await;
        // Before the files are listed: of two nodes that delete, only one can go by the other's copy.
        let leaving = lock(&self.clean_up.leaving).clone();
        let apps = apps.iter().filter(|app| !leaving.contains(*app));
        let apps: Vec<String> = apps.cloned().collect();
        let groups = (apps.iter()).filter_map(|app| Some(self.standing_of(app)?.group));
        let agreed = self.agreed(&groups.collect()).await;
        let listing = match self
            .judged(
                dir,
                &founding,
                Some(&apps),
                disk_is_short,
                self.backup_limits(),
            )
            .await
        {
            Ok(listing) => listing,
            Err(e) => {
                let error_kind = crate::log_safe::kind(e.as_ref());
                warn!(%error_kind, "the backups another node asked about do not list");
                return BTreeMap::new();
            }
        };
        let bases = listing.bases().into_iter();
        let good = bases.filter(|b| agreed.contains(&b.of.group));
        let told = good.map(|base| {
            let told = ToldBase {
                founding: founding.clone(),
                group: base.of.group,
                index: base.index,
            };
            (base.of.app.clone(), told)
        });
        told.collect()
    }

    /// Asks the replicas of each app that another node backs up now for its leader's base, and whether
    /// each deleted app still is. One that does not lead an app, or runs an older release, names none.
    pub(super) async fn ask_others(&self, listing: &mut Listing) {
        let is_short = listing.disk_is_short;
        let mut asks = BTreeMap::<NodeId, Vec<&str>>::new();
        for (name, app) in &listing.apps {
            if !matches!(app.keeper, Keeper::Leader(_)) {
                continue;
            }
            for node in self.records_of(name).into_iter().flat_map(|r| r.replicas) {
                let of_it = asks.entry(node).or_default();
                if node != self.config.node_id && of_it.last() != Some(&name.as_str()) {
                    of_it.push(name);
                }
            }
        }
        let answers = asks.iter().map(|(node, apps)| {
            let asks = apps.chunks(BASES_PER_ASK);
            let ask = |apps| json!({ "apps": apps, "diskIsShort": is_short });
            let asks: Vec<_> = asks.map(ask).collect();
            async move { self.ask_each(*node, "internal/backup-base", &asks).await }
        });
        let answers = futures_util::future::join_all(answers).await;
        let told = answers.into_iter().flatten().filter_map(|a| {
            serde_json::from_value::<BTreeMap<String, ToldBase>>(a["bases"].clone()).ok()
        });
        for (app, base) in told.flatten() {
            let ToldBase {
                founding, group, ..
            } = base;
            let of = History {
                app,
                group,
                founding,
            };
            listing.hear(&of, base.index);
        }
        for (name, app) in &mut listing.apps {
            if let Keeper::Nobody(confirmed) = &mut app.keeper {
                let org = lock(&self.clean_up.gone).get(name).cloned();
                *confirmed = match org {
                    Some(org) => self.app_is_deleted(&org, name).await,
                    None => false,
                };
            }
        }
    }

    /// The records of `app`: its organization's own, which may know of a restore or a move sooner,
    /// and root's.
    pub(super) fn records_of(&self, app: &str) -> Vec<AppRecord> {
        let mirrored = self.sys(|s| s.apps.records.get(app).cloned());
        self.tenant_app(app).into_iter().chain(mirrored).collect()
    }

    fn notes(&self) -> eyre::Result<Notes> {
        Ok(self.engine.get_node_meta(APPS_ROW)?.unwrap_or_default())
    }

    fn edit_notes(&self, edit: impl FnOnce(&mut Notes)) -> eyre::Result<()> {
        let _one_edits = lock(&self.clean_up.noting);
        let before = self.notes()?;
        let mut notes = before.clone();
        edit(&mut notes);
        if notes != before {
            self.disk().put_node_meta(APPS_ROW, &notes)?;
        }
        Ok(())
    }

    /// Notes the organization of each of `apps` that a record names.
    fn note_in(&self, notes: &mut Notes, apps: impl Iterator<Item = String>, founding: &str) {
        for app in apps {
            if let Some(record) = self.records_of(&app).into_iter().next() {
                let note = Noted {
                    org: record.org,
                    founding: founding.to_owned(),
                    gone: None,
                };
                let _before = notes.insert(app, note);
            }
        }
    }

    /// Notes each app of `logs`, which this node backs up, before a file here names it: once it is
    /// deleted, no record says of which organization it was.
    pub(in crate::node) fn note_apps<'a>(
        &self,
        logs: impl Iterator<Item = &'a History>,
    ) -> eyre::Result<()> {
        self.edit_notes(|notes| {
            for of in logs {
                self.note_in(notes, [of.app.clone()].into_iter(), &of.founding);
            }
        })
    }

    /// The clock was set, so the time since an app was deleted is not known: it begins anew.
    pub(super) fn forget_when_gone(&self) -> eyre::Result<()> {
        self.edit_notes(|notes| notes.values_mut().for_each(|n| n.gone = None))
    }

    /// Has the next listing name the apps of this `founding` that were deleted long enough ago.
    pub(super) fn find_gone(&self, founding: &str, limits: BackupLimits) -> eyre::Result<()> {
        let (_, now) = self.clean_up_clock();
        let kept = limits.deleted_app_kept_secs;
        let long_ago = |n: &Noted| (n.gone).is_some_and(|at| now >= at + kept);
        let gone = self
            .notes()?
            .into_iter()
            .filter(|(_, n)| n.founding == founding && long_ago(n));
        *lock(&self.clean_up.gone) = gone.map(|(app, n)| (app, n.org)).collect();
        Ok(())
    }

    /// Notes the apps with files `here`, and since when no record names one of them, and forgets those
    /// without any, at the next look at the earliest: a pack may have come after `here` was listed.
    pub(super) fn note_gone(&self, here: &BTreeSet<String>, founding: &str) -> eyre::Result<()> {
        let (_, now) = self.clean_up_clock();
        self.edit_notes(|notes| {
            self.note_in(notes, here.iter().cloned(), founding);
            notes.retain(|app, note| {
                let is_named = !self.records_of(app).is_empty();
                let is_new = note.gone.is_none();
                if !is_named {
                    let _since = note.gone.get_or_insert(now);
                }
                is_named || is_new || here.contains(app)
            });
        })
    }
}
