//! `meroctl cloud`: Calimero Cloud (the console's manager API, mdma) and the
//! compute a cluster runs. `login` keeps a console session, `orgs` and
//! `clusters` list and create, `use` saves a cluster's node as the default
//! node; `compute` is a cluster's pipelines and compute runs (any cluster,
//! `local` included, through `--node`).
//!
//! Two credentials sign in. A console session (Google sign-in): `login --token`
//! takes the session token the console shows, and the manager's
//! `X-MDMA-Session-Refresh` header keeps it fresh. An organization's API key
//! (`ck_live_…`, made with `keys create`): `login --api-key`, or
//! `CALIMERO_CLOUD_API_KEY` with nothing saved, for an agent or CI; it acts
//! only within its organization and its scopes, and never renews. A key also
//! publishes (`meroctl app publish --org`).

use std::path::PathBuf;

use clap::Subcommand;
use eyre::{bail, eyre, WrapErr};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::env::{write_private, Home, SavedNode};

pub const DEFAULT_CLOUD: &str = "https://cloud.calimero.network";
const REFRESH_HEADER: &str = "x-mdma-session-refresh";

#[derive(Debug, Subcommand)]
pub enum CloudCmd {
    /// Keep a credential for the commands below, checked against the Cloud: a
    /// signed-in console's session token (the bearer it sends the manager), or
    /// an organization's API key.
    Login {
        /// The session token (also `CALIMERO_CLOUD_TOKEN`).
        #[arg(
            long,
            env = "CALIMERO_CLOUD_TOKEN",
            hide_env_values = true,
            required_unless_present = "api_key",
            conflicts_with = "api_key"
        )]
        token: Option<String>,
        /// An organization's API key (`ck_live_…`). `CALIMERO_CLOUD_API_KEY`
        /// is used without `login`, and wins over what is saved.
        #[arg(long)]
        api_key: Option<String>,
        /// The Cloud.
        #[arg(long, env = "CALIMERO_CLOUD_URL", default_value = DEFAULT_CLOUD)]
        url: String,
    },
    /// Forget the saved session.
    Logout,
    /// Your organizations, the personal one first.
    Orgs,
    /// Your dedicated clusters, and a new one.
    #[command(subcommand)]
    Clusters(ClustersCmd),
    /// An organization's API keys, for an agent or CI (an organization admin,
    /// signed in with a console session).
    #[command(subcommand)]
    Keys(KeysCmd),
    /// Save a cluster's node as a meroctl node (default: named after the
    /// cluster) and make it the default, so every other command talks to it.
    Use {
        /// The cluster's id or name.
        cluster: String,
        /// The saved node's name.
        #[arg(long = "as")]
        name: Option<String>,
    },
    /// A cluster's compute: pipelines and the logs of compute runs. Talks to
    /// the node `--node` names (the default after `cloud use`; `local` works too).
    #[command(subcommand)]
    Compute(ComputeCmd),
}

#[derive(Debug, Subcommand)]
pub enum ClustersCmd {
    /// Every cluster you can see, with its nodes' URLs.
    #[command(alias = "ls")]
    List,
    /// A new dedicated cluster (an organization admin; quota and a payment method).
    Create {
        name: String,
        /// The organization (default: your personal one).
        #[arg(long)]
        org: Option<String>,
        /// The cluster's size, as the console offers it.
        #[arg(long)]
        size: String,
        #[arg(long)]
        region: Option<String>,
    },
    /// More nodes for a dedicated cluster, billed per hour as extra nodes; only
    /// within the nodes Calimero approved for it (the organization's node quota).
    AddNodes {
        /// The cluster's id or name.
        cluster: String,
        /// How many.
        #[arg(long, default_value_t = 1)]
        count: u32,
        /// `replica` holds app replicas; `job` runs compute only.
        #[arg(long, value_parser = ["replica", "job"], default_value = "replica")]
        role: String,
        /// A zone (default: the one with the fewest nodes of that role).
        #[arg(long)]
        zone: Option<String>,
    },
    /// Remove a node added to a dedicated cluster: its app replicas move to the
    /// other nodes first, then its VM is deleted. Founding nodes stay.
    RemoveNode {
        /// The cluster's id or name.
        cluster: String,
        /// The node's id (`clusters list`).
        node: u32,
    },
}

