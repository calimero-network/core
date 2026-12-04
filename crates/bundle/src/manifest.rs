//! `manifest.json`: the signed description of a release and every shape nested in it.
//!
//! A manifest is either single-service (`wasm`, `abi`, `compute`, `pipelines` at the top) or
//! multi-service (`services`); a non-empty `services` wins. [`BundleManifest::wasm_artifacts`]
//! hides the difference, and [`BundleManifest::artifacts`] lists every file the signature
//! covers.
//!
//! Spec: [What a release carries](https://calimero-network.github.io/core/protocol/applications/#what-a-release-carries).

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{
    BundleBytes, BundleFrontend, BundleSecret, BundleUse, GuestPolicy, InstanceOrg, Lineage,
    UpgradeAuthority,
};

/// The node refuses a bundle's `manifest.json` above this size, before any signature check.
pub const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;

/// A package declares at most this many pipelines, across all its services.
pub const MAX_PIPELINES_PER_PACKAGE: usize = 16;

/// A pipeline file is at most this large, the pipeline compiler's own source cap.
pub const MAX_PIPELINE_BYTES: u64 = 64 * 1024;

/// A package declares at most this many recipes.
pub const MAX_RECIPES_PER_PACKAGE: usize = 32;

/// A recipe file is at most this large.
pub const MAX_RECIPE_BYTES: u64 = 64 * 1024;

/// A recipe's archive path starts with this and ends with [`RECIPE_EXTENSION`].
pub const RECIPES_DIR: &str = "recipes/";

/// A recipe's archive path ends with this.
pub const RECIPE_EXTENSION: &str = ".yaml";

/// The whole manifest. Every optional field is left out when absent, so a manifest that does
/// not use a newer field signs exactly as it did before the field existed.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleManifest {
    pub version: String,
    pub package: String,
    pub app_version: String,

    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer_id: Option<String>,

    pub min_runtime_version: String,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<BundleMetadata>,

    /// Deep-link handler declarations. A sibling of `metadata`, so display metadata never
    /// carries it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub handlers: Option<BundleHandlers>,

    /// Which `calimero-sdk` the wasm was compiled against. A sibling of `metadata`, like
    /// `handlers`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build_info: Option<BundleBuildInfo>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interfaces: Option<BundleInterfaces>,

    /// Single-service app component. Ignored when `services` is non-empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wasm: Option<BundleArtifact>,
    /// Single-service ABI. Ignored when `services` is non-empty.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub abi: Option<BundleArtifact>,
    /// Single-service compute component ([`BundleService::compute`]). Ignored when
    /// `services` is non-empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<BundleArtifact>,
    /// Single-service pipelines ([`BundleService::pipelines`]). Ignored when `services` is
    /// non-empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipelines: Vec<BundleArtifact>,

    /// Pipeline recipes, `recipes/<name>.yaml`: signed and digest-checked like every
    /// artifact, never compiled or resolved at install, so one may name modules that are not
    /// installed.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub recipes: Vec<BundleArtifact>,

    /// Named services; each app instance names the one it runs. Absent or empty: the
    /// bundle is single-service.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub services: Option<Vec<BundleService>>,

    /// The app's static web build, served by the node per version.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frontend: Option<BundleFrontend>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub links: Option<BundleLinks>,

    /// Other URLs the frontend is served at: never opened, but a node's sign-in page trusts
    /// a login callback to them. A sibling of `links`, since the registry refuses any `links`
    /// value that is not one URL string.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontend_aliases: Vec<String>,

    /// The `https://` URL prefixes the app's outbound requests may go under
    /// ([`crate::is_outbound_url`]); a request no prefix covers is refused. A node still sends
    /// nothing unless its operator allows the host too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub outbound: Vec<String>,

    /// The credentials the app's requests carry, by name ([`BundleSecret`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub secrets: Option<BTreeMap<String, BundleSecret>>,

    /// The other apps this release calls, by the name its code knows each by
    /// ([`BundleUse`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uses: Option<BTreeMap<String, BundleUse>>,

    /// Who upgrades the package's instances; absent means `owner`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upgrades: Option<UpgradeAuthority>,

    /// Which organization an instance is created in; absent means `either`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instance_org: Option<InstanceOrg>,

    /// Whether an instance takes guests; absent means `forbidden`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guests: Option<GuestPolicy>,

    /// Where its instances may move; absent means `free`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lineage: Option<Lineage>,

    /// The removed `files` declaration, kept only so a release that carries it is refused
    /// ([`Self::check_removed`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub files: Option<serde_json::Value>,

    /// What it declares about the bytes its views stream ([`BundleBytes`]); absent: they reach
    /// only the owner and the organization's members. Signed with the rest; an unknown value
    /// fails to parse.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes: Option<BundleBytes>,

    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<BundleSignature>,
}

