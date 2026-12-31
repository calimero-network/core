//! Read-only reports of what each app runs and which mero-tee releases may
//! hold its data: for the operator (`GET /ops/apps`, `/ops/orgs`), for an
//! organization's members (`GET /orgs/{org}/apps`) and for an account's own
//! apps (`GET /auth/apps`). Built from the system state alone; nothing here
//! writes or decides anything.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::Bound;

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine as _;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::error::ApiError;
use crate::runtime::NodeRuntime;
use crate::system::{
    compare_versions, Authority, PackageRef, PackageVersion, SystemState, OPERATOR,
};
use crate::types::{AppRecord, OrgRole, UpgradeRecord};

/// The most apps (or organizations) one page of a report answers.
pub const MAX_REPORT_PAGE: usize = 100;

/// The longest cursor a list accepts, in characters.
pub const MAX_CURSOR_CHARS: usize = 512;

/// The most newer releases a member's report lists per app (the newest).
pub const MAX_AVAILABLE_VERSIONS: usize = 16;

/// Who reads a report, which decides what it may name.
#[derive(Clone, Copy, Debug)]
pub enum Reader<'a> {
    /// The operator: ids, digests, releases and kinds. Never a name, an
    /// account, or a package release it could not see anyway
    /// ([`SystemState::sees_release`]).
    Operator,
    /// An account reading apps it reaches or manages.
    Account(&'a str),
}

impl Reader<'_> {
    fn who(&self) -> &str {
        match self {
            Self::Operator => OPERATOR,
            Self::Account(a) => a,
        }
    }
}

/// Who made an upgrade, by kind. The kind is judged against the app's and its
/// organization's owners as they stand when the report is read.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum ActorKind {
    /// The app's owner, or, for an organization's app, the organization's owner.
    Owner,
    /// Another account (an organization's member holding `MANAGE_PACKAGE`).
    Member,
    /// The operator, through the Ops API.
    Operator,
}

/// The kind of the actor `by` (an account, or [`OPERATOR`]) of an upgrade of `app`.
#[must_use]
pub fn actor_kind(s: &SystemState, app: &AppRecord, by: &str) -> ActorKind {
    if by == OPERATOR {
        return ActorKind::Operator;
    }
    let org_owner = s
        .orgs
        .records
        .get(&app.org)
        .is_some_and(|o| o.role(by) == Some(OrgRole::Owner));
    if by == app.owner || org_owner {
        ActorKind::Owner
    } else {
        ActorKind::Member
    }
}

/// A package release, as a report names it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseName {
    pub package: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub service: Option<String>,
}

/// The release `app` runs, if `reader` may read it: the one its record names
/// (`AppRecord::release`, set at create and at every upgrade), else, for a
/// record from before or a raw upload, the only one its bundle ships in
/// ([`release_of_bundle`]).
#[must_use]
pub fn release_of_app(s: &SystemState, app: &AppRecord, reader: Reader<'_>) -> Option<ReleaseName> {
    match &app.release {
        Some(r) => named_release(s, r, reader).or_else(|| uninstalled_release(s, app, r, reader)),
        None => release_of_bundle(s, &app.bundle, reader),
    }
}

/// The release `app`'s record names once it is no longer installed: no record is left to
/// judge, so an account that reaches the app reads its name, as it would have before.
fn uninstalled_release(
    s: &SystemState,
    app: &AppRecord,
    r: &PackageRef,
    reader: Reader<'_>,
) -> Option<ReleaseName> {
    let Reader::Account(who) = reader else {
        return None;
    };
    let installed = s
        .packages
        .records
        .get(&r.package)
        .is_some_and(|p| p.versions.contains_key(&r.version));
    (!installed && s.may_reach(app, Some(who), s.orgs.records.get(&app.org))).then(|| ReleaseName {
        package: r.package.clone(),
        version: r.version.clone(),
        service: r.service.clone(),
    })
}

/// Release `r`, if installed and `reader` may read it ([`SystemState::reads_release`]).
fn named_release(s: &SystemState, r: &PackageRef, reader: Reader<'_>) -> Option<ReleaseName> {
    let v = s
        .packages
        .records
        .get(&r.package)?
        .versions
        .get(&r.version)?;
    s.reads_release(&r.package, v, reader.who())
        .then(|| ReleaseName {
            package: r.package.clone(),
            version: r.version.clone(),
            service: r.service.clone(),
        })
}

/// The package release that ships bundle `hash`, if `reader` may see it and no
/// other release ships the same WASM: releases may share one, so a record that
/// does not name its release is not guessed at.
#[must_use]
pub fn release_of_bundle(s: &SystemState, hash: &str, reader: Reader<'_>) -> Option<ReleaseName> {
    named_release(s, &s.sole_release_of(hash)?, reader)
}