#[derive(Debug, Subcommand)]
pub enum KeysCmd {
    /// The organization's live keys: name, prefix, scopes, creator, last use.
    #[command(alias = "ls")]
    List {
        /// The organization (default: your personal one).
        #[arg(long)]
        org: Option<String>,
    },
    /// A new key. The secret is in this answer only: the Cloud keeps its hash.
    Create {
        /// What the key is for, e.g. `deploy-agent`.
        name: String,
        /// What it may do (repeat, or comma-separated), e.g. `clusters:read`;
        /// the Cloud refuses a scope it does not offer and names those it does.
        #[arg(long = "scope", value_delimiter = ',', required = true)]
        scopes: Vec<String>,
        /// Days until the key stops working (1 to 3650; default: never).
        #[arg(long, value_parser = clap::value_parser!(u16).range(1..=3650))]
        expires_in_days: Option<u16>,
        /// The organization (default: your personal one).
        #[arg(long)]
        org: Option<String>,
    },
    /// Revoke a key: every request with it is refused from now on.
    Revoke {
        /// The key's id (`keys list`).
        id: u64,
        /// The organization (default: your personal one).
        #[arg(long)]
        org: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ComputeCmd {
    /// An instance's pipelines: validate, estimate, run, follow, receipts, outputs.
    #[command(subcommand)]
    Pipeline(crate::pipeline::PipelineCmd),
    /// A compute run's module log (stdout, stderr and `log` lines), where an earlier release
    /// kept one: a current cluster keeps none (`meroctl local compute run` shows them).
    Logs {
        /// The app instance (alias or id).
        app: String,
        run: String,
        /// The attempt (default: the latest that kept a log).
        #[arg(long)]
        attempt: Option<u32>,
    },
}

impl CloudCmd {
    /// Talks to a node, not to the Cloud: `main` connects first.
    pub fn needs_node(&self) -> bool {
        matches!(self, Self::Compute(_))
    }
}

/// Which credential a bearer is: a console session renews, a key does not.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    /// A file saved before keys existed holds a session.
    #[default]
    Session,
    ApiKey,
}

/// The saved credential, `{home}/meroctl/cloud.json` (owner-only).
#[derive(Debug, Serialize, Deserialize)]
struct Saved {
    url: String,
    token: String,
    #[serde(default)]
    kind: Kind,
}

const API_KEY_ENV: &str = "CALIMERO_CLOUD_API_KEY";
const URL_ENV: &str = "CALIMERO_CLOUD_URL";

fn file(home: &Home) -> PathBuf {
    home.dir.join("meroctl").join("cloud.json")
}

fn load(home: &Home) -> eyre::Result<Saved> {
    let text = std::fs::read_to_string(file(home)).map_err(|_| {
        eyre!(
            "not signed in to the Cloud: meroctl cloud login --token <session token>, \
             or an organization's API key in {API_KEY_ENV}"
        )
    })?;
    Ok(serde_json::from_str(&text)?)
}

fn save(home: &Home, saved: &Saved) -> eyre::Result<()> {
    write_private(&file(home), &serde_json::to_string_pretty(saved)?)
}

/// The API key in `CALIMERO_CLOUD_API_KEY`, at `CALIMERO_CLOUD_URL` (default
/// the Cloud): nothing is read from or written to `cloud.json`.
fn key_from_env() -> Option<Saved> {
    let token = std::env::var(API_KEY_ENV)
        .ok()
        .filter(|k| !k.trim().is_empty())?;
    let url = std::env::var(URL_ENV)
        .ok()
        .filter(|u| !u.trim().is_empty())
        .unwrap_or_else(|| DEFAULT_CLOUD.to_owned());
    Some(Saved {
        url,
        token: token.trim().to_owned(),
        kind: Kind::ApiKey,
    })
}

/// One manager request (`path` under `/api/`) with the key in the environment,
/// else the saved credential; a session's refreshed token is saved.
async fn call(home: &Home, method: Method, path: &str, body: Option<Value>) -> eyre::Result<Value> {
    if let Some(key) = key_from_env() {
        return Ok(request(&key, method, path, body).await?.0);
    }
    let mut saved = load(home)?;
    let (answer, refreshed) = request(&saved, method, path, body).await?;
    if let Some(token) = refreshed.filter(|_| saved.kind == Kind::Session) {
        saved.token = token;
        save(home, &saved)?;
    }
    Ok(answer)
}

async fn request(
    cred: &Saved,
    method: Method,
    path: &str,
    body: Option<Value>,
) -> eyre::Result<(Value, Option<String>)> {
    let (url, token) = (&cred.url, &cred.token);
    let base = url.trim_end_matches('/');
    if !base.starts_with("https://") && !crate::make::is_loopback(base) {
        bail!("the Cloud URL must be https:// (a credential is never sent in the clear)");
    }
    let mut req = calimero_utils_tls::http_client()
        .build()?
        .request(method, format!("{base}/api/{path}"))
        .bearer_auth(token);
    if let Some(body) = body {
        req = req.json(&body);
    }
    let res = req
        .send()
        .await
        .wrap_err_with(|| format!("reaching {base}"))?;
    let status = res.status();
    let refreshed = res
        .headers()
        .get(REFRESH_HEADER)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let answer: Value = res.json().await.unwrap_or(Value::Null);
    if status == reqwest::StatusCode::UNAUTHORIZED {
        match cred.kind {
            Kind::Session => {
                bail!("the Cloud refused the session (401): sign in again with meroctl cloud login")
            }
            Kind::ApiKey => bail!(
                "the Cloud refused the API key (401): it is revoked, mistyped, or this route \
                 takes a console session only"
            ),
        }
    }
    if !status.is_success() {
        let detail = answer["detail"]
            .as_str()
            .or(answer["message"].as_str())
            .or(answer["error"].as_str())
            .map(str::to_owned)
            .unwrap_or_else(|| answer.to_string());
        bail!("the Cloud answered {status}: {detail}");
    }
    Ok((answer, refreshed))
}

/// The organization a key command names, else the caller's personal one (the
/// manager's org paths take a slug, `id` in its `orgs` answer).
async fn org_slug(home: &Home, org: Option<String>) -> eyre::Result<String> {
    if let Some(org) = org {
        return Ok(org);
    }
    let orgs = call(home, Method::GET, "orgs", None).await?;
    let list = orgs
        .as_array()
        .ok_or_else(|| eyre!("the Cloud answered no organization list"))?;
    list.iter()
        .find(|o| o["personal"] == true)
        .or_else(|| list.first())
        .and_then(|o| o["id"].as_str())
        .map(str::to_owned)
        .ok_or_else(|| eyre!("no organization: name one with --org"))
}

/// A cluster's numeric id: as given, else the id of the cluster of that name
/// (`GET /api/clusters`, which a key needs `clusters:read` for).
async fn cluster_id(home: &Home, cluster: &str) -> eyre::Result<u64> {
    if let Ok(id) = cluster.parse::<u64>() {
        return Ok(id);
    }
    let all = call(home, Method::GET, "clusters", None).await?;
    all.as_array()
        .or_else(|| all["clusters"].as_array())
        .ok_or_else(|| eyre!("the Cloud answered no cluster list"))?
        .iter()
        .find(|c| c["name"] == cluster)
        .and_then(|c| c["id"].as_u64())
        .ok_or_else(|| eyre!("no cluster {cluster} (meroctl cloud clusters list)"))
}

/// An org path segment: a slug is `[a-z0-9-]`, so anything else is refused
/// rather than escaped into another route.
fn org_path(org: &str) -> eyre::Result<String> {
    if org.is_empty()
        || !org
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        bail!("not an organization: {org:?} (meroctl cloud orgs)");
    }
    Ok(format!("orgs/{org}/api-keys"))
}

