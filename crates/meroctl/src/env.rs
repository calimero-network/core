//! What every command runs with: the node (saved with `meroctl node add`, or
//! `--api`), the attested client, the saved session, and helpers.
//!
//! State lives under `--home` (v1's `CALIMERO_HOME`, `~/.calimero`):
//! `meroctl/nodes.json` (aliases, the default) and `meroctl/sessions.json`
//! (one session per node URL). Both are written readable by their owner only.
//! That is production's; another endpoint profile (`--profile staging`) keeps
//! its own in `meroctl/profiles/<name>/` (`endpoints`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use calimero_client::transport::Transport;
use calimero_client::{Client, Measurements, Passkey, Policy, Request, Session};
use calimero_identity::testing::SoftAuthenticator;
use eyre::WrapErr;
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::endpoints::{EndpointProfile, Endpoints};

/// How to judge the node's quote.
#[derive(Clone, Debug, Default)]
pub struct Trust {
    pub allow_mock: bool,
    pub allow_debug_profiles: bool,
    pub tee_profiles: Vec<String>,
    pub min_release: Option<String>,
}

impl Trust {
    pub fn policy(&self) -> Policy {
        Policy {
            allow_mock: self.allow_mock,
            app_hash: None,
            measurements: if self.tee_profiles.is_empty() {
                Measurements::None
            } else {
                Measurements::Release {
                    allowed_profiles: self.tee_profiles.clone(),
                    min_version: self.min_release.clone(),
                }
            },
            allowed_tcb_statuses: Vec::new(),
            allow_debug_profiles: self.allow_debug_profiles,
            require_fresh_quote: false,
        }
    }
}

/// A saved node.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedNode {
    pub url: String,
    /// A development cluster: its mock quote is trusted.
    #[serde(default)]
    pub allow_mock: bool,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub struct Nodes {
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub nodes: std::collections::BTreeMap<String, SavedNode>,
}

#[derive(Clone)]
pub struct Home {
    pub dir: PathBuf,
    /// `--profile`: whose endpoints, and whose saved state.
    pub profile: EndpointProfile,
}

impl Home {
    /// Where this profile's saved nodes, sessions and credentials live.
    pub fn state_dir(&self) -> PathBuf {
        let root = self.dir.join("meroctl");
        match self.profile.state_subdir() {
            Some(sub) => root.join(sub),
            None => root,
        }
    }

    fn file(&self, name: &str) -> PathBuf {
        self.state_dir().join(name)
    }

    pub fn endpoints(&self) -> Endpoints {
        self.profile.endpoints()
    }

    /// The app registry: `explicit` (a flag or its variable), else the profile's.
    pub fn registry_url(&self, explicit: Option<&str>) -> String {
        explicit.unwrap_or(self.endpoints().registry).to_owned()
    }

    /// The Cloud's manager API: `explicit`, else the profile's.
    pub fn cloud_url(&self, explicit: Option<&str>) -> String {
        explicit.unwrap_or(self.endpoints().cloud).to_owned()
    }

    pub fn nodes(&self) -> Nodes {
        read_json(&self.file("nodes.json")).unwrap_or_default()
    }

    pub fn save_nodes(&self, nodes: &Nodes) -> eyre::Result<()> {
        write_private(
            &self.file("nodes.json"),
            &serde_json::to_string_pretty(nodes)?,
        )
    }

    fn sessions(&self) -> serde_json::Map<String, Value> {
        read_json(&self.file("sessions.json")).unwrap_or_default()
    }

    pub fn session(&self, url: &str) -> Option<Session> {
        serde_json::from_value(self.sessions().get(url)?.clone()).ok()
    }

    pub fn save_session(&self, url: &str, s: Option<&Session>) -> eyre::Result<()> {
        let mut all = self.sessions();
        match s {
            Some(s) => {
                let _prev = all.insert(url.to_owned(), serde_json::to_value(s)?);
            }
            None => {
                let _prev = all.remove(url);
            }
        }
        write_private(
            &self.file("sessions.json"),
            &serde_json::to_string_pretty(&all)?,
        )
    }

    /// Save each session `transport` refreshes as the one for `url`.
    pub fn save_refreshes(&self, url: &str, transport: &Transport) {
        let (home, url) = (self.clone(), url.to_owned());
        transport.on_refresh(move |session| {
            if let Err(e) = home.save_session(&url, Some(session)) {
                eprintln!("warning: the refreshed session could not be saved: {e:#}");
            }
        });
    }

