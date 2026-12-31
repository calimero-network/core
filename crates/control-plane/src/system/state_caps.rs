//! Bounds on what one organization and one account keep in the replicated system state: teams
//! per organization, and the metadata bytes of an organization and of the organizations an
//! account owns. Every node holds the system state in memory and writes all of it into each
//! snapshot, so each bound is a quota checked at apply and before a write is proposed. A package's record is
//! bounded too, only before its install or handover is proposed, and so are the publisher keys an
//! organization, an account and the cluster bind, only before a binding is proposed.
//!
//! Spec: [Limits](https://calimero-network.github.io/core/protocol/limits/#quotas)

use std::collections::BTreeMap;
use std::io::Write;

use serde_json::Value;

use super::tenant_sync::{oversized, RootRecord};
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

/// Publisher keys one organization binds.
pub const MAX_PUBLISHER_KEYS_PER_ORG: usize = 32;
/// Publisher keys the organizations one account owns bind, summed.
pub const MAX_PUBLISHER_KEYS_PER_ACCOUNT: usize = 64;
/// Publisher keys the cluster knows: the bound ones, and those whose generation it keeps after
/// their organization was deleted.
pub const MAX_PUBLISHER_KEYS: usize = 8_192;

/// Where a metadata write lands in its organization.
#[derive(Clone, Copy, Debug)]
pub enum MetadataSlot<'a> {
    Org,
    Member(&'a str),
    Team(&'a str),
}

impl SystemState {
    /// The bounds `cmd` would cross, judged before it is proposed: a new team past
    /// `maxTeamsPerOrg`, metadata past `maxMetadataBytesPerOrg` or `maxMetadataBytesPerAccount`,
    /// a package's record too large for one log entry, or a publisher key past the number that
    /// may be bound. Every other command passes.
    ///
    /// # Errors
    /// `429 QUOTA_EXCEEDED`: apply would refuse it too, but for a package's record and a
    /// publisher key.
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
            SystemCmd::HandOverPackage { package, to, .. } => self.check_handover(package, to),
            SystemCmd::BindPublisher { signer_id, org, .. } => {
                self.check_publisher_key(signer_id, org)
            }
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

    /// `package` handed to the key `to` still fits the one log entry each organization's group is
    /// sent it in. Not held to [`MAX_PACKAGE_RECORD_BYTES`], which leaves room for a handover.
    fn check_handover(&self, package: &str, to: &str) -> Result<(), Rejection> {
        let Some(held) = self.packages.records.get(package) else {
            return Ok(());
        };
        let mut next = held.tenant_view();
        next.hand_over(to.to_owned());
        let longest = self.orgs.records.keys().max_by_key(|org| org.len());
        let sync = SystemCmd::SyncTenantRoot {
            org: longest.cloned().unwrap_or_default(),
            base: u64::MAX,
            through: u64::MAX,
            records: vec![RootRecord::Package {
                name: package.to_owned(),
                record: Some(next),
            }],
            session: None,
        };
        if oversized(&sync).is_some() {
            return Err(Rejection::quota(
                "releases of this package after a handover: uninstall one no app runs",
            ));
        }
        Ok(())
    }

    /// `signer` bound to `org` keeps the keys of the organization, of its owner's organizations
    /// and of the cluster within their bounds. A key the organization already binds passes, and
    /// one the cluster knows does not count again toward [`MAX_PUBLISHER_KEYS`]. Apply does not
    /// judge it.
    fn check_publisher_key(&self, signer: &str, org: &str) -> Result<(), Rejection> {
        let (bound, unbound) = (&self.packages.publishers, &self.packages.unbound_publishers);
        let held = bound.get(signer);
        if held.is_some_and(|b| b.org == org) {
            return Ok(());
        }
        let mut keys: BTreeMap<&str, usize> = BTreeMap::new();
        for binding in bound.values() {
            *keys.entry(&binding.org).or_default() += 1;
        }
        if keys
            .get(org)
            .is_some_and(|n| *n >= MAX_PUBLISHER_KEYS_PER_ORG)
        {
            return Err(Rejection::quota("publisher keys in this organization"));
        }
        if let Some(owner) = self.orgs.records.get(org).and_then(owner_of) {
            let owns = |org: &str| {
                let organization = self.orgs.records.get(org);
                organization.is_some_and(|o| o.role(owner) == Some(OrgRole::Owner))
            };
            let owned: usize = keys
                .iter()
                .filter(|(org, _)| owns(org))
                .map(|(_, n)| n)
                .sum();
            if owned >= MAX_PUBLISHER_KEYS_PER_ACCOUNT {
                return Err(Rejection::quota(
                    "publisher keys in the organizations its owner owns",
                ));
            }
        }
        let known = held.is_some() || unbound.contains_key(signer);
        if !known && bound.len() + unbound.len() >= MAX_PUBLISHER_KEYS {
            return Err(Rejection::quota("publisher keys on this cluster"));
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
    use super::super::{tenant_sync, PublisherBinding, RejectionKind, SystemMachine};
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
        if !s.packages.records.contains_key("p") {
            let p = PackageRecord::new("p".into(), SIGNER.into(), "a".into());
            let _none = s.packages.records.insert("p".into(), p);
        }
        // In place: a copy for each release takes a full record's test past its time limit.
        let p = s.packages.records.get_mut("p").unwrap();
        let _new = p.versions.insert(release.version.clone(), release);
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

    /// Releases with versions of `version` bytes, as many as are admitted.
    fn filled(version: usize) -> SystemState {
        let mut s = SystemState::default();
        let mut n = 0;
        // In large steps first: each check measures the whole record.
        for step in [1024, 256, 64, 16, 4, 1] {
            loop {
                let of = |n| release(&format!("1.0.{n:0>w$}", w = version - 4), "P");
                let mut more = s.clone();
                (n..n + step - 1).for_each(|n| record(&mut more, of(n)));
                if !admits(&more, &of(n + step - 1)) {
                    break;
                }
                record(&mut more, of(n + step - 1));
                (s, n) = (more, n + step);
            }
        }
        s
    }

    fn handover() -> SystemCmd {
        let proof = crate::system::PublisherProof {
            public_key: String::new(),
            signature: String::new(),
        };
        SystemCmd::HandOverPackage {
            package: "p".into(),
            from: SIGNER.into(),
            to: SIGNER.replace("2doK", "2doL"),
            cluster: "c".into(),
            proof: proof.clone(),
            to_proof: proof,
            actor: "a".into(),
            standing: None,
        }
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
        for version in [9, 400] {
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

    /// A handover keeps each version's name once more. One whose record would not fit an entry is
    /// refused, and its owner may still uninstall a release, after which it is taken.
    #[test]
    fn a_handover_past_one_entry_waits_for_an_uninstall() {
        let mut m = SystemMachine::every_shard("c");
        let [long, short] = ["1".repeat(380_000), "1.0.0".into()].map(|version| PackageVersion {
            installed_by: "a".into(),
            ..release(&version, "P")
        });
        assert!(admits(&m.state, &long));
        record(&mut m.state, long.clone());
        record(&mut m.state, short);
        let refused = m.state.check_state_caps(&handover()).unwrap_err();
        assert_eq!(refused.kind(), RejectionKind::QuotaExceeded);
        assert!(refused.to_string().contains("uninstall one"), "{refused}");

        let uninstall = SystemCmd::UninstallPackage {
            package: "p".into(),
            version: Some(long.version),
            actor: "a".into(),
        };
        m.state.check_state_caps(&uninstall).unwrap();
        let _gone = m.run_unproven(uninstall).unwrap();
        m.state.check_state_caps(&handover()).unwrap();
    }

    /// A package filled to the bound may still change its key.
    #[test]
    fn a_full_package_is_handed_over() {
        filled(9).check_state_caps(&handover()).unwrap();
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

    fn key(n: usize) -> String {
        format!("did:key:z6Mk{n:0>44}")
    }

    /// Whether key `n` may be bound to `org`.
    fn binds(s: &SystemState, n: usize, org: &str) -> bool {
        let judged = s.check_state_caps(&SystemCmd::BindPublisher {
            signer_id: key(n),
            org: org.into(),
            cluster: "c".into(),
            proof: crate::system::PublisherProof {
                public_key: String::new(),
                signature: String::new(),
            },
            actor: "alice".into(),
            consent: Value::Null,
            standing: None,
        });
        let refused = judged.map_err(|e| e.kind());
        assert!(matches!(
            refused,
            Ok(()) | Err(RejectionKind::QuotaExceeded)
        ));
        refused.is_ok()
    }

    fn bound_to(s: &mut SystemState, keys: std::ops::Range<usize>, org: &str) {
        for n in keys {
            let binding = PublisherBinding {
                org: org.into(),
                generation: 1,
            };
            let _new = s.packages.publishers.insert(key(n), binding);
        }
    }

    /// The number of publisher keys an organization binds is bounded, and so is the number its
    /// owner's organizations bind; another account's organization has bounds of its own.
    #[test]
    fn publisher_keys_are_bounded_per_organization_and_account() {
        let mut s = machine().state;
        for (id, owner) in [("org3", "alice"), ("other", "bob")] {
            let o = new_org(id.into(), id.into(), owner.into(), None);
            let _prev = s.orgs.records.insert(id.into(), o);
        }
        bound_to(&mut s, 0..MAX_PUBLISHER_KEYS_PER_ORG - 1, "org");
        assert!(binds(&s, 1_000, "org"));
        bound_to(&mut s, 0..MAX_PUBLISHER_KEYS_PER_ORG, "org");
        assert!(!binds(&s, 1_000, "org"));
        assert!(binds(&s, 0, "org"), "a key it binds is bound again");

        assert!(binds(&s, 1_000, "org2"));
        let rest = MAX_PUBLISHER_KEYS_PER_ORG..MAX_PUBLISHER_KEYS_PER_ACCOUNT;
        bound_to(&mut s, rest, "org2");
        assert!(!binds(&s, 1_000, "org3"));
        assert!(binds(&s, 1_000, "other"));
    }

    /// The number of publisher keys a cluster knows is bounded, the unbound ones included; one
    /// it knows is bound again, also past the bound.
    #[test]
    fn publisher_keys_are_bounded_on_the_cluster() {
        let mut s = machine().state;
        for n in 1..MAX_PUBLISHER_KEYS - 1 {
            let _new = s.packages.unbound_publishers.insert(key(n), 1);
        }
        bound_to(&mut s, 0..1, "org2");
        assert!(binds(&s, 20_000, "org"));
        let _new = s.packages.unbound_publishers.insert(key(20_001), 1);
        assert!(!binds(&s, 20_000, "org"));
        assert!(binds(&s, 1, "org"));

        let _new = s.packages.unbound_publishers.insert(key(20_002), 1);
        assert!(!binds(&s, 20_000, "org"));
        assert!(binds(&s, 1, "org"));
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
