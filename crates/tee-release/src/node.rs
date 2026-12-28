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
use std::fmt;
use std::sync::{Arc, OnceLock};

use eyre::{bail, eyre, Result as EyreResult};
use serde::de::value::MapAccessDeserializer;
use serde::de::{MapAccess, Visitor};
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

/// Firmware pairs one published list may carry.
const MAX_FIRMWARE_PAIRS: usize = 32;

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
    /// `(mrtd, rtmr0)` pairs of firmware the profile boots on. When non-empty
    /// they replace the two lists above in `matches`, which then are only the
    /// pairs' unique values.
    pub allowed_firmware: Vec<(String, String)>,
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

    /// Whether a quote with these registers matches. With firmware pairs, MRTD
    /// and RTMR0 must be one pair (a pair always carries its RTMR0, so it is
    /// always compared); without, RTMR0 is checked only when the profile pins it.
    fn matches(&self, mrtd: &str, rtmr0: &str, rtmr1: &str, rtmr2: &str, rtmr3: &str) -> bool {
        let has = |list: &[String], value: &str| list.iter().any(|v| v == value);
        let firmware = if self.allowed_firmware.is_empty() {
            has(&self.allowed_mrtd, mrtd)
                && (self.allowed_rtmr0.is_empty() || has(&self.allowed_rtmr0, rtmr0))
        } else {
            self.allowed_firmware
                .iter()
                .any(|(m, r)| m == mrtd && r == rtmr0)
        };
        firmware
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
    #[serde(default, deserialize_with = "pair_list")]
    allowed_firmware: Option<Vec<FirmwarePair>>,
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
        let allowed_firmware = firmware_pairs(self.allowed_firmware, "allowed_firmware")?;
        let (allowed_mrtd, allowed_rtmr0) = if allowed_firmware.is_empty() {
            (
                allowed(self.allowed_mrtd, self.mrtd)?,
                allowed(self.allowed_rtmr0, self.rtmr0)?,
            )
        } else {
            (
                unique(allowed_firmware.iter().map(|(m, _)| m)),
                unique(allowed_firmware.iter().map(|(_, r)| r)),
            )
        };
        Ok(ProfileMeasurements {
            allowed_mrtd,
            allowed_rtmr0,
            allowed_firmware,
            allowed_rtmr1: allowed(self.allowed_rtmr1, self.rtmr1)?,
            allowed_rtmr2: allowed(self.allowed_rtmr2, self.rtmr2)?,
            allowed_rtmr3: allowed(self.allowed_rtmr3, self.rtmr3)?,
            allowed_tcb_statuses: self.allowed_tcb_statuses,
        })
    }
}

/// One `(mrtd, rtmr0)` pair as published.
#[doc(hidden)] // exported for kms-client
#[derive(Debug, Deserialize)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct FirmwarePair {
    mrtd: String,
    rtmr0: String,
}

// The derived impl alone also reads a pair written as an array, so ask for an object.
impl<'de> Deserialize<'de> for FirmwarePair {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Object;
        impl<'de> Visitor<'de> for Object {
            type Value = FirmwarePair;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("an object with mrtd and rtmr0")
            }

            fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<FirmwarePair, A::Error> {
                FirmwarePair::deserialize(MapAccessDeserializer::new(map))
            }
        }
        d.deserialize_map(Object)
    }
}

/// For `#[serde(default, deserialize_with = "pair_list")]`: absent is `None`,
/// but a present `null` is an error, not an absent list.
#[doc(hidden)] // exported for kms-client
pub fn pair_list<'de, D>(d: D) -> Result<Option<Vec<FirmwarePair>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Vec::deserialize(d).map(Some)
}

/// A published pair list, normalised: `None` (absent) is empty, meaning the
/// legacy lists apply. A present list that is empty, over
/// `MAX_FIRMWARE_PAIRS`, or holds a malformed value is an error, never a
/// fallback to the legacy lists.
#[doc(hidden)] // exported for kms-client
pub fn firmware_pairs(
    list: Option<Vec<FirmwarePair>>,
    field: &str,
) -> EyreResult<Vec<(String, String)>> {
    let Some(list) = list else {
        return Ok(Vec::new());
    };
    if list.is_empty() || list.len() > MAX_FIRMWARE_PAIRS {
        bail!(
            "{field} must hold 1 to {MAX_FIRMWARE_PAIRS} pairs, got {}",
            list.len()
        );
    }
    list.iter()
        .map(|p| Ok((pair_value(&p.mrtd)?, pair_value(&p.rtmr0)?)))
        .collect()
}

/// A pair value: exactly 96 hex characters, no `0x`, no whitespace; any case.
fn pair_value(value: &str) -> EyreResult<String> {
    if value.len() != MEASUREMENT_HEX_LEN || !value.chars().all(|c| c.is_ascii_hexdigit()) {
        bail!("firmware value '{value}' is not exactly 96 hex characters");
    }
    Ok(value.to_ascii_lowercase())
}

/// The unique values in first-seen order.
fn unique<'a>(values: impl Iterator<Item = &'a String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for v in values {
        if !out.contains(v) {
            out.push(v.clone());
        }
    }
    out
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
