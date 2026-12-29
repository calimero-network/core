//! Bounds on what one organization and one account keep in the replicated system state: teams
//! per organization, and the metadata bytes of an organization and of the organizations an
//! account owns. Every node holds the system state in memory and writes all of it into each
//! snapshot, so each bound is a quota checked at apply and before a write is proposed. A package's record is
//! bounded too, only before its install is proposed.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/#quotas)

use std::io::Write;

use serde_json::Value;

use super::{PackageRecord, PackageVersion, Rejection, SystemCmd, SystemState};
use crate::types::{Org, OrgRole};

/// Teams one organization holds, app teams included (`Quotas::max_teams_per_org`).
pub const MAX_TEAMS_PER_ORG: u32 = 1_000;
/// Metadata bytes one organization holds: its own, its members' and its teams', as JSON
/// (`Quotas::max_metadata_bytes_per_org`).
pub const MAX_METADATA_BYTES_PER_ORG: u64 = 1024 * 1024;
/// Metadata bytes of every organization one account owns, summed
/// (`Quotas::max_metadata_bytes_per_account`).
pub const MAX_METADATA_BYTES_PER_ACCOUNT: u64 = 2 * 1024 * 1024;

/// The most a package's record takes as organizations' groups keep it
/// ([`super::PackageRecord::tenant_view`]), as JSON: within one log entry (1 MiB), with room
/// for what a handover of its signing key adds.
pub const MAX_PACKAGE_RECORD_BYTES: u64 = 768 * 1024;