/// Every release of `current`'s package newer than it, shipping its service,
/// that `sees` admits (one the reader may see and so upgrade to; one with the same
/// WASM too: its frontend may differ), oldest first.
pub fn newer_versions<'s>(
    s: &'s SystemState,
    current: &ReleaseName,
    sees: impl Fn(&PackageVersion) -> bool,
) -> Vec<&'s PackageVersion> {
    let Some(p) = s.packages.records.get(&current.package) else {
        return Vec::new();
    };
    let service = current.service.clone().unwrap_or_default();
    let mut newer: Vec<&PackageVersion> = p
        .versions
        .values()
        .filter(|v| sees(v))
        .filter(|v| v.app_parts().contains_key(&service))
        .filter(|v| compare_versions(&v.version, &current.version).is_gt())
        .collect();
    newer.sort_by(|a, b| compare_versions(&a.version, &b.version));
    newer
}

/// Why `app` cannot be upgraded to release `v` of its package (service
/// `service`), as the upgrade would refuse it, or `None` when it can as far
/// as the system state and `runtimes` (each node's, [`crate::runtime`]) tell:
///
/// - `authority`: `v` is upgraded by its publisher and the app by its owner
///   (`SystemState::upgrade_keeps_authority`);
/// - `runtime`: a replica's node runs a runtime older than `v`'s
///   `minRuntimeVersion`, with each such node (`409 RUNTIME_TOO_OLD`).
///
/// Who may upgrade, and release deadlines, are the same for every release
/// of the package, so they decide whether to upgrade, not which release to.
fn blocked(
    s: &SystemState,
    app: &AppRecord,
    package: &str,
    v: &PackageVersion,
    service: &str,
    runtimes: &BTreeMap<u64, NodeRuntime>,
) -> Option<Value> {
    v.services.get(service)?;
    let to = PackageRef {
        package: package.to_owned(),
        version: v.version.clone(),
        service: Some(service.to_owned()),
        compute: false,
    };
    if s.governance().app_upgrades != Authority::Operator
        && !s.upgrade_keeps_authority(s.governing_release(app), Some(&to))
    {
        return Some(json!({
            "reason": "authority",
            "message": "an app whose owner upgrades it is not moved to a release its publisher upgrades",
        }));
    }
    let min = v
        .min_runtime_version
        .as_deref()
        .and_then(crate::runtime::required)?;
    let short = crate::runtime::short_of(&app.replicas, runtimes, &min);
    if short.is_empty() {
        return None;
    }
    let what = format!("{package}@{}", v.version);
    let message = crate::runtime::refusal(&what, &min, short.clone()).message;
    Some(json!({
        "reason": "runtime",
        "message": message,
        "minRuntimeVersion": min.to_string(),
        "nodes": short,
    }))
}

/// The newest of `newer` (oldest first, as [`newer_versions`] lists them) that `app`,
/// running `current`, can be upgraded to as far as the system state and `runtimes`
/// tell (`blocked`): what a report names `latestReachable`.
#[must_use]
pub fn newest_reachable<'v>(
    s: &SystemState,
    app: &AppRecord,
    current: &ReleaseName,
    newer: &[&'v PackageVersion],
    runtimes: &BTreeMap<u64, NodeRuntime>,
) -> Option<&'v PackageVersion> {
    let service = current.service.clone().unwrap_or_default();
    newer
        .iter()
        .rev()
        .find(|r| blocked(s, app, &current.package, r, &service, runtimes).is_none())
        .copied()
}

/// Set the entry `v` of `app` (running `current`) up with the releases
/// `account` may upgrade it to: `availableVersions`, the newest
/// [`MAX_AVAILABLE_VERSIONS`] newer ones, oldest first; `latestReachable`, the
/// newest of all of them the upgrade would take ([`blocked`]), or `null`; and,
/// when the newest is not that one, `latestBlocked`: its version and why.
fn upgrade_targets(
    s: &SystemState,
    app: &AppRecord,
    current: Option<&ReleaseName>,
    account: &str,
    runtimes: &BTreeMap<u64, NodeRuntime>,
    v: &mut Value,
) {
    let newer = current.map_or_else(Vec::new, |r| {
        newer_versions(s, r, |v| s.sees_release(v, account))
    });
    let skip = newer.len().saturating_sub(MAX_AVAILABLE_VERSIONS);
    v["availableVersions"] = json!(newer
        .iter()
        .skip(skip)
        .map(|r| r.version.as_str())
        .collect::<Vec<_>>());
    let Some(current) = current else {
        v["latestReachable"] = Value::Null;
        return;
    };
    let service = current.service.clone().unwrap_or_default();
    let why = |r: &PackageVersion| blocked(s, app, &current.package, r, &service, runtimes);
    let reachable = newest_reachable(s, app, current, &newer, runtimes);
    v["latestReachable"] = json!(reachable.map(|r| r.version.as_str()));
    if let Some(latest) = newer.last() {
        if let Some(mut b) = why(latest) {
            b["version"] = json!(latest.version);
            v["latestBlocked"] = b;
        }
    }
}