async fn keys(cmd: KeysCmd, home: &Home) -> eyre::Result<Value> {
    match cmd {
        KeysCmd::List { org } => {
            let path = org_path(&org_slug(home, org).await?)?;
            call(home, Method::GET, &path, None).await
        }
        KeysCmd::Create {
            name,
            scopes,
            expires_in_days,
            org,
        } => {
            let path = org_path(&org_slug(home, org).await?)?;
            let mut body = json!({ "name": name, "scopes": scopes });
            if let Some(days) = expires_in_days {
                body["expires_in_days"] = json!(days);
            }
            call(home, Method::POST, &path, Some(body)).await
        }
        KeysCmd::Revoke { id, org } => {
            let path = format!("{}/{id}", org_path(&org_slug(home, org).await?)?);
            call(home, Method::DELETE, &path, None).await
        }
    }
}

/// The commands that talk to the Cloud itself.
pub async fn run(cmd: CloudCmd, home: &Home) -> eyre::Result<Value> {
    match cmd {
        CloudCmd::Login {
            token,
            api_key,
            url,
        } => {
            if let Some(key) = api_key {
                // A key is checked on a route a key may call: `orgs` is a person's.
                let cred = Saved {
                    url: url.clone(),
                    token: key.trim().to_owned(),
                    kind: Kind::ApiKey,
                };
                let (clusters, _) = request(&cred, Method::GET, "clusters", None).await?;
                save(home, &cred)?;
                return Ok(json!({ "cloud": url, "credential": "api_key", "clusters": clusters }));
            }
            let token = token.ok_or_else(|| eyre!("--token or --api-key"))?;
            let mut cred = Saved {
                url: url.clone(),
                token,
                kind: Kind::Session,
            };
            let (orgs, refreshed) = request(&cred, Method::GET, "orgs", None).await?;
            if let Some(token) = refreshed {
                cred.token = token;
            }
            save(home, &cred)?;
            Ok(json!({ "cloud": url, "credential": "session", "orgs": orgs }))
        }
        CloudCmd::Logout => {
            let _ = std::fs::remove_file(file(home));
            Ok(Value::Null)
        }
        CloudCmd::Orgs => call(home, Method::GET, "orgs", None).await,
        CloudCmd::Keys(cmd) => keys(cmd, home).await,
        CloudCmd::Clusters(ClustersCmd::List) => call(home, Method::GET, "clusters", None).await,
        CloudCmd::Clusters(ClustersCmd::AddNodes {
            cluster,
            count,
            role,
            zone,
        }) => {
            let id = cluster_id(home, &cluster).await?;
            let mut body = json!({ "count": count, "role": role });
            if let Some(zone) = zone {
                body["zone"] = json!(zone);
            }
            call(
                home,
                Method::POST,
                &format!("dedicated/{id}/nodes"),
                Some(body),
            )
            .await
        }
        CloudCmd::Clusters(ClustersCmd::RemoveNode { cluster, node }) => {
            let id = cluster_id(home, &cluster).await?;
            call(
                home,
                Method::DELETE,
                &format!("dedicated/{id}/nodes/{node}"),
                None,
            )
            .await
        }
        CloudCmd::Clusters(ClustersCmd::Create {
            name,
            org,
            size,
            region,
        }) => {
            let mut body = json!({ "name": name, "size": size });
            if let Some(org) = org {
                body["org"] = json!(org);
            }
            if let Some(region) = region {
                body["region"] = json!(region);
            }
            call(home, Method::POST, "clusters", Some(body)).await
        }
        CloudCmd::Use { cluster, name } => {
            let all = call(home, Method::GET, "clusters", None).await?;
            let list = all
                .as_array()
                .or_else(|| all["clusters"].as_array())
                .ok_or_else(|| eyre!("the Cloud answered no cluster list"))?;
            let found = list
                .iter()
                .find(|c| c["id"] == cluster.as_str() || c["name"] == cluster.as_str())
                .ok_or_else(|| eyre!("no cluster {cluster} (meroctl cloud clusters list)"))?;
            let url = found["nodes"]
                .as_array()
                .and_then(|n| n.iter().find_map(|n| n["public_url"].as_str()))
                .ok_or_else(|| eyre!("cluster {cluster} has no node with a public URL yet"))?;
            let name = name.unwrap_or_else(|| {
                found["name"]
                    .as_str()
                    .unwrap_or(&cluster)
                    .chars()
                    .map(|c| {
                        if c.is_ascii_alphanumeric() || c == '-' {
                            c
                        } else {
                            '-'
                        }
                    })
                    .collect()
            });
            let mut nodes = home.nodes();
            let _ = nodes.nodes.insert(
                name.clone(),
                SavedNode {
                    url: url.to_owned(),
                    allow_mock: false,
                },
            );
            nodes.default = Some(name.clone());
            home.save_nodes(&nodes)?;
            Ok(json!({ "node": name, "url": url, "default": true }))
        }
        CloudCmd::Compute(_) => unreachable!("connects first (main)"),
    }
}
