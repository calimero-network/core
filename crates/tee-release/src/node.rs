//! A node-image release's signed measurements (`published-mrtds.json`).
//!
//! The `Release mero-tee` workflow publishes, for every image profile of a
//! release (`locked-read-only`, `debug`, ...), the TDX registers a node booted
//! from that image reports. A verifier fetches the file for the release a node
//! names, then admits the node's quote only if its registers match a profile
//! it allows.
//!
//! Spec: [What the verifier checks](https://calimero-network.github.io/core/protocol/tee-attestation/#what-the-verifier-checks).

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, OnceLock};

use eyre::{bail, eyre, Result as EyreResult};
use serde::Deserialize;
use tokio::sync::Mutex;
use tracing::warn;

use crate::fetch::fetch_verified_asset;
use crate::sigstore_verify::NODE_RELEASE_IDENTITY;
use crate::version::normalize_release_version;

#[cfg(test)]
mod tests;

/// The asset a node release publishes its measurements in.
pub const PUBLISHED_MRTDS_ASSET: &str = "published-mrtds.json";

/// A node release tag is `mero-tee-v<version>`.
pub const NODE_RELEASE_TAG_PREFIX: &str = "mero-tee-v";

/// Verified releases kept per process. Bounded, because the version comes from
/// the node being checked.
const CACHE_CAPACITY: usize = 32;

/// A TDX measurement register is 48 bytes: 96 hex characters.
const MEASUREMENT_HEX_LEN: usize = 96;

/// The measurements one image profile of a release is admitted on.
///
/// Values are lowercase hex with no `0x`, the form a verified quote's fields
/// are rendered in, so they compare with `==`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProfileMeasurements {
    pub allowed_mrtd: Vec<String>,
    /// Empty when the profile does not pin RTMR0, which varies with the VM's
    /// shape rather than the image.
    pub allowed_rtmr0: Vec<String>,
    pub allowed_rtmr1: Vec<String>,
    pub allowed_rtmr2: Vec<String>,
    pub allowed_rtmr3: Vec<String>,
    /// The TCB statuses the release signs for this profile, as published
    /// (`["uptodate"]` or `["uptodate","outofdate"]`); empty when it states none.
    pub allowed_tcb_statuses: Vec<String>,
}

/// Whether a signed TCB list is one a verifier accepts: `uptodate`, with or
/// without `outofdate`, and nothing else.
#[must_use]
pub fn is_accepted_tcb_list(statuses: &[String]) -> bool {
    statuses.iter().any(|s| s == "uptodate")
        && statuses.iter().all(|s| s == "uptodate" || s == "outofdate")
}

impl ProfileMeasurements {
    /// Whether the profile pins the image: MRTD (the firmware), RTMR1 and
    /// RTMR2 (kernel and initrd) and RTMR3 (the image). RTMR3 alone names
    /// nothing unless what booted before it is pinned too.
    fn pins_image(&self) -> bool {
        [
            &self.allowed_mrtd,
            &self.allowed_rtmr1,
            &self.allowed_rtmr2,
            &self.allowed_rtmr3,
        ]
        .iter()
        .all(|list| !list.is_empty())
    }

    /// Whether a quote with these registers matches. RTMR0 is checked only
    /// when the profile pins it.
    fn matches(&self, mrtd: &str, rtmr0: &str, rtmr1: &str, rtmr2: &str, rtmr3: &str) -> bool {
        let has = |list: &[String], value: &str| list.iter().any(|v| v == value);
        has(&self.allowed_mrtd, mrtd)
            && (self.allowed_rtmr0.is_empty() || has(&self.allowed_rtmr0, rtmr0))
            && has(&self.allowed_rtmr1, rtmr1)
            && has(&self.allowed_rtmr2, rtmr2)
            && has(&self.allowed_rtmr3, rtmr3)
    }
}

/// A node release's verified measurements, by profile name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NodeRelease {
    pub version: String,
    pub profiles: BTreeMap<String, ProfileMeasurements>,
}

impl NodeRelease {
    /// Parse a `published-mrtds.json` that claims to be release `version`.
    ///
    /// The file's own `tag` must name `version`: the signature proves who
    /// published the bytes, and this proves they are the bytes for the release
    /// the TEE says it runs, not another release's served under this tag.
    ///
    /// A profile that does not pin the image (see `pins_image`) is dropped
    /// with a warning rather than admitted on fewer registers.
    pub fn from_published_mrtds(json: &str, version: &str) -> EyreResult<Self> {
        let file: PublishedMrtds = serde_json::from_str(json)
            .map_err(|e| eyre!("{PUBLISHED_MRTDS_ASSET} does not parse: {e}"))?;
        let tag = file.tag.trim();
        let tag = tag.strip_prefix(NODE_RELEASE_TAG_PREFIX).unwrap_or(tag);
        if tag != version {
            bail!("{PUBLISHED_MRTDS_ASSET} is for release '{tag}', not '{version}'");
        }

        let mut profiles = BTreeMap::new();
        for (name, published) in file.profiles {
            let measurements = published.into_measurements()?;
            if !measurements.pins_image() {
                warn!(
                    release = version,
                    profile = %name,
                    "release profile pins no MRTD, RTMR1, RTMR2 or RTMR3; not admitting on it"
                );
                continue;
            }
            let _ = profiles.insert(name, measurements);
        }

        Ok(Self {
            version: version.to_owned(),
            profiles,
        })
    }