/// A bundle as a report names it: its digest, and its release if visible
/// (`release` when the record names it, else inferred from the bundle).
fn bundle_json(
    s: &SystemState,
    hash: &str,
    release: Option<&PackageRef>,
    reader: Reader<'_>,
) -> Value {
    let mut v = json!({ "bundle": hash });
    let named = match release {
        Some(r) => named_release(s, r, reader),
        None => release_of_bundle(s, hash, reader),
    };
    if let Some(r) = named {
        v["package"] = json!(r.package);
        v["version"] = json!(r.version);
    }
    v
}

fn last_upgrade_json(
    s: &SystemState,
    app: &AppRecord,
    u: &UpgradeRecord,
    reader: Reader<'_>,
) -> Value {
    let mut v = json!({
        "from": bundle_json(s, &u.from, u.from_release.as_ref(), reader),
        "to": bundle_json(s, &u.to, u.to_release.as_ref(), reader),
        "at": u.at,
        "ok": u.ok,
        "actorKind": actor_kind(s, app, &u.by),
    });
    // The class it applied as, judged where it applied (`UpgradeApp::class`).
    if let Some(class) = &u.class {
        v["class"] = json!(class);
    }
    // The account, an app's own error text and the run are its members'
    // to read, not the operator's.
    if let Reader::Account(_) = reader {
        v["actor"] = json!(u.by);
        if !u.error.is_null() {
            v["error"] = u.error.clone();
        }
        if let Some(run) = &u.run {
            v["run"] = json!(run);
        }
        // The upgrade key that made it, in place of a passkey.
        if let Some(key) = &u.api_key {
            v["apiKey"] = json!(key);
        }
        if !u.reasons.is_empty() {
            v["reasons"] = json!(u.reasons);
        }
        // The first of two approvers of a red update.
        if let Some(by) = &u.approved_by {
            v["approvedBy"] = json!(by);
        }
    }
    v
}

/// The scope whose approvals cover `app`: its organization.
fn scope_json(s: &SystemState, app: &AppRecord, reader: Reader<'_>) -> Value {
    let mut scope = json!({ "kind": "org", "org": app.org });
    // A restore of such an app is refused: told here, the operator does not begin one.
    if matches!(reader, Reader::Operator) && s.joint_owns(s.orgs.records.get(&app.org)) {
        scope["joint"] = json!(true);
    }
    scope
}

/// A set of approved releases; `null` when none was ever recorded (state
/// from before approvals), which leaves the apps unrestricted.
fn approved_json(set: Option<&BTreeSet<String>>) -> Value {
    set.map_or(Value::Null, |s| json!(s))
}

/// Who upgrades `app`: `operator` where the cluster gives it app upgrades, else `owner`
/// (the owner and admins of its organization).
fn upgrades_held_by(s: &SystemState, _app: &AppRecord) -> &'static str {
    if s.governance().app_upgrades == Authority::Operator {
        "operator"
    } else {
        "owner"
    }
}

/// Whose approvals decide which releases hold `app`
/// (`SystemState::approved_for_release`): `operator` where the cluster gives
/// it release approvals, else `publisher` once the package's key is bound
/// to an organization, else `owner` (the app's organization or account).
fn releases_approved_by(s: &SystemState, app: &AppRecord) -> &'static str {
    if s.governance().releases == Authority::Operator {
        "operator"
    } else if s.publisher_of(s.governing_release(app)).is_some() {
        "publisher"
    } else {
        "owner"
    }
}

