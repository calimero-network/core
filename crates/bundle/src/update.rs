//! Whether an update of an app instance changes where its data can go: **green** or
//! **red**, judged from the signed manifests and embedded ABIs of the releases it runs and
//! would run, over its whole unit (the app and every app it created with `uses` in mode
//! `create`, transitively).
//!
//! The one classifier the node (`GET /apps/{app}/update`, the consent page's upgrade
//! sheet) and the command line (an app's check against an earlier release) call: pure, so
//! both say the same of the same releases.
//!
//! ## Egress
//!
//! A release's egress is the set of destinations its runs may send a request to: its
//! `outbound` prefixes, each origin its served page may connect to (`frontend.connect`,
//! as `https://<origin>/`), and the host each secret it declares is bound to (`https://<host>/`)
//! where no prefix already names that host (a manifest the node installs never has one:
//! [`BundleManifest::check_secrets`] refuses a host no prefix covers). A unit's egress is
//! the union over the app and its members. A destination is covered by another when it is
//! the same `https://` authority and its path is the other's or below it at a `/`
//! ([`covers`], the rule `calimero-outbound` applies to each request).
//!
//! An empty egress means no data leaves Calimero. Any destination outside the cluster is
//! just a destination, whatever runs there: the platform never vouches for an external
//! endpoint, a TEE (such as a private-inference service) included. An app that wants to
//! trust one verifies its attestation in its own code; it is still listed.
//!
//! ## Red and green
//!
//! An update is **red**, and so never applies without a person's approval, when any of
//! these holds ([`Reason`]):
//!
//! - **`signerChanged`**: the app or a member that is in the unit on both sides is signed
//!   by another key: the code is no longer from whoever was trusted with it.
//! - **`egressAdded`**: a destination after the update is covered by none before (members
//!   counted): data may go somewhere it could not.
//! - **`movesLineage`**: a pinned instance moves to a release of another package (the owner's
//!   move off a lineage whose key is lost): from then on it stays on the new one.
//! - **`stateVersionChanged`**: the app or a member declares another state version
//!   (`#[app::state(version = N)]`; a side whose component embeds no ABI counts as a
//!   version of its own): an update runs no migration, so the new code reads data the old
//!   one left in a shape it may not expect.
//! - **`memberAdded`** / **`memberRemoved`**: an app joins or leaves the unit while its
//!   release has egress: a joining member brings destinations of its own, and one that
//!   leaves is no longer upgraded with the unit, so where its data goes leaves this
//!   consent. A member without egress joins or leaves green.
//! - **`delegatedMethodsAdded`**: a release calls a method of another app as the person
//!   (`uses.<name>.methods`) it did not call as them before: a new way to act as the user.
//! - **`secretBindingChanged`**: a release declares a secret it did not, or binds one to
//!   another host, header, format or body field, or to a path its earlier binding did not
//!   cover ([`crate::BundleSecret`]): a credential someone supplied would be sent somewhere,
//!   or in a way, they did not agree to. A binding narrowed to fewer paths stays green.
//!
//! - **`inboundOpened`**: a release takes requests from the internet it did not: a route
//!   it did not declare, a view route that now writes (`call`), an HTTP method a route did
//!   not take, or a route whose signature check is dropped (`verify: "none"`). Removing a
//!   route, or adding a check, stays green.
//!
//! Otherwise it is **green**: the same signers, egress the same or smaller, the same state
//! versions, the same credential bindings or fewer, and no new way to act as the person. New and removed methods are reported
//! (`newMethods`, `removedMethods`) but never make an update red on their own.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    is_outbound_url, path_covers, BundleManifest, BundleSecret, InboundMode, InboundVerify, Lineage,
};