    /// The first of `allowed_profiles` whose measurements the quote's
    /// registers match, if any.
    pub fn matching_profile<'a>(
        &self,
        allowed_profiles: &'a [String],
        mrtd: &str,
        rtmr0: &str,
        rtmr1: &str,
        rtmr2: &str,
        rtmr3: &str,
    ) -> Option<&'a str> {
        allowed_profiles.iter().map(String::as_str).find(|name| {
            self.profiles
                .get(*name)
                .is_some_and(|p| p.matches(mrtd, rtmr0, rtmr1, rtmr2, rtmr3))
        })
    }
}

/// Fetch and verify release `version`'s `published-mrtds.json`.
///
/// Releases never change once published, so a verified one is cached for the
/// life of the process. A failure is not cached: GitHub being unreachable for
/// a moment is not a property of the release.
pub async fn fetch_node_release(version: &str) -> EyreResult<Arc<NodeRelease>> {
    let version = normalize_release_version(version, NODE_RELEASE_TAG_PREFIX)?;
    if let Some(hit) = cache().lock().await.get(&version) {
        return Ok(Arc::clone(hit));
    }

    let tag = format!("{NODE_RELEASE_TAG_PREFIX}{version}");
    let body = fetch_verified_asset(&tag, PUBLISHED_MRTDS_ASSET, &NODE_RELEASE_IDENTITY).await?;
    let release = Arc::new(NodeRelease::from_published_mrtds(&body, &version)?);

    let mut cache = cache().lock().await;
    if cache.len() >= CACHE_CAPACITY {
        cache.clear();
    }
    let _ = cache.insert(version, Arc::clone(&release));
    Ok(release)
}

fn cache() -> &'static Mutex<HashMap<String, Arc<NodeRelease>>> {
    static CACHE: OnceLock<Mutex<HashMap<String, Arc<NodeRelease>>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// `published-mrtds.json` as mero-tee writes it.
#[derive(Deserialize)]
struct PublishedMrtds {
    tag: String,
    profiles: BTreeMap<String, PublishedProfile>,
}

/// One profile as published. Each register comes as a single value
/// (`mrtd`), a list (`allowed_mrtd`), or both; the list wins when non-empty.
#[derive(Deserialize)]
struct PublishedProfile {
    mrtd: Option<String>,
    rtmr0: Option<String>,
    rtmr1: Option<String>,
    rtmr2: Option<String>,
    rtmr3: Option<String>,
    #[serde(default)]
    allowed_mrtd: Vec<String>,
    #[serde(default)]
    allowed_rtmr0: Vec<String>,
    #[serde(default)]
    allowed_rtmr1: Vec<String>,
    #[serde(default)]
    allowed_rtmr2: Vec<String>,
    #[serde(default)]
    allowed_rtmr3: Vec<String>,
    #[serde(default)]
    allowed_tcb_statuses: Vec<String>,
}

impl PublishedProfile {
    fn into_measurements(self) -> EyreResult<ProfileMeasurements> {
        Ok(ProfileMeasurements {
            allowed_mrtd: allowed(self.allowed_mrtd, self.mrtd)?,
            allowed_rtmr0: allowed(self.allowed_rtmr0, self.rtmr0)?,
            allowed_rtmr1: allowed(self.allowed_rtmr1, self.rtmr1)?,
            allowed_rtmr2: allowed(self.allowed_rtmr2, self.rtmr2)?,
            allowed_rtmr3: allowed(self.allowed_rtmr3, self.rtmr3)?,
            allowed_tcb_statuses: self.allowed_tcb_statuses,
        })
    }
}

/// One register's allowed values: `list` if non-empty, else `single`,
/// normalised.
fn allowed(list: Vec<String>, single: Option<String>) -> EyreResult<Vec<String>> {
    let values = if list.is_empty() {
        single.into_iter().collect()
    } else {
        list
    };
    values.iter().map(|v| normalize_measurement(v)).collect()
}

/// Lowercase, without `0x`, and exactly 48 bytes of hex.
fn normalize_measurement(value: &str) -> EyreResult<String> {
    let lower = value.trim().to_ascii_lowercase();
    let hex = lower.strip_prefix("0x").unwrap_or(&lower);
    if hex.len() != MEASUREMENT_HEX_LEN || !hex.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("measurement '{value}' is not 48 bytes of hex");
    }
    Ok(hex.to_owned())
}