    fn registry_keys(&self) -> serde_json::Map<String, Value> {
        read_json(&self.file("registry.json")).unwrap_or_default()
    }

    /// The app registry API key `meroctl registry login` saved for `registry`
    /// (a URL without its trailing `/`).
    pub fn registry_key(&self, registry: &str) -> Option<String> {
        self.registry_keys()
            .get(registry)?
            .get("apiKey")?
            .as_str()
            .map(str::to_owned)
    }

    /// Save (or with `None` forget) the registry API key for `registry`.
    pub fn save_registry_key(&self, registry: &str, key: Option<&str>) -> eyre::Result<()> {
        let mut all = self.registry_keys();
        match key {
            Some(key) => {
                let _prev = all.insert(registry.to_owned(), serde_json::json!({ "apiKey": key }));
            }
            None => {
                let _prev = all.remove(registry);
            }
        }
        write_private(
            &self.file("registry.json"),
            &serde_json::to_string_pretty(&all)?,
        )
    }
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    serde_json::from_str(&std::fs::read_to_string(path).ok()?).ok()
}

/// Write a file only its owner can read (sessions and passkeys are credentials),
/// whatever mode an existing one had.
pub fn write_private(path: &Path, contents: &str) -> eyre::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    calimero_utils_fs::replace_owner_only(path, contents.as_bytes())
        .wrap_err_with(|| format!("writing {}", path.display()))
}

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn json_arg(s: &str) -> eyre::Result<Value> {
    serde_json::from_str(s).wrap_err_with(|| format!("not JSON: {s}"))
}

pub fn read_file(path: &Path) -> eyre::Result<Vec<u8>> {
    std::fs::read(path).wrap_err_with(|| format!("{}", path.display()))
}

/// The passkey kept in a development passkey file.
pub fn load_dev_passkey(path: &Path) -> eyre::Result<SoftAuthenticator> {
    SoftAuthenticator::from_json(&std::fs::read_to_string(path)?)
        .map_err(|e| eyre::eyre!("{}: {e}", path.display()))
}

/// The client for the chosen node, signed in as the saved session or API key.
pub struct Env {
    pub home: Home,
    pub url: String,
    pub trust: Trust,
    pub client: Client,
    pub api_key: Option<String>,
    pub ops_token: Option<String>,
    /// The operator's Ed25519 key (32-byte seed, hex, in a file), for the
    /// decisions `ops` commands make where governance gives them to the
    /// operator.
    pub operator_key_file: Option<std::path::PathBuf>,
}

impl Env {
    pub fn connect(
        home: Home,
        url: String,
        trust: Trust,
        api_key: Option<String>,
        ops_token: Option<String>,
    ) -> eyre::Result<Self> {
        let client = Client::connect(&url, trust.policy())?;
        home.save_refreshes(&url, client.transport());
        Ok(Self {
            home,
            url,
            trust,
            client,
            api_key,
            ops_token,
            operator_key_file: None,
        })
    }

    /// Sign the client in: the API key if given, else the saved session
    /// (refreshed when it is about to expire). Without either, requests go
    /// out unauthenticated and the node says what they need.
    pub async fn authenticate(&self) -> eyre::Result<()> {
        if let Some(key) = &self.api_key {
            self.client.use_api_key(key).await;
            return Ok(());
        }
        if let Some(s) = self.home.session(&self.url) {
            self.client.use_session(s.clone()).await;
            if s.expires_at <= now() + 30 {
                let _fresh = self.client.refresh().await?;
            }
        }
        Ok(())
    }

    /// A client for another node of the same cluster, with the same trust.
    pub fn at(&self, url: &str) -> eyre::Result<Client> {
        Client::connect(url, self.trust.policy())
    }

    /// The app instance an argument names: an alias of this account, or
    /// the id itself.
    pub async fn app(&self, name: &str) -> eyre::Result<String> {
        if self.api_key.is_none() && self.home.session(&self.url).is_none() {
            return Ok(name.to_owned());
        }
        Ok(match self.client.auth().alias_get(name).await {
            Ok(a) => a.app_id,
            Err(_) => name.to_owned(),
        })
    }