/// What the classifier reads of one release: its identity, where its runs may send
/// requests, how it acts as the person, and its ABI's state version and methods.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Release {
    pub package: String,
    pub version: String,
    /// The publisher key that signed the manifest (`did:key`).
    pub signer: String,
    /// The manifest's `outbound` prefixes.
    #[serde(default)]
    pub outbound: BTreeSet<String>,
    /// The origins its served page may connect to (`frontend.connect`).
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub connect: BTreeSet<String>,
    /// Each declared secret's binding, by secret name.
    #[serde(default)]
    pub secrets: BTreeMap<String, BundleSecret>,
    /// The methods this release calls as the person, by the package of the app it calls
    /// (`uses.<name>.methods`, every reference to that package together).
    #[serde(default)]
    pub delegated: BTreeMap<String, BTreeSet<String>>,
    /// The state version its component's ABI declares; `None` when it declares none or
    /// embeds no ABI.
    #[serde(default)]
    pub state_version: Option<u64>,
    /// The methods its component's ABI declares; `None` when it embeds no ABI.
    #[serde(default)]
    pub methods: Option<BTreeSet<String>>,
    /// Its manifest declares `lineage: pinned`; on the side an instance runs now, whether the
    /// instance is pinned (the node reads it from the record).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub pinned: bool,
    /// Its manifest declares `bytes.egress`: its views may stream bytes to callers outside the
    /// owner and the organization's members, once the owner turns it on.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bytes_egress: bool,
    /// Its inbound routes, by name ([`crate::BundleInbound`]): what the internet may call.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inbound: BTreeMap<String, RouteFacts>,
}

/// What the classifier reads of an inbound route: whether it writes, the HTTP methods it
/// takes, and whether the node checks a signature.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RouteFacts {
    /// `mode: call`.
    pub call: bool,
    pub methods: BTreeSet<String>,
    /// The scheme the node checks, `none` without one.
    pub verify: String,
}

impl RouteFacts {
    /// Whether this route takes a request `before` did not: it writes where `before` read,
    /// takes a method `before` did not, or drops `before`'s signature check.
    fn opens_beyond(&self, before: &Self) -> bool {
        (self.call && !before.call)
            || !self.methods.is_subset(&before.methods)
            || (self.verify == "none" && before.verify != "none")
    }
}

impl Release {
    /// A release's facts from its signed `manifest`, the key that signed it and the
    /// `calimero:abi` JSON its service's component embeds (`None` when it embeds none).
    #[must_use]
    pub fn new(manifest: &BundleManifest, signer: &str, abi: Option<&serde_json::Value>) -> Self {
        let mut delegated: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for u in manifest.uses.iter().flat_map(BTreeMap::values) {
            if !u.methods.is_empty() {
                delegated
                    .entry(u.package.clone())
                    .or_default()
                    .extend(u.methods.iter().cloned());
            }
        }
        Self {
            package: manifest.package.clone(),
            version: manifest.app_version.clone(),
            signer: signer.to_owned(),
            outbound: manifest.outbound.iter().cloned().collect(),
            connect: manifest
                .frontend
                .iter()
                .flat_map(|f| f.connect.iter().cloned())
                .collect(),
            secrets: manifest.secrets.clone().unwrap_or_default(),
            delegated,
            state_version: abi.and_then(|a| a["state"]["version"].as_u64()),
            methods: abi.map(|a| {
                a["methods"]
                    .as_object()
                    .map(|m| m.keys().cloned().collect())
                    .unwrap_or_default()
            }),
            pinned: manifest.lineage == Some(Lineage::Pinned),
            bytes_egress: manifest.bytes.is_some_and(|b| b.egress),
            inbound: manifest
                .inbound
                .iter()
                .map(|r| {
                    let facts = RouteFacts {
                        call: r.mode == InboundMode::Call,
                        methods: r.methods.iter().cloned().collect(),
                        verify: match &r.verify {
                            InboundVerify::None => "none".to_owned(),
                            InboundVerify::Scheme(s) => s.name().to_owned(),
                        },
                    };
                    (r.route.clone(), facts)
                })
                .collect(),
        }
    }

    /// Where this release may send requests: its `outbound` prefixes, `<origin>/` for
    /// each origin its page may connect to, and `https://<host>/` for a secret's host no
    /// prefix names.
    #[must_use]
    pub fn egress(&self) -> BTreeSet<String> {
        let named: BTreeSet<String> = self
            .outbound
            .iter()
            .filter_map(|p| Destination::parse(p).map(|d| d.authority))
            .collect();
        let mut out = self.outbound.clone();
        for origin in &self.connect {
            let _new = out.insert(format!("{origin}/"));
        }
        for secret in self.secrets.values() {
            let host = secret.host.to_ascii_lowercase();
            if !named.contains(&host) {
                let _new = out.insert(format!("https://{host}/"));
            }
        }
        out
    }
}

