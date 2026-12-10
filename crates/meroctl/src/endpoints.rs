//! Which Calimero Cloud meroctl talks to: `--profile production` (the
//! default) or `--profile staging` (`CALIMERO_PROFILE`).
//!
//! An endpoint profile names the services meroctl reaches outside a node: the
//! app registry and the Cloud's manager API. Each keeps its own saved state
//! (nodes, sessions, registry keys, the Cloud credential), so a staging login
//! is never sent to production or the other way round. An explicit
//! per-endpoint flag or variable (`--registry`, `--cloud`, `--url`,
//! `CALIMERO_REGISTRY_URL`, `CALIMERO_CLOUD_URL`, `MEROD_REGISTRY_URL`) still
//! wins over the profile.
//!
//! Not to be confused with the TEE image profiles (`--tee-profiles`,
//! `CALIMERO_TEE_PROFILES`), which name the images a node may run. An
//! endpoint profile changes no trust: staging's nodes are judged by the same
//! `--tee-profiles`, `--min-release` and `--allow-debug-profiles` as
//! production's.

use clap::ValueEnum;

/// The services one Calimero Cloud serves.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Endpoints {
    /// The app registry `app publish` writes to and clusters install from.
    pub registry: &'static str,
    /// The Cloud's manager API (mdma), called at `/api/...`. Not the console
    /// page (`cloud.calimero.network`), which answers `/api/...` with its HTML.
    pub cloud: &'static str,
}

/// Production: the app registry and the manager behind
/// `cloud.calimero.network` (infrastructure `k8s/mdma/overlays/gcp-cloud`).
pub const PRODUCTION: Endpoints = Endpoints {
    registry: "https://apps.calimero.network",
    cloud: "https://manager.cloud.calimero.network",
};

/// Staging: its own registry (infrastructure
/// `terraform/environments/gcp/cloud/dns.apps-staging-registry.tf`) and the
/// manager behind `staging.cloud.calimero.network`
/// (`k8s/mdma/overlays/gcp-cloud-staging`).
pub const STAGING: Endpoints = Endpoints {
    registry: "https://apps.staging.cloud.calimero.network",
    cloud: "https://manager.staging.cloud.calimero.network",
};

/// `--profile`: which Calimero Cloud's endpoints and saved state are used.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, ValueEnum)]
pub enum EndpointProfile {
    #[default]
    Production,
    Staging,
}

impl EndpointProfile {
    pub const fn endpoints(self) -> Endpoints {
        match self {
            Self::Production => PRODUCTION,
            Self::Staging => STAGING,
        }
    }

    /// Where the profile's saved state lives under `{home}/meroctl/`:
    /// production at its root, where meroctl kept it before profiles, so
    /// nothing saved moves; another profile in `profiles/<name>/`.
    pub const fn state_subdir(self) -> Option<&'static str> {
        match self {
            Self::Production => None,
            Self::Staging => Some("profiles/staging"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn production_is_the_default() {
        assert_eq!(EndpointProfile::default(), EndpointProfile::Production);
        assert_eq!(EndpointProfile::default().endpoints(), PRODUCTION);
        assert_eq!(EndpointProfile::Production.state_subdir(), None);
    }

    /// Staging shares no endpoint with production: a staging credential is
    /// never sent to a production host.
    #[test]
    fn staging_shares_no_endpoint_with_production() {
        let staging = EndpointProfile::Staging.endpoints();
        assert_ne!(staging.registry, PRODUCTION.registry);
        assert_ne!(staging.cloud, PRODUCTION.cloud);
        assert!(staging.registry.starts_with("https://"));
        assert!(staging.cloud.starts_with("https://"));
        assert!(EndpointProfile::Staging.state_subdir().is_some());
    }
}
