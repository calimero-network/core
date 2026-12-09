//! `meroctl app egress`: read an app's "Allow public file links" switch, or set it.

use std::path::Path;

use serde_json::Value;

use crate::env::{to_json, DevPasskey, Env};
use crate::namespace::EgressState;

/// Reads the switch without a state; with one, sets it with the owner's passkey approval.
pub async fn run(
    env: &Env,
    app: &str,
    state: Option<EgressState>,
    dev_passkey: Option<&Path>,
) -> eyre::Result<Value> {
    let app = env.app(app).await?;
    let apps = env.client.apps();
    let Some(state) = state else {
        return to_json(&apps.bytes_egress_read(&app).await?);
    };
    let mut pk = DevPasskey::load(dev_passkey)?;
    let done = apps
        .bytes_egress_set(&app, state == EgressState::On, pk.get())
        .await;
    pk.save()?;
    to_json(&done?)
}
