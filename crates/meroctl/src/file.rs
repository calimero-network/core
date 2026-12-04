//! Taking one file of an instance out to disk (`meroctl app export <ref>`).

use std::path::Path;

use serde_json::{json, Value};

use crate::env::Env;
use crate::part::write_atomically;

/// Exports file `id` of `app` and writes its plaintext to `out`; prints `{ id, size, path }`.
/// `out` appears only once every check passed.
pub async fn download(env: &Env, app: &str, id: &str, out: &Path) -> eyre::Result<Value> {
    let done = write_atomically(out, async |file| {
        Ok(env.client.export_ref(app, id, file).await?)
    })
    .await?;
    Ok(json!({ "id": id, "size": done.size, "path": out.display().to_string() }))
}