/// One file the manifest signs: its archive path, SHA-256 (hex) and size. A missing `hash`
/// fails to parse, since it is what binds the bytes to the signature.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleArtifact {
    pub path: String,
    pub hash: String,
    pub size: u64,
}

/// Display metadata for the application.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleMetadata {
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub license: Option<String>,
    /// Primary storefront category from the registry's closed vocabulary.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub category: Option<String>,
    /// The app's Markdown guide for agents: the full text of the file its `guide` key
    /// names. The registry, not this crate, owns its format.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub guide: Option<String>,
}

/// Declarative interfaces (intents) the application implements or requires.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleInterfaces {
    #[serde(default)]
    pub exports: Vec<String>,
    #[serde(default)]
    pub uses: Vec<String>,
}

/// External links for the application; each one URL string ([`crate::is_web_url`]).
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleLinks {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frontend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub docs: Option<String>,
}

/// Deep-link handler declarations.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleHandlers {
    /// The app's deep-link name; absent: the desktop kebab-cases the app name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slug: Option<String>,
}

/// How `calimero-sdk` resolved at build time, read off the resolve graph rather than
/// declared.
#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleBuildInfo {
    /// Where the dependency resolved from: `"git"`, `"registry"` or `"path"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_source: Option<String>,

    /// The release built against: the git `tag=` or the registry crate version. A branch or
    /// rev names none, so this stays `None` (never a git dependency's `0.0.0` placeholder).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_version: Option<String>,

    /// The exact git commit; `None` for a registry or path dependency.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sdk_rev: Option<String>,
}

/// Ed25519 over the domain-tagged SHA-256 of the canonical manifest
/// ([`crate::compute_signing_payload`]).
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleSignature {
    /// Always `"ed25519"`.
    pub algorithm: String,
    /// The Ed25519 public key, base64url without padding.
    pub public_key: String,
    /// The signature, base64url without padding.
    pub signature: String,
    /// When it was signed (ISO 8601), if the signer said.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_at: Option<String>,
    /// The hybrid signature from the same seed, beside the Ed25519 one. Required:
    /// `verify_manifest_signature` refuses a manifest without it (`HybridSignatureRequired`);
    /// it is optional here only so such a manifest parses and is refused by name
    /// ([Hybrid publisher signatures](https://calimero-network.github.io/core/protocol/applications/#hybrid-publisher-signatures)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hybrid: Option<BundleHybridSignature>,
}

/// A manifest's `signature.hybrid`: `ed25519+ml-dsa-65` over the domain-tagged
/// (`calimero.bundle.manifest.v2\0`) SHA-256 of the canonical manifest.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleHybridSignature {
    /// `ed25519+ml-dsa-65`.
    pub algorithm: String,
    /// The hybrid public key (Ed25519's 32 bytes, then ML-DSA-65's 1952), base64url.
    pub public_key: String,
    /// Both halves' signatures (64 + 3309 bytes), base64url.
    pub signature: String,
}

/// A named service of a multi-service bundle.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BundleService {
    pub name: String,
    pub wasm: BundleArtifact,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub abi: Option<BundleArtifact>,
    /// The service's compute component, the one job nodes run; absent when the service
    /// declares no compute methods.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compute: Option<BundleArtifact>,
    /// The service's pipelines: YAML files over its compute methods.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pipelines: Vec<BundleArtifact>,
}

/// One service's code, the same shape for single- and multi-service bundles.
pub struct WasmArtifact<'a> {
    /// The service's name; `None` for a single-service bundle.
    pub name: Option<&'a str>,
    /// The app component; `None` for a single-service bundle that ships only a compute
    /// component or only pipelines.
    pub wasm: Option<&'a BundleArtifact>,
    pub compute: Option<&'a BundleArtifact>,
    pub pipelines: &'a [BundleArtifact],
}

/// Why a manifest declares something this node no longer has.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RemovedError {
    #[error("`files.grants` is removed: an app's files leave through its owner's and members' export, or `bytes.egress`")]
    FileGrants,
}

