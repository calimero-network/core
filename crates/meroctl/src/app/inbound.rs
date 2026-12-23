//! `meroctl app inbound`: an instance's inbound routes
//! ([Inbound routes](https://calimero-network.github.io/core/protocol/inbound/)).
//!
//! - `urls`: each route the instance's release declares, with its URL on the cluster.
//! - `log`: the requests the routes took or refused on the node reached.
//! - `on` / `off ROUTE`: switch a route, with the owner's passkey.
//! - `send URL`: sign a body as a sender would (`--stripe-secret`, `--hmac-secret`) and post
//!   it to a route, local or deployed; needs no session.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use clap::Subcommand;
use eyre::{bail, eyre, WrapErr};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::env::{to_json, DevPasskey, Env};

#[derive(Debug, Subcommand)]
pub enum InboundCmd {
    /// Each route the instance's release declares: its URL on the cluster, mode, methods,
    /// the check the node makes, and whether it is on.
    Urls {
        /// The app instance (alias or id).
        app: String,
    },
    /// The requests the instance's routes took or refused on the node reached, oldest first:
    /// route, time, status, the refusal's code, size and duration.
    Log {
        /// The app instance (alias or id).
        app: String,
    },
    /// Switch a route back on: its owner or an organization admin, with a passkey.
    On {
        /// The app instance (alias or id).
        app: String,
        /// The route's name.
        route: String,
        /// The passkey file that approves the change.
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    /// Switch a route off: a request on it answers 404 at once.
    Off {
        /// The app instance (alias or id).
        app: String,
        /// The route's name.
        route: String,
        /// The passkey file that approves the change.
        #[arg(long)]
        dev_passkey: Option<PathBuf>,
    },
    /// Post BODY to a route's URL as a sender would, signed with `--stripe-secret` (a
    /// `Stripe-Signature` at the current time) or `--hmac-secret` (hex HMAC-SHA256 of the body
    /// in `--hmac-header`, after `--hmac-prefix`), or unsigned. Prints the status and answer.
    Send {
        /// The route's URL (`meroctl app inbound urls`).
        url: String,
        /// The body: JSON or text, or `@FILE`.
        #[arg(long, default_value = "")]
        body: String,
        /// The HTTP method.
        #[arg(long, default_value = "POST")]
        method: String,
        /// Sign as Stripe does, with this endpoint signing secret.
        #[arg(long, conflicts_with = "hmac_secret")]
        stripe_secret: Option<String>,
        /// Sign the body with HMAC-SHA256 under this secret.
        #[arg(long)]
        hmac_secret: Option<String>,
        /// The header an HMAC signature goes in.
        #[arg(long, default_value = "x-signature")]
        hmac_header: String,
        /// A prefix before the hex signature (`sha256=`).
        #[arg(long, default_value = "")]
        hmac_prefix: String,
        /// Extra headers, `name: value`.
        #[arg(long = "header")]
        headers: Vec<String>,
    },
}

pub async fn run(cmd: InboundCmd, env: &Env) -> eyre::Result<Value> {
    let apps = env.client.apps();
    match cmd {
        InboundCmd::Urls { app } => to_json(&apps.inbound_routes(&env.app(&app).await?).await?),
        InboundCmd::Log { app } => to_json(&apps.inbound_deliveries(&env.app(&app).await?).await?),
        InboundCmd::On {
            app,
            route,
            dev_passkey,
        } => switch(env, &app, &route, true, dev_passkey.as_deref()).await,
        InboundCmd::Off {
            app,
            route,
            dev_passkey,
        } => switch(env, &app, &route, false, dev_passkey.as_deref()).await,
        InboundCmd::Send { .. } => unreachable!("runs before connecting (main)"),
    }
}

async fn switch(
    env: &Env,
    app: &str,
    route: &str,
    on: bool,
    dev_passkey: Option<&Path>,
) -> eyre::Result<Value> {
    let app = env.app(app).await?;
    let mut pk = DevPasskey::load(dev_passkey)?;
    let done = env
        .client
        .apps()
        .inbound_switch(&app, route, on, pk.get())
        .await;
    pk.save()?;
    to_json(&done?)
}

/// HMAC-SHA256 of `message` under `key`.
fn hmac_sha256(key: &[u8], message: &[u8]) -> Vec<u8> {
    let mut k = if key.len() > 64 {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    k.resize(64, 0);
    let pad = |b: u8| k.iter().map(|x| x ^ b).collect::<Vec<u8>>();
    let mut inner = Sha256::new();
    inner.update(pad(0x36));
    inner.update(message);
    let mut outer = Sha256::new();
    outer.update(pad(0x5c));
    outer.update(inner.finalize());
    outer.finalize().to_vec()
}

/// `Stripe-Signature` for `body` at `t` under `secret`.
fn stripe_signature(secret: &str, t: u64, body: &[u8]) -> String {
    let mut signed = format!("{t}.").into_bytes();
    signed.extend_from_slice(body);
    format!(
        "t={t},v1={}",
        hex::encode(hmac_sha256(secret.as_bytes(), &signed))
    )
}

/// `app inbound send`: no node session, only the route's URL.
pub async fn send(cmd: InboundCmd) -> eyre::Result<Value> {
    let InboundCmd::Send {
        url,
        body,
        method,
        stripe_secret,
        hmac_secret,
        hmac_header,
        hmac_prefix,
        headers,
    } = cmd
    else {
        bail!("not a send");
    };
    let body = match body.strip_prefix('@') {
        Some(path) => std::fs::read(path).wrap_err_with(|| format!("reading {path}"))?,
        None => body.into_bytes(),
    };
    let method = reqwest::Method::from_bytes(method.to_ascii_uppercase().as_bytes())
        .map_err(|_| eyre!("--method {method}: not an HTTP method"))?;
    let mut req = reqwest::Client::new().request(method, &url);
    if serde_json::from_slice::<Value>(&body).is_ok() {
        req = req.header("content-type", "application/json");
    }
    for h in &headers {
        let (name, value) = h
            .split_once(':')
            .ok_or_else(|| eyre!("--header {h:?}: name: value"))?;
        req = req.header(name.trim(), value.trim());
    }
    if let Some(secret) = stripe_secret {
        let t = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        req = req.header("stripe-signature", stripe_signature(&secret, t, &body));
    }
    if let Some(secret) = hmac_secret {
        let sig = hex::encode(hmac_sha256(secret.as_bytes(), &body));
        req = req.header(hmac_header.as_str(), format!("{hmac_prefix}{sig}"));
    }
    let r = req.body(body).send().await?;
    let status = r.status().as_u16();
    let text = r.text().await.unwrap_or_default();
    let answer = serde_json::from_str::<Value>(&text).unwrap_or(Value::String(text));
    Ok(json!({ "status": status, "answer": answer }))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The same vector the node's check passes (Python's `hmac`).
    #[test]
    fn a_stripe_signature_matches_the_nodes_vector() {
        let body = br#"{"id":"evt_1","type":"checkout.session.completed"}"#;
        assert_eq!(
            stripe_signature("whsec_test_secret", 1_700_000_000, body),
            "t=1700000000,v1=a13d4b1f9003bc2fb6c06224e878b6056185eaa50d40e1e7dc05517f8af41d7b"
        );
    }
}