/// One app's entry. `releases` is each node's attested release, and
/// `runtimes` each node's runtime, as known.
#[must_use]
pub fn app_json(
    s: &SystemState,
    app: &AppRecord,
    releases: &BTreeMap<u64, Option<String>>,
    runtimes: &BTreeMap<u64, NodeRuntime>,
    reader: Reader<'_>,
) -> Value {
    let current = release_of_app(s, app, reader);
    let replicas: Vec<Value> = app
        .replicas
        .iter()
        .map(|id| {
            let release = releases.get(id).cloned().flatten();
            let approved = s.release_may_hold(app, release.as_deref());
            json!({ "node": id, "release": release, "approved": approved })
        })
        .collect();
    let mut v = json!({
        "app": app.app_id,
        "group": app.group,
        "scope": scope_json(s, app, reader),
        "bundle": app.bundle,
        "package": current.as_ref().map(|r| json!({ "package": r.package, "version": r.version })),
        "publisher": current
            .as_ref()
            .and_then(|r| s.packages.records.get(&r.package))
            .map(|p| json!({ "signer": p.signer_id, "org": s.publisher_for_package(&p.name, &p.signer_id) })),
        "upgradesHeldBy": upgrades_held_by(s, app),
        "releasesApprovedBy": releases_approved_by(s, app),
        "lastUpgrade": app.last_upgrade.as_ref().map(|u| last_upgrade_json(s, app, u, reader)),
        "approvedReleases": approved_json(s.approved_releases(app)),
        "replicas": replicas,
    });
    if let Reader::Account(account) = reader {
        v["name"] = json!(app.name);
        if let Some(team) = app.access.the_team() {
            v["team"] = json!(team);
        }
        if let Some(r) = &current {
            v["package"]["service"] = json!(r.service);
        }
        upgrade_targets(s, app, current.as_ref(), account, runtimes, &mut v);
    }
    v
}

/// The cursor that resumes a list after the item keyed `key`: opaque to clients. A key that may
/// exceed 384 bytes pages by position ([`position_page`]) instead.
#[must_use]
pub fn cursor_of(key: &str) -> String {
    let cursor = URL_SAFE_NO_PAD.encode(key);
    debug_assert!(cursor.len() <= MAX_CURSOR_CHARS, "a key too long to resume");
    cursor
}

/// The key a cursor resumes after; `400 BAD_CURSOR` for one this node did not make.
pub fn key_of(cursor: &str) -> Result<String, ApiError> {
    let bad = || ApiError::bad_request("BAD_CURSOR", "not a cursor of this list");
    if cursor.is_empty() || cursor.len() > MAX_CURSOR_CHARS {
        return Err(bad());
    }
    let bytes = URL_SAFE_NO_PAD.decode(cursor).map_err(|_| bad())?;
    String::from_utf8(bytes).map_err(|_| bad())
}

/// One page of `items`, which are in ascending `key` order: those after the key `after`, at
/// most `limit`, and the cursor of the next page when more remain. A newest-first list keys
/// its items so that newer ones sort first.
pub fn page_of<T>(
    items: impl IntoIterator<Item = T>,
    after: Option<&str>,
    limit: usize,
    key: impl Fn(&T) -> String,
) -> (Vec<T>, Option<String>) {
    let mut page: Vec<T> = items
        .into_iter()
        .filter(|i| after.is_none_or(|a| key(i).as_str() > a))
        .take(limit.saturating_add(1))
        .collect();
    let next = (page.len() > limit)
        .then(|| {
            page.truncate(limit);
            page.last().map(|i| cursor_of(&key(i)))
        })
        .flatten();
    (page, next)
}

/// One page of `items` by position: the cursor names the last item's place, not its key, so a
/// key of any length pages (an immutable list; one that changes between pages shifts places).
pub fn position_page<T>(
    items: impl IntoIterator<Item = T>,
    after: Option<&str>,
    limit: usize,
) -> (Vec<T>, Option<String>) {
    let (page, next) = page_of(items.into_iter().enumerate(), after, limit, |(i, _)| {
        format!("{i:020}")
    });
    (page.into_iter().map(|(_, t)| t).collect(), next)
}

/// One page of `items` (oldest first), newest first by `at`; items with the same `at` come in
/// the order of their digests, not of their arrival. A key is the time, a digest of the item and
/// how many equal items (same `at` and content) are newer, so the oldest dropped between two
/// pages moves no other's key, and neither does an item added unless it equals one already
/// there: that moves the older copies' keys one place on, and the next page may repeat one (a
/// list with no stored sequence number).
pub fn newest_first_page<T: Serialize>(
    items: impl IntoIterator<Item = T>,
    at: impl Fn(&T) -> u64,
    after: Option<&str>,
    limit: usize,
) -> (Vec<T>, Option<String>) {
    let mut newer = BTreeMap::<String, u64>::new();
    let mut keyed: Vec<(String, T)> = items
        .into_iter()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .map(|i| {
            let digest = calimero_identity::b64url(&calimero_identity::sha256(
                &serde_json::to_vec(&i).unwrap_or_default(),
            ));
            let base = format!("{:020}:{digest}", u64::MAX - at(&i));
            let n = newer.entry(base.clone()).or_default();
            *n += 1;
            (format!("{base}:{:020}", *n - 1), i)
        })
        .collect();
    keyed.sort_by(|a, b| a.0.cmp(&b.0));
    let (page, next) = page_of(keyed, after, limit, |(k, _)| k.clone());
    (page.into_iter().map(|(_, i)| i).collect(), next)
}