impl RemovedError {
    /// The stable code a node answers with.
    #[must_use]
    pub const fn code(&self) -> &'static str {
        "REMOVED_DECLARATION"
    }
}

impl BundleManifest {
    /// Refuses a manifest that still declares `files.grants`.
    ///
    /// # Errors
    /// [`RemovedError::FileGrants`] when the manifest has a `files` block.
    pub fn check_removed(&self) -> Result<(), RemovedError> {
        match self.files {
            Some(_) => Err(RemovedError::FileGrants),
            None => Ok(()),
        }
    }

    /// The services that are declared, if any.
    fn declared_services(&self) -> Option<&[BundleService]> {
        self.services.as_deref().filter(|s| !s.is_empty())
    }

    /// The service names; empty for a single-service bundle.
    pub fn service_names(&self) -> Vec<&str> {
        self.declared_services()
            .unwrap_or_default()
            .iter()
            .map(|s| s.name.as_str())
            .collect()
    }

    /// Whether the bundle declares more than one service.
    pub fn is_multi_service(&self) -> bool {
        self.declared_services().is_some_and(|s| s.len() > 1)
    }

    /// One [`WasmArtifact`] per service, or one named `None` for a single-service bundle
    /// that ships any code.
    pub fn wasm_artifacts(&self) -> Vec<WasmArtifact<'_>> {
        if let Some(services) = self.declared_services() {
            return services
                .iter()
                .map(|s| WasmArtifact {
                    name: Some(&s.name),
                    wasm: Some(&s.wasm),
                    compute: s.compute.as_ref(),
                    pipelines: &s.pipelines,
                })
                .collect();
        }
        if self.wasm.is_none() && self.compute.is_none() && self.pipelines.is_empty() {
            return Vec::new();
        }
        vec![WasmArtifact {
            name: None,
            wasm: self.wasm.as_ref(),
            compute: self.compute.as_ref(),
            pipelines: &self.pipelines,
        }]
    }

    /// Every artifact the manifest declares, paired with its manifest field
    /// (`services[0].pipelines[1]`).
    ///
    /// The destructure names every field and has no `..`, so a new field does not compile
    /// until it is listed here or ignored on purpose.
    pub fn artifacts(&self) -> Vec<(String, &BundleArtifact)> {
        let Self {
            wasm,
            abi,
            compute,
            pipelines,
            recipes,
            services,
            frontend,
            version: _,
            package: _,
            app_version: _,
            signer_id: _,
            min_runtime_version: _,
            metadata: _,
            handlers: _,
            build_info: _,
            interfaces: _,
            links: _,
            frontend_aliases: _,
            outbound: _,
            secrets: _,
            uses: _,
            upgrades: _,
            instance_org: _,
            guests: _,
            lineage: _,
            files: _,
            bytes: _,
            signature: _,
        } = self;

        let mut out = Vec::new();
        push_one(&mut out, "wasm".to_owned(), wasm.as_ref());
        push_one(&mut out, "abi".to_owned(), abi.as_ref());
        push_one(&mut out, "compute".to_owned(), compute.as_ref());
        push_list(&mut out, "pipelines", pipelines);
        push_list(&mut out, "recipes", recipes);
        for (i, service) in services.iter().flatten().enumerate() {
            let at = format!("services[{i}]");
            out.push((format!("{at}.wasm"), &service.wasm));
            push_one(&mut out, format!("{at}.abi"), service.abi.as_ref());
            push_one(&mut out, format!("{at}.compute"), service.compute.as_ref());
            push_list(&mut out, &format!("{at}.pipelines"), &service.pipelines);
        }
        if let Some(frontend) = frontend {
            push_list(&mut out, "frontend.files", &frontend.files);
        }
        out
    }
}

/// Appends `artifact`, when there is one, under `field`.
fn push_one<'a>(
    out: &mut Vec<(String, &'a BundleArtifact)>,
    field: String,
    artifact: Option<&'a BundleArtifact>,
) {
    if let Some(artifact) = artifact {
        out.push((field, artifact));
    }
}

/// Appends each of `list` under `field[i]`.
fn push_list<'a>(
    out: &mut Vec<(String, &'a BundleArtifact)>,
    field: &str,
    list: &'a [BundleArtifact],
) {
    for (i, artifact) in list.iter().enumerate() {
        out.push((format!("{field}[{i}]"), artifact));
    }
}

#[cfg(test)]
mod tests;