    /// Any route by its path (`meroctl raw`): `method` with `body`, and with
    /// `--dev-passkey` a `412 CONFIRM_REQUIRED` answered with that file's
    /// passkey; without it the request is sent as is.
    pub async fn raw(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
        dev_passkey: Option<&Path>,
    ) -> eyre::Result<Value> {
        let mut req = Request::new(method, path);
        if let Some(body) = body {
            req = req.json(body);
        }
        let mut pk = DevPasskey::load(dev_passkey)?;
        let out = match pk.get() {
            Some(pk) => self.client.transport().confirmed(req, pk).await,
            None => self.client.transport().json(req).await,
        };
        pk.save()?;
        Ok(out?)
    }
}

/// A command's typed answer as the JSON it prints.
pub fn to_json<T: Serialize>(answer: &T) -> eyre::Result<Value> {
    Ok(serde_json::to_value(answer)?)
}

/// The development passkey a command approves with (`--dev-passkey`), if any:
/// loaded for the request and saved after it, whatever the answer (its
/// counter moved). Without one, a route that needs approval answers `412
/// CONFIRM_REQUIRED` and the owner approves in the console.
pub struct DevPasskey {
    file: Option<PathBuf>,
    passkey: Option<SoftAuthenticator>,
}

impl DevPasskey {
    pub fn load(file: Option<&Path>) -> eyre::Result<Self> {
        let passkey = file.map(load_dev_passkey).transpose()?;
        Ok(Self {
            file: file.map(Path::to_path_buf),
            passkey,
        })
    }

    /// The passkey for a generated method's `passkey` argument.
    pub fn get(&mut self) -> Option<&mut dyn Passkey> {
        self.passkey.as_mut().map(|p| p as &mut dyn Passkey)
    }

    pub fn save(self) -> eyre::Result<()> {
        match (self.file, self.passkey) {
            (Some(file), Some(pk)) => save_passkey(&file, &pk),
            _ => Ok(()),
        }
    }
}

/// Keep a development passkey after use: its counter moved.
pub fn save_passkey(file: &Path, pk: &SoftAuthenticator) -> eyre::Result<()> {
    write_private(file, &pk.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home(dir: &Path, profile: EndpointProfile) -> Home {
        Home {
            dir: dir.to_owned(),
            profile,
        }
    }

    /// Production keeps its state where meroctl always did; staging's is
    /// its own, so nothing saved under one is read under the other.
    #[test]
    fn each_profile_keeps_its_own_credentials() {
        let dir = tempfile::tempdir().unwrap();
        let production = home(dir.path(), EndpointProfile::Production);
        let staging = home(dir.path(), EndpointProfile::Staging);
        assert_eq!(production.state_dir(), dir.path().join("meroctl"));
        assert_eq!(
            staging.state_dir(),
            dir.path().join("meroctl/profiles/staging")
        );

        // A registry key saved under one URL is not found under the other
        // profile, even for the same URL.
        production
            .save_registry_key("https://r.example", Some("prod-key"))
            .unwrap();
        assert_eq!(staging.registry_key("https://r.example"), None);
        staging
            .save_registry_key("https://r.example", Some("staging-key"))
            .unwrap();
        assert_eq!(
            production.registry_key("https://r.example").as_deref(),
            Some("prod-key")
        );

        // Sessions and saved nodes alike.
        let session = Session {
            account_id: "acc".into(),
            session_token: "s".into(),
            expires_at: 1,
            refresh_token: "r".into(),
        };
        production
            .save_session("https://n1.example", Some(&session))
            .unwrap();
        assert!(staging.session("https://n1.example").is_none());
        let nodes = Nodes {
            default: Some("n1".into()),
            ..Nodes::default()
        };
        production.save_nodes(&nodes).unwrap();
        assert_eq!(staging.nodes().default, None);
    }

    /// A file that already exists with a wider mode (an older meroctl's, or
    /// one the user made) is narrowed too: it holds a session.
    #[cfg(unix)]
    #[test]
    fn an_existing_file_is_rewritten_owner_only() {
        use std::os::unix::fs::PermissionsExt as _;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.json");
        std::fs::write(&path, "{}").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();

        write_private(&path, "{\"a\":1}").unwrap();

        assert_eq!(std::fs::read_to_string(&path).unwrap(), "{\"a\":1}");
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
}