/// An app and the members of its unit, each with the release it runs (or would run).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Unit {
    pub app: Release,
    /// Each member by its path from the app: its `uses` name, and for a member's own
    /// member `<name>/<name>`.
    #[serde(default)]
    pub members: BTreeMap<String, Release>,
}

impl Unit {
    /// A unit of `app` alone.
    #[must_use]
    pub const fn of(app: Release) -> Self {
        Self {
            app,
            members: BTreeMap::new(),
        }
    }

    /// The union of the app's and every member's egress ([`Release::egress`]).
    #[must_use]
    pub fn egress(&self) -> BTreeSet<String> {
        std::iter::once(&self.app)
            .chain(self.members.values())
            .flat_map(Release::egress)
            .collect()
    }

    /// The app (`""`) and each member by path, with its release.
    fn parts(&self) -> impl Iterator<Item = (&str, &Release)> {
        std::iter::once(("", &self.app)).chain(self.members.iter().map(|(k, r)| (k.as_str(), r)))
    }
}

/// An `https://` prefix taken apart: its authority (lowercase, without the default port)
/// and its path (`/` when it names none).
struct Destination {
    authority: String,
    path: String,
}

impl Destination {
    fn parse(url: &str) -> Option<Self> {
        if !is_outbound_url(url) {
            return None;
        }
        let rest = url.strip_prefix("https://")?;
        let (authority, path) = rest.find('/').map_or((rest, "/"), |at| rest.split_at(at));
        let authority = authority.to_ascii_lowercase();
        let authority = authority
            .strip_suffix(":443")
            .map_or_else(|| authority.clone(), str::to_owned);
        Some(Self {
            authority,
            path: path.to_owned(),
        })
    }
}

/// Whether the `https://` prefix `prefix` covers `url` (a URL or another prefix): the
/// same authority, and a path equal to the prefix's or below it at a `/`. Anything that
/// is not an `outbound` prefix ([`is_outbound_url`]) covers and is covered by nothing.
#[must_use]
pub fn covers(prefix: &str, url: &str) -> bool {
    let (Some(p), Some(u)) = (Destination::parse(prefix), Destination::parse(url)) else {
        return false;
    };
    // `*.example.net` (a page origin's wildcard, as CSP reads it) covers every host below
    // `example.net`, and `*.example.net` itself, but not `example.net`.
    let same_host = p.authority == u.authority
        || p.authority.strip_prefix('*').is_some_and(|suffix| {
            suffix.starts_with('.')
                && u.authority.ends_with(suffix)
                && u.authority.len() > suffix.len()
        });
    if !same_host {
        return false;
    }
    path_covers(&p.path, &u.path)
}

/// Green: the update may apply under a policy that allows it; red: only a person's
/// approval applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Class {
    Green,
    Red,
}