/// Where a metadata write lands in its organization.
#[derive(Clone, Copy, Debug)]
pub enum MetadataSlot<'a> {
    Org,
    Member(&'a str),
    Team(&'a str),
}

impl SystemState {
    /// The bounds `cmd` would cross, judged before it is proposed: a new team past
    /// `maxTeamsPerOrg`, or metadata past `maxMetadataBytesPerOrg` or
    /// `maxMetadataBytesPerAccount`. Every other command passes.
    ///
    /// # Errors
    /// `429 QUOTA_EXCEEDED`, as apply would refuse it.
    pub fn check_state_caps(&self, cmd: &SystemCmd) -> Result<(), Rejection> {
        match cmd {
            SystemCmd::CreateTeam { org, .. } => self.check_new_team(org),
            SystemCmd::SetOrgMetadata { org, metadata, .. } => {
                self.check_metadata(org, MetadataSlot::Org, metadata)
            }
            SystemCmd::SetMemberMetadata {
                org,
                account,
                metadata,
                ..
            } => self.check_metadata(org, MetadataSlot::Member(account), metadata),
            SystemCmd::UpdateTeam {
                org,
                team,
                metadata: Some(metadata),
                ..
            } => self.check_metadata(org, MetadataSlot::Team(team), metadata),
            SystemCmd::InstallPackage {
                package,
                signer_id,
                release,
            } => self.check_package_record(package, signer_id, release),
            _ => Ok(()),
        }
    }

    /// `release` recorded under `package` keeps the record within [`MAX_PACKAGE_RECORD_BYTES`],
    /// or does not make it larger. Apply does not judge it: it takes one past it, as earlier
    /// releases do.
    fn check_package_record(
        &self,
        package: &str,
        signer_id: &str,
        release: &PackageVersion,
    ) -> Result<(), Rejection> {
        let held = self.packages.records.get(package);
        let mut next = held.map_or_else(
            || {
                PackageRecord::new(
                    package.into(),
                    signer_id.into(),
                    release.installed_by.clone(),
                )
            },
            PackageRecord::tenant_view,
        );
        let before = record_bytes(&next);
        match next.versions.get_mut(&release.version) {
            Some(recorded) => recorded.install_again(release.clone()),
            None => {
                let _new = next
                    .versions
                    .insert(release.version.clone(), release.clone());
            }
        }
        let after = record_bytes(&next.tenant_view());
        if after > MAX_PACKAGE_RECORD_BYTES && after > before {
            return Err(Rejection::quota(
                "releases of this package: uninstall one no app runs",
            ));
        }
        Ok(())
    }

    /// One more team fits in `org` (`maxTeamsPerOrg`). An organization that does not exist
    /// passes: the command is refused for that.
    ///
    /// # Errors
    /// `429 QUOTA_EXCEEDED` when the organization holds the most teams it may.
    pub(super) fn check_new_team(&self, org: &str) -> Result<(), Rejection> {
        let Some(organization) = self.orgs.records.get(org) else {
            return Ok(());
        };
        if organization.teams.len() >= self.fleet.quotas.max_teams_per_org as usize {
            return Err(Rejection::quota("teams in this organization"));
        }
        Ok(())
    }

    /// `metadata` written at `slot` keeps `org` within `maxMetadataBytesPerOrg` and its owner
    /// within `maxMetadataBytesPerAccount`. A write that does not grow a total always passes,
    /// so an organization over a bound (from before it, or a lowered quota) can still shrink.
    ///
    /// # Errors
    /// `429 QUOTA_EXCEEDED` when the write grows a total past its bound.
    pub(super) fn check_metadata(
        &self,
        org: &str,
        slot: MetadataSlot<'_>,
        metadata: &Value,
    ) -> Result<(), Rejection> {
        let Some(organization) = self.orgs.records.get(org) else {
            return Ok(());
        };
        let old = slot_bytes(organization, slot);
        let new = json_bytes(metadata);
        if new <= old {
            return Ok(());
        }
        let grows = new - old;
        let in_org = org_metadata_bytes(organization);
        if in_org.saturating_add(grows) > self.fleet.quotas.max_metadata_bytes_per_org {
            return Err(Rejection::quota("metadata bytes in this organization"));
        }
        let Some(owner) = owner_of(organization) else {
            return Ok(());
        };
        let owned: u64 = self
            .orgs
            .records
            .values()
            .filter(|o| o.role(owner) == Some(OrgRole::Owner))
            .map(org_metadata_bytes)
            .sum();
        if owned.saturating_add(grows) > self.fleet.quotas.max_metadata_bytes_per_account {
            return Err(Rejection::quota(
                "metadata bytes in the organizations its owner owns",
            ));
        }
        Ok(())
    }
}

/// The organization's owner.
fn owner_of(org: &Org) -> Option<&str> {
    org.members
        .iter()
        .find(|(_, role)| **role == OrgRole::Owner)
        .map(|(account, _)| account.as_str())
}

/// The metadata bytes at `slot` now: 0 where none is set.
fn slot_bytes(org: &Org, slot: MetadataSlot<'_>) -> u64 {
    match slot {
        MetadataSlot::Org => json_bytes(&org.metadata),
        MetadataSlot::Member(account) => org.member_metadata.get(account).map_or(0, json_bytes),
        MetadataSlot::Team(team) => org.teams.get(team).map_or(0, |t| json_bytes(&t.metadata)),
    }
}

/// The metadata bytes an organization holds: its own, its members' and its teams'.
#[must_use]
pub fn org_metadata_bytes(org: &Org) -> u64 {
    json_bytes(&org.metadata)
        + org.member_metadata.values().map(json_bytes).sum::<u64>()
        + org
            .teams
            .values()
            .map(|t| json_bytes(&t.metadata))
            .sum::<u64>()
}

/// A metadata value's size as JSON; `null` (no metadata) is 0.
pub fn json_bytes(v: &Value) -> u64 {
    if v.is_null() {
        return 0;
    }
    let mut count = Count(0);
    // SAFETY: writing a `Value` into a sink that never fails cannot fail.
    serde_json::to_writer(&mut count, v).expect("a Value serializes");
    count.0
}

/// A package record's size as JSON.
fn record_bytes(record: &PackageRecord) -> u64 {
    // A record always serializes; one that did not could not be logged either.
    serde_json::to_value(record).map_or(u64::MAX, |v| json_bytes(&v))
}

/// A writer that only counts the bytes it is given.
struct Count(u64);

impl Write for Count {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0 += buf.len() as u64;
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::orgs::new_org;
    use super::super::{tenant_sync, RejectionKind, SystemMachine};
    use super::*;
    use crate::types::TeamJoin;

    /// A machine where `alice` owns `org` and `org2`, with bounds small enough to reach.
    fn machine() -> SystemMachine {
        let mut m = SystemMachine::every_shard("c");
        for org in ["org", "org2"] {
            let o = new_org(org.into(), org.into(), "alice".into(), None);
            let _prev = m.state.orgs.records.insert(org.into(), o);
        }
        m.state.fleet.quotas.max_teams_per_org = 2;
        m.state.fleet.quotas.max_metadata_bytes_per_org = 100;
        m.state.fleet.quotas.max_metadata_bytes_per_account = 150;
        m
    }

    fn team(org: &str, id: &str) -> SystemCmd {
        SystemCmd::CreateTeam {
            org: org.into(),
            team_id: id.into(),
            name: id.into(),
            parent: None,
            join: TeamJoin::Invite,
            actor: "alice".into(),
        }
    }

    fn org_metadata(org: &str, bytes: usize) -> SystemCmd {
        SystemCmd::SetOrgMetadata {
            org: org.into(),
            // `"…"`: the quotes are two of its bytes.
            metadata: json!("x".repeat(bytes - 2)),
            actor: "alice".into(),
        }
    }

    fn refused_as_quota(m: &mut SystemMachine, cmd: SystemCmd) {
        assert_eq!(
            m.state.check_state_caps(&cmd).map_err(|r| r.kind()),
            Err(RejectionKind::QuotaExceeded)
        );
        let refused = m.run_authorized(cmd).unwrap_err();
        assert_eq!(refused.kind(), RejectionKind::QuotaExceeded, "{refused:?}");
    }

    /// Apply refuses a team past `maxTeamsPerOrg` and
    /// metadata past `maxMetadataBytesPerOrg` or `maxMetadataBytesPerAccount`, as the check
    /// before proposing does; a write that shrinks a total passes.
    #[test]
    fn teams_and_metadata_are_bounded_per_organization_and_account() {
        let mut m = machine();
        m.run_authorized(team("org", "t1")).unwrap();
        m.run_authorized(team("org", "t2")).unwrap();
        refused_as_quota(&mut m, team("org", "t3"));
        assert_eq!(m.state.orgs.records["org"].teams.len(), 2);

        m.run_authorized(org_metadata("org", 60)).unwrap();
        let member = SystemCmd::SetMemberMetadata {
            org: "org".into(),
            account: "alice".into(),
            metadata: json!("y".repeat(48)),
            actor: "alice".into(),
        };
        refused_as_quota(&mut m, member);
        let on_team = SystemCmd::UpdateTeam {
            org: "org".into(),
            team: "t1".into(),
            name: None,
            join: None,
            parent: None,
            metadata: Some(json!("z".repeat(48))),
            actor: "alice".into(),
        };
        refused_as_quota(&mut m, on_team);
        assert_eq!(org_metadata_bytes(&m.state.orgs.records["org"]), 60);

        // The other organization alice owns fits its own bound, not hers: 60 + 100 > 150.
        refused_as_quota(&mut m, org_metadata("org2", 100));
        m.run_authorized(org_metadata("org2", 90)).unwrap();

        // Under a lowered bound, a write that does not grow the total still passes.
        m.state.fleet.quotas.max_metadata_bytes_per_org = 10;
        m.run_authorized(org_metadata("org", 60)).unwrap();
        m.run_authorized(org_metadata("org", 20)).unwrap();
        refused_as_quota(&mut m, org_metadata("org", 30));
        m.run_authorized(SystemCmd::SetOrgMetadata {
            org: "org".into(),
            metadata: Value::Null,
            actor: "alice".into(),
        })
        .unwrap();
    }

    const SIGNER: &str = "did:key:z6MkhaXgBZDvotDkL5257faiztiGiC2QtKLGpbnnEGta2doK";

    fn release(version: &str, name: &str) -> PackageVersion {
        let hash = "a".repeat(64);
        serde_json::from_value(json!({
            "version": version, "mpk": hash, "mpkSize": 1, "source": "registry",
            "services": { "": hash }, "partSizes": { hash.clone(): 1 },
            "installedBy": "a".repeat(43), "installedAt": 1_790_000_000,
            "metadata": { "name": name }, "minRuntimeVersion": "1.0.0",
        }))
        .unwrap()
    }

    fn admits(s: &SystemState, release: &PackageVersion) -> bool {
        let judged = s.check_state_caps(&SystemCmd::InstallPackage {
            package: "p".into(),
            signer_id: SIGNER.into(),
            release: release.clone(),
        });
        let refused = judged.map_err(|e| e.kind());
        assert!(matches!(
            refused,
            Ok(()) | Err(RejectionKind::QuotaExceeded)
        ));
        refused.is_ok()
    }

    fn record(s: &mut SystemState, release: PackageVersion) {
        let mut p = (s.packages.records.get("p").cloned())
            .unwrap_or_else(|| PackageRecord::new("p".into(), SIGNER.into(), "a".into()));
        let _new = p.versions.insert(release.version.clone(), release);
        let _prev = s.packages.records.insert("p".into(), p);
    }

    /// The entries that bring an organization's group in step with `root`.
    fn syncs(root: &SystemState) -> Vec<SystemCmd> {
        let none = std::collections::BTreeSet::new();
        let diff = tenant_sync::root_diff(&SystemState::default(), root, "o", &none, true, None);
        let entry = |records| SystemCmd::SyncTenantRoot {
            org: "o".into(),
            base: 0,
            through: 1,
            records,
            session: None,
        };
        tenant_sync::chunks(diff).into_iter().map(entry).collect()
    }

    /// Releases with versions of `version` bytes, 20 at a time while the first is admitted.
    fn filled(version: usize) -> SystemState {
        let mut s = SystemState::default();
        for batch in 0.. {
            let of = |n| {
                release(
                    &format!("1.0.{:0>w$}", batch * 20 + n, w = version - 4),
                    "P",
                )
            };
            if !admits(&s, &of(0)) {
                break;
            }
            (0..20).for_each(|n| record(&mut s, of(n)));
        }
        s
    }

    /// Icons and guides count for nothing, everything else in the record does, and a release
    /// installed again counts once.
    #[test]
    fn a_packages_record_is_measured_whole() {
        let most = usize::try_from(MAX_PACKAGE_RECORD_BYTES).unwrap();
        let mut s = SystemState::default();
        let mut iconed = release("1.0.0", "P");
        iconed.metadata["icon"] = json!("i".repeat(2 * most));
        assert!(admits(&s, &iconed));
        // Its version is held twice, as the release's and as its key.
        assert!(!admits(&s, &release(&"1".repeat(most * 2 / 3), "P")));

        let half = "n".repeat(most / 2);
        record(&mut s, release("1.0.0", &half));
        assert!(admits(&s, &release("1.0.0", &half)));
        assert!(!admits(&s, &release("1.0.1", &half)));
    }

    /// A release already past the bound may be installed again by who has it, not by others.
    #[test]
    fn a_record_past_the_bound_grows_no_more() {
        let mut s = SystemState::default();
        let mut large = release("1.0.0", &"n".repeat(800 * 1024));
        record(&mut s, large.clone());
        assert!(admits(&s, &large));
        large.installed_by = "b".into();
        assert!(!admits(&s, &large));
    }

    #[test]
    fn a_full_record_fits_one_entry_after_a_handover() {
        for version in [9, 200] {
            let mut s = filled(version);
            let p = s.packages.records.get_mut("p").unwrap();
            let signed = p.versions.keys().map(|v| (v.clone(), SIGNER.to_owned()));
            p.version_signers = signed.collect();
            p.previous_signers = vec![SIGNER.to_owned(); 16];
            for sync in syncs(&s) {
                assert!(tenant_sync::oversized(&sync).is_none(), "{version}");
            }
        }
    }

    /// Two installs asked at once are each judged before the other applied: their package's
    /// record is found too large, and alone in its entry.
    #[test]
    fn a_record_two_installs_made_too_large_is_found() {
        let mut s = SystemState::default();
        s.approvals.release_deadlines.insert("1.0.0".into(), 5);
        let both = ["1.0.0", "1.0.1"].map(|v| release(v, &"n".repeat(600_000)));
        assert!(both.iter().all(|r| admits(&s, r)));
        both.into_iter().for_each(|r| record(&mut s, r));
        let syncs = syncs(&s);
        let large: Vec<_> = syncs.iter().filter_map(tenant_sync::oversized).collect();
        assert_eq!(large.len(), 1);
        assert_eq!(large[0].package, Some("p"));
        assert!(syncs.len() > 1, "the cluster's records are sent");
    }

    #[test]
    fn a_record_of_another_kind_too_large_is_no_packages() {
        let mut s = SystemState::default();
        for n in 0..18_000 {
            let key = format!("did:key:z6Mk{n:0>44}");
            let _new = s.packages.unbound_publishers.insert(key, 1);
        }
        let syncs = syncs(&s);
        let large: Vec<_> = syncs.iter().filter_map(tenant_sync::oversized).collect();
        assert_eq!(large.len(), 1);
        assert_eq!(large[0].package, None);
    }
}