/// One page of `s.apps` after the id `after`: those `keep` admits, at most `limit`,
/// and the cursor of the next page when more remain.
pub fn page<'a>(
    s: &'a SystemState,
    after: Option<&str>,
    limit: usize,
    keep: impl Fn(&AppRecord) -> bool,
) -> (Vec<&'a AppRecord>, Option<String>) {
    let start = after.map_or(Bound::Unbounded, |a| Bound::Excluded(a.to_owned()));
    let mut apps: Vec<&AppRecord> = s
        .apps
        .records
        .range((start, Bound::Unbounded))
        .map(|(_, a)| a)
        .filter(|a| keep(a))
        .take(limit.saturating_add(1))
        .collect();
    let next = (apps.len() > limit).then(|| {
        apps.truncate(limit);
        apps.last().map(|a| cursor_of(&a.app_id))
    });
    (apps, next.flatten())
}

/// The releases the cluster's nodes run, each with how many nodes run it and
/// whether `approved` holds it (`None`: unrestricted).
#[must_use]
pub fn cluster_releases(
    releases: &BTreeMap<u64, Option<String>>,
    approved: Option<&BTreeSet<String>>,
) -> Vec<ClusterRelease> {
    let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
    for r in releases.values().flatten() {
        *counts.entry(r.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .map(|(release, nodes)| ClusterRelease {
            release: release.to_owned(),
            nodes: nodes as u64,
            approved: approved.is_none_or(|set| set.contains(release)),
        })
        .collect()
}

/// A mero-tee release the cluster's nodes run: how many run it, and whether the scope approved
/// it (`true` where nothing was ever recorded).
#[derive(Debug, Serialize, Deserialize)]
pub struct ClusterRelease {
    release: String,
    nodes: u64,
    approved: bool,
}

/// An approved set as a report shows it.
#[must_use]
pub fn approved_releases(set: Option<&BTreeSet<String>>) -> Option<Vec<String>> {
    set.map(|s| s.iter().cloned().collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Org;

    #[test]
    fn a_list_pages_by_cursor_to_its_end() {
        let items: Vec<String> = ["a", "b", "c", "d", "e"].map(str::to_owned).to_vec();
        let key = |i: &String| i.clone();
        let (first, next) = page_of(items.clone(), None, 2, key);
        assert_eq!(first, ["a", "b"]);
        let after = key_of(&next.unwrap()).unwrap();
        let (second, next) = page_of(items.clone(), Some(&after), 2, key);
        assert_eq!(second, ["c", "d"]);
        let after = key_of(&next.unwrap()).unwrap();
        let (last, next) = page_of(items, Some(&after), 2, key);
        assert_eq!(last, ["e"]);
        assert_eq!(next, None);
    }

    #[test]
    fn an_exact_last_page_has_no_next() {
        let (page, next) = page_of(vec!["a".to_owned(), "b".to_owned()], None, 2, Clone::clone);
        assert_eq!((page.len(), next), (2, None));
    }

    #[test]
    fn a_cursor_this_node_did_not_make_is_refused() {
        for bad in ["!!", "a b", "", &"A".repeat(MAX_CURSOR_CHARS + 1)] {
            assert_eq!(key_of(bad).unwrap_err().code, "BAD_CURSOR", "{bad}");
        }
        assert_eq!(key_of(&cursor_of("k:1")).unwrap(), "k:1");
        assert!(
            key_of(&URL_SAFE_NO_PAD.encode([0xff, 0xfe])).is_err(),
            "not UTF-8"
        );
    }

    #[test]
    fn evicting_the_oldest_of_identical_entries_repeats_none() {
        let entry = |at: u64| (at, "same");
        let at = |e: &(u64, &str)| e.0;
        let all = vec![entry(5), entry(5), entry(5)];
        let (first, next) = newest_first_page(all.clone(), at, None, 1);
        assert_eq!(first.len(), 1);
        let after = key_of(&next.unwrap()).unwrap();
        let (rest, _) = newest_first_page(all[1..].to_vec(), at, Some(&after), 10);
        assert_eq!(
            first.len() + rest.len(),
            2,
            "the oldest was evicted, not read"
        );
    }

    #[test]
    fn a_new_entry_between_pages_repeats_none() {
        let at = |e: &(u64, &str)| e.0;
        let mut all = vec![(1, "a"), (2, "b")];
        let (first, next) = newest_first_page(all.clone(), at, None, 1);
        all.push((3, "c"));
        let after = key_of(&next.unwrap()).unwrap();
        let (rest, _) = newest_first_page(all, at, Some(&after), 10);
        assert_eq!(
            (first[0].1, rest.iter().map(|e| e.1).collect::<Vec<_>>()),
            ("b", vec!["a"])
        );
    }

    #[test]
    fn a_position_page_reaches_every_item_whatever_its_length() {
        for len in [300, 384, 385, 600] {
            let items: Vec<String> = (0..5).map(|i| format!("{i}{}", "p".repeat(len))).collect();
            let (mut seen, mut after) = (Vec::new(), None);
            loop {
                let (page, next) = position_page(items.clone(), after.as_deref(), 2);
                seen.extend(page);
                match next {
                    Some(c) => after = Some(key_of(&c).expect("a cursor it issued")),
                    None => break,
                }
            }
            assert_eq!(seen, items, "len {len}");
        }
    }

    fn app(owner: &str, org: Option<&str>) -> AppRecord {
        serde_json::from_value(json!({
            "appId": "a", "name": "n", "group": 2, "bundle": "b", "owner": owner,
            // Without one named, its owner's personal organization.
            "org": org.map_or_else(|| format!("p-{owner}"), str::to_owned),
            "replicas": [1], "createdAt": 0,
        }))
        .unwrap()
    }

    #[test]
    fn actor_kinds_follow_the_apps_and_organizations_owners() {
        let mut s = SystemState::default();
        let mut o: Org = serde_json::from_value(json!({
            "orgId": "o", "name": "Acme", "members": { "boss": "owner", "m": "member" },
            "teams": {},
        }))
        .unwrap();
        o.org_id = "o".into();
        let _prev = s.orgs.records.insert("o".into(), o);
        let personal = app("alice", None);
        assert_eq!(actor_kind(&s, &personal, "alice"), ActorKind::Owner);
        assert_eq!(actor_kind(&s, &personal, OPERATOR), ActorKind::Operator);
        let org_app = app("m", Some("o"));
        assert_eq!(actor_kind(&s, &org_app, "boss"), ActorKind::Owner);
        assert_eq!(actor_kind(&s, &org_app, "m"), ActorKind::Owner);
        assert_eq!(actor_kind(&s, &org_app, "other"), ActorKind::Member);
    }

    /// Two releases of one package shipping the same WASM `b`, recorded from
    /// the first (as an upload records it).
    fn shared_wasm() -> SystemState {
        let version = |v: &str| {
            json!({
                "version": v, "mpk": "m", "mpkSize": 1, "source": "upload",
                "services": { "": "b" }, "installedBy": "alice", "installedAt": 0,
            })
        };
        let mut s = SystemState::default();
        let p = serde_json::from_value(json!({
            "name": "p", "signerId": "k", "owner": "alice",
            "versions": { "1.0.0": version("1.0.0"), "1.1.0": version("1.1.0") },
        }))
        .unwrap();
        let _prev = s.packages.records.insert("p".into(), p);
        let b = serde_json::from_value(json!({
            "hash": "b", "size": 1, "uploadedBy": "alice",
            "package": { "package": "p", "version": "1.0.0" },
        }))
        .unwrap();
        let _prev = s.packages.bundles.insert("b".into(), b);
        s
    }

    /// An app record written before `release` existed (on disk, or in a
    /// log entry of an older node) loads without it, writes as it read, and
    /// its release is inferred from its bundle; one that names its release
    /// is reported at that release, whatever else ships its WASM.
    #[test]
    fn a_record_without_its_release_falls_back_to_its_bundle() {
        let s = shared_wasm();
        let reader = Reader::Account("alice");
        let old = app("alice", None);
        assert_eq!(old.release, None);
        assert!(serde_json::to_value(&old).unwrap().get("release").is_none());
        // Two releases ship the WASM: which one runs is not guessed.
        assert_eq!(release_of_app(&s, &old, reader), None);
        let v = app_json(&s, &old, &BTreeMap::new(), &BTreeMap::new(), reader);
        assert!(v["package"].is_null(), "{v}");
        // One release ships it: that is the one.
        let mut sole = s.clone();
        let _gone = sole
            .packages
            .records
            .get_mut("p")
            .unwrap()
            .versions
            .remove("1.1.0");
        let r = release_of_app(&sole, &old, reader).unwrap();
        assert_eq!(r.version, "1.0.0");
        let v = app_json(&sole, &old, &BTreeMap::new(), &BTreeMap::new(), reader);
        assert_eq!(v["package"]["version"], json!("1.0.0"), "{v}");

        let mut named = old;
        named.release = Some(PackageRef {
            package: "p".into(),
            version: "1.1.0".into(),
            service: None,
            compute: false,
        });
        let back: AppRecord =
            serde_json::from_value(serde_json::to_value(&named).unwrap()).unwrap();
        assert_eq!(back.release, named.release);
        let v = app_json(&s, &named, &BTreeMap::new(), &BTreeMap::new(), reader);
        assert_eq!(v["package"]["version"], json!("1.1.0"), "{v}");
        assert_eq!(v["availableVersions"], json!([]), "{v}");
        // A release the reader may not see is not named, nor guessed.
        let v = app_json(
            &s,
            &named,
            &BTreeMap::new(),
            &BTreeMap::new(),
            Reader::Operator,
        );
        assert_eq!(v["package"], Value::Null, "{v}");
    }

    /// An app that names no release, whose WASM a public and a private release both ship, is
    /// reported to one who only reaches it at the public one, never the private sibling, even
    /// when its bundle was recorded from that one; a private one alone names nothing.
    #[test]
    fn reaching_an_app_by_its_bundle_never_names_a_private_sibling() {
        let version = |v: &str, visibility: &str| {
            json!({
                "version": v, "mpk": v, "mpkSize": 1, "source": "upload",
                "services": { "": "b" }, "installedBy": "alice", "installedAt": 0,
                "visibility": visibility, "orgs": ["acme"],
            })
        };
        let mut s = SystemState::default();
        for who in ["alice", "bob"] {
            let _prev = s.accounts.records.insert(
                who.into(),
                serde_json::from_value(
                    json!({ "accountId": who, "name": who, "createdAt": 0, "passkeys": [] }),
                )
                .unwrap(),
            );
        }
        let acme: Org = serde_json::from_value(json!({
            "orgId": "acme", "name": "Acme", "members": { "alice": "owner" }, "teams": {},
        }))
        .unwrap();
        let _prev = s.orgs.records.insert("acme".into(), acme);
        let p = serde_json::from_value(json!({
            "name": "p", "signerId": "k", "owner": "alice",
            "versions": {
                "1.0.0": version("1.0.0", "public"),
                "1.1.0": version("1.1.0", "private"),
            },
        }))
        .unwrap();
        let _prev = s.packages.records.insert("p".into(), p);
        let b = serde_json::from_value(json!({
            "hash": "b", "size": 1, "uploadedBy": "alice",
            "package": { "package": "p", "version": "1.1.0" },
        }))
        .unwrap();
        let _prev = s.packages.bundles.insert("b".into(), b);
        let mut a = app("alice", Some("acme"));
        a.access = serde_json::from_value(json!([{ "kind": "anyone" }])).unwrap();
        let _prev = s.apps.records.insert("a".into(), a.clone());

        let bob = Reader::Account("bob");
        let alice = Reader::Account("alice");
        assert_eq!(
            release_of_app(&s, &a, bob),
            None,
            "two releases ship it: no guess"
        );
        assert_eq!(
            release_of_app(&s, &a, alice),
            None,
            "two releases ship it: no guess"
        );
        let _gone = s
            .packages
            .records
            .get_mut("p")
            .unwrap()
            .versions
            .remove("1.0.0");
        assert_eq!(release_of_app(&s, &a, bob), None);
        assert_eq!(
            release_of_app(&s, &a, alice).unwrap().version,
            "1.1.0",
            "a member of the organization it is for"
        );
    }

    /// An upgrade record from before names no releases: its ends are
    /// inferred from their bundles. One that names them is reported as named.
    #[test]
    fn an_upgrade_record_names_the_releases_it_moved_between() {
        let both = shared_wasm();
        let mut s = both.clone();
        let _gone = s
            .packages
            .records
            .get_mut("p")
            .unwrap()
            .versions
            .remove("1.1.0");
        let reader = Reader::Account("alice");
        let a = app("alice", None);
        let old: UpgradeRecord = serde_json::from_value(json!({
            "from": "b", "to": "b", "at": 1, "by": "alice", "ok": true,
        }))
        .unwrap();
        let v = last_upgrade_json(&s, &a, &old, reader);
        assert_eq!(v["from"]["version"], json!("1.0.0"), "{v}");
        assert_eq!(v["to"]["version"], json!("1.0.0"), "{v}");
        let at = |version: &str| PackageRef {
            package: "p".into(),
            version: version.into(),
            service: None,
            compute: false,
        };
        let named = UpgradeRecord {
            from_release: Some(at("1.0.0")),
            to_release: Some(at("1.1.0")),
            ..old
        };
        let v = last_upgrade_json(&both, &a, &named, reader);
        assert_eq!(v["from"]["version"], json!("1.0.0"), "{v}");
        assert_eq!(v["to"]["version"], json!("1.1.0"), "{v}");
    }

    /// The newest release an app can reach is reported whether or not it is
    /// among the newest [`MAX_AVAILABLE_VERSIONS`], with why the latest is
    /// not it; a release recorded without its requirement is judged as before.
    #[test]
    fn the_newest_reachable_release_is_reported_with_why_the_latest_is_not() {
        let mut s = shared_wasm();
        let release = |v: &str, min: Option<&str>| {
            let mut r = json!({
                "version": v, "mpk": v, "mpkSize": 1, "source": "upload",
                "services": { "": "b" }, "installedBy": "alice", "installedAt": 0,
            });
            if let Some(min) = min {
                r["minRuntimeVersion"] = json!(min);
            }
            serde_json::from_value::<PackageVersion>(r).unwrap()
        };
        let versions = &mut s.packages.records.get_mut("p").unwrap().versions;
        versions.clear();
        let _prev = versions.insert("1.0.0".into(), release("1.0.0", None));
        let _prev = versions.insert("1.1.0".into(), release("1.1.0", Some("0.1.0")));
        for minor in 2..=18 {
            let v = format!("1.{minor}.0");
            let _prev = versions.insert(v.clone(), release(&v, Some("9.0.0")));
        }
        let mut a = app("alice", None);
        a.release = Some(PackageRef {
            package: "p".into(),
            version: "1.0.0".into(),
            service: None,
            compute: false,
        });
        a.replicas = vec![1, 2];
        let runtimes = BTreeMap::from([
            (1, NodeRuntime::named("9.1.0")),
            (2, NodeRuntime::named("1.0.0")),
        ]);
        let v = app_json(
            &s,
            &a,
            &BTreeMap::new(),
            &runtimes,
            Reader::Account("alice"),
        );
        let listed = v["availableVersions"].as_array().unwrap();
        assert_eq!(listed.len(), MAX_AVAILABLE_VERSIONS, "{v}");
        assert_eq!(listed[0], json!("1.3.0"), "{v}");
        assert_eq!(v["latestReachable"], json!("1.1.0"), "{v}");
        let blocked = &v["latestBlocked"];
        assert_eq!(blocked["version"], json!("1.18.0"), "{v}");
        assert_eq!(blocked["reason"], json!("runtime"), "{v}");
        assert_eq!(blocked["minRuntimeVersion"], json!("9.0.0"), "{v}");
        assert_eq!(
            blocked["nodes"],
            json!([{ "node": 2, "runtime": "1.0.0" }]),
            "{v}"
        );

        // The replica's node moves to a new enough runtime: the latest is reachable.
        let caught_up = BTreeMap::from([
            (1, NodeRuntime::named("9.1.0")),
            (2, NodeRuntime::named("9.0.0")),
        ]);
        let v = app_json(
            &s,
            &a,
            &BTreeMap::new(),
            &caught_up,
            Reader::Account("alice"),
        );
        assert_eq!(v["latestReachable"], json!("1.18.0"), "{v}");
        assert!(v.get("latestBlocked").is_none(), "{v}");

        // A release recorded without its requirement is not judged by it.
        let versions = &mut s.packages.records.get_mut("p").unwrap().versions;
        let _prev = versions.insert("1.19.0".into(), release("1.19.0", None));
        let v = app_json(
            &s,
            &a,
            &BTreeMap::new(),
            &runtimes,
            Reader::Account("alice"),
        );
        assert_eq!(v["latestReachable"], json!("1.19.0"), "{v}");
        assert!(v.get("latestBlocked").is_none(), "{v}");
    }

    #[test]
    fn pages_are_bounded_and_continue_after_the_last() {
        let mut s = SystemState::default();
        for id in ["a", "b", "c"] {
            let mut a = app("x", None);
            a.app_id = id.into();
            let _prev = s.apps.records.insert(id.into(), a);
        }
        let (apps, next) = page(&s, None, 2, |_| true);
        assert_eq!(apps.len(), 2);
        assert_eq!(next, Some(cursor_of("b")));
        let after = key_of(&next.unwrap()).unwrap();
        let (apps, next) = page(&s, Some(&after), 2, |_| true);
        assert_eq!(
            apps.iter().map(|a| a.app_id.as_str()).collect::<Vec<_>>(),
            ["c"]
        );
        assert_eq!(next, None);
    }
}