/// Why an update is red, each naming the app it is about: `member` is the member's path,
/// `None` for the app itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "code", rename_all = "camelCase")]
pub enum Reason {
    /// Signed by another key than the release running now.
    #[serde(rename_all = "camelCase")]
    SignerChanged {
        member: Option<String>,
        from: String,
        to: String,
    },
    /// Destinations no destination before covers, over the whole unit.
    #[serde(rename_all = "camelCase")]
    EgressAdded { destinations: Vec<String> },
    /// Another declared state version, and no migration runs.
    #[serde(rename_all = "camelCase")]
    StateVersionChanged {
        member: Option<String>,
        from: Option<u64>,
        to: Option<u64>,
    },
    /// A member with egress joins the unit.
    #[serde(rename_all = "camelCase")]
    MemberAdded {
        member: String,
        package: String,
        egress: Vec<String>,
    },
    /// A member with egress leaves the unit.
    #[serde(rename_all = "camelCase")]
    MemberRemoved {
        member: String,
        package: String,
        egress: Vec<String>,
    },
    /// Methods of another app's `package` it now calls as the person.
    #[serde(rename_all = "camelCase")]
    DelegatedMethodsAdded {
        member: Option<String>,
        package: String,
        methods: Vec<String>,
    },
    /// A secret it declares now that it did not, or binds elsewhere: `before` is `None`
    /// for a new one; each binding as [`BundleSecret::describe`] words it.
    #[serde(rename_all = "camelCase")]
    SecretBindingChanged {
        member: Option<String>,
        name: String,
        before: Option<String>,
        after: String,
    },
    /// It moves into a release declaring `lineage: pinned` while not pinned yet: from then
    /// on it stays on `package` and its signer, never moving to an older release.
    #[serde(rename_all = "camelCase")]
    PinsLineage {
        member: Option<String>,
        package: String,
    },
    /// A pinned instance moves off its lineage, to a release of another package (and so another
    /// signer): the owner's explicit move, never an update. From then on it stays on `to_package`.
    #[serde(rename_all = "camelCase")]
    MovesLineage {
        member: Option<String>,
        from_package: String,
        from_signer: String,
        to_package: String,
        to_signer: String,
    },
    /// It moves into a release declaring `bytes.egress` from one that does not: its views may
    /// then stream bytes to callers outside the owner and the organization's members, once the
    /// owner turns it on.
    #[serde(rename_all = "camelCase")]
    BytesEgress {
        member: Option<String>,
        package: String,
    },
    /// Inbound routes that take requests from the internet the release before did not take:
    /// new, now writing, taking another HTTP method, or no longer signature-checked.
    #[serde(rename_all = "camelCase")]
    InboundOpened {
        member: Option<String>,
        package: String,
        routes: Vec<String>,
    },
    /// Not classified: `package`@`version`, which the app (or the member) runs or moves to,
    /// is no longer installed, so what it declared cannot be read. Taken as red. The node
    /// says it (a release uninstalled while another ships its WASM); [`classify`] never
    /// does.
    #[serde(rename_all = "camelCase")]
    Unclassified {
        member: Option<String>,
        package: String,
        version: String,
    },
}

/// The unit's egress before and after, and what changed: `added` are the destinations
/// after that none before covers, `removed` those before that none after covers.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EgressDiff {
    pub before: Vec<String>,
    pub after: Vec<String>,
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// What [`classify`] says of an update.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Classification {
    pub class: Class,
    /// Every rule that makes it red; empty when green.
    pub reasons: Vec<Reason>,
    /// The unit's destinations before and after (empty: no data leaves Calimero).
    pub egress: EgressDiff,
    /// The app or a member that stays declares another state version.
    pub state_version_changed: bool,
    /// Methods the target ABIs declare that the running ones do not: the app's by name,
    /// a member's as `<path>.<method>`; only where both sides embed an ABI.
    pub new_methods: Vec<String>,
    /// Methods the running ABIs declare that the target ones do not, named the same way.
    pub removed_methods: Vec<String>,
    /// The app or a member that stays is signed by another key.
    pub signer_changed: bool,
}

/// Judge the update of a unit from `before` to `after` (the module's rules).
#[must_use]
pub fn classify(before: &Unit, after: &Unit) -> Classification {
    let mut reasons = Vec::new();
    let mut signer_changed = false;
    let mut state_version_changed = false;
    let mut new_methods = Vec::new();
    let mut removed_methods = Vec::new();
    let member = |path: &str| (!path.is_empty()).then(|| path.to_owned());
    let was: BTreeMap<&str, &Release> = before.parts().collect();
    let will: BTreeMap<&str, &Release> = after.parts().collect();

    for (path, to) in &will {
        // A declaration the release newly makes: it now holds and did not before.
        let newly =
            |holds: fn(&Release) -> bool| holds(to) && !was.get(path).is_some_and(|f| holds(f));
        let at = member(path);
        if newly(|r| r.pinned) {
            reasons.push(Reason::PinsLineage {
                member: at.clone(),
                package: to.package.clone(),
            });
        }
        if newly(|r| r.bytes_egress) {
            reasons.push(Reason::BytesEgress {
                member: at.clone(),
                package: to.package.clone(),
            });
        }
        let empty = BTreeMap::new();
        let before_routes = was.get(path).map_or(&empty, |f| &f.inbound);
        let opened: Vec<String> = (to.inbound.iter())
            .filter(|(name, r)| before_routes.get(*name).is_none_or(|b| r.opens_beyond(b)))
            .map(|(name, _)| name.clone())
            .collect();
        if !opened.is_empty() {
            reasons.push(Reason::InboundOpened {
                member: at.clone(),
                package: to.package.clone(),
                routes: opened,
            });
        }
        if let Some(from) = was
            .get(path)
            .filter(|f| f.pinned && f.package != to.package)
        {
            reasons.push(Reason::MovesLineage {
                member: at.clone(),
                from_package: from.package.clone(),
                from_signer: from.signer.clone(),
                to_package: to.package.clone(),
                to_signer: to.signer.clone(),
            });
        }
        let Some(from) = was.get(path).filter(|f| f.package == to.package) else {
            continue;
        };
        if from.signer != to.signer {
            signer_changed = true;
            reasons.push(Reason::SignerChanged {
                member: at.clone(),
                from: from.signer.clone(),
                to: to.signer.clone(),
            });
        }
        if from.state_version != to.state_version {
            state_version_changed = true;
            reasons.push(Reason::StateVersionChanged {
                member: at.clone(),
                from: from.state_version,
                to: to.state_version,
            });
        }
        for (package, methods) in &to.delegated {
            let had = from.delegated.get(package);
            let added: Vec<String> = methods
                .iter()
                .filter(|m| !had.is_some_and(|h| h.contains(*m)))
                .cloned()
                .collect();
            if !added.is_empty() {
                reasons.push(Reason::DelegatedMethodsAdded {
                    member: at.clone(),
                    package: package.clone(),
                    methods: added,
                });
            }
        }
        for (name, secret) in &to.secrets {
            let had = from.secrets.get(name);
            // Narrowed (fewer paths, the same host and place): no new reach.
            if !had.is_some_and(|h| secret.narrows(h)) {
                reasons.push(Reason::SecretBindingChanged {
                    member: at.clone(),
                    name: name.clone(),
                    before: had.map(|h| h.describe(name)),
                    after: secret.describe(name),
                });
            }
        }
        if let (Some(a), Some(b)) = (&from.methods, &to.methods) {
            let name = |m: &String| {
                if path.is_empty() {
                    m.clone()
                } else {
                    format!("{path}.{m}")
                }
            };
            new_methods.extend(b.difference(a).map(name));
            removed_methods.extend(a.difference(b).map(name));
        }
    }

    let stays = |path: &str, r: &Release, other: &BTreeMap<&str, &Release>| {
        other.get(path).is_some_and(|o| o.package == r.package)
    };
    for (path, r) in after.members.iter() {
        let egress = r.egress();
        if !stays(path, r, &was) && !egress.is_empty() {
            reasons.push(Reason::MemberAdded {
                member: path.clone(),
                package: r.package.clone(),
                egress: egress.into_iter().collect(),
            });
        }
    }
    for (path, r) in before.members.iter() {
        let egress = r.egress();
        if !stays(path, r, &will) && !egress.is_empty() {
            reasons.push(Reason::MemberRemoved {
                member: path.clone(),
                package: r.package.clone(),
                egress: egress.into_iter().collect(),
            });
        }
    }

    let (from, to) = (before.egress(), after.egress());
    let uncovered = |set: &BTreeSet<String>, by: &BTreeSet<String>| -> Vec<String> {
        set.iter()
            .filter(|d| !by.iter().any(|b| covers(b, d)))
            .cloned()
            .collect()
    };
    let added = uncovered(&to, &from);
    let removed = uncovered(&from, &to);
    if !added.is_empty() {
        reasons.insert(
            0,
            Reason::EgressAdded {
                destinations: added.clone(),
            },
        );
    }
    let class = if reasons.is_empty() {
        Class::Green
    } else {
        Class::Red
    };
    Classification {
        class,
        reasons,
        egress: EgressDiff {
            before: from.into_iter().collect(),
            after: to.into_iter().collect(),
            added,
            removed,
        },
        state_version_changed,
        new_methods,
        removed_methods,
        signer_changed,
    }
}

#[cfg(test)]
mod tests;
