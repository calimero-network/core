//! What a stopped node's data directory holds (`merod inspect`),
//! read offline. Without the storage key: the raw layout (sizes
//! are sealed sizes). With it: each group's metadata (vote, applied index,
//! membership) too. The store is opened for writing, so stop the node first.

use std::path::Path;

use serde_json::Value;

pub fn inspect(data_dir: &Path, storage_key: Option<[u8; 32]>) -> eyre::Result<Value> {
    let store = calimero_log::store::store_path(data_dir);
    if !store.exists() {
        eyre::bail!("{} holds no node store", data_dir.display());
    }
    // The store is sealed under the cluster key, which K_r unwraps.
    let key = match storage_key {
        Some(k_r) => Some(crate::cluster_key::load(data_dir, &k_r)?.ok_or_else(|| {
            eyre::eyre!("{} holds a store but no cluster key", data_dir.display())
        })?),
        None => None,
    };
    let db = calimero_log::store::Db::open(data_dir, &key.unwrap_or([0; 32]))?;
    let summary = db.summary()?;
    let mut out = serde_json::to_value(&summary)?;
    if key.is_some() {
        for (group, g) in &summary.groups {
            for name in &g.meta {
                let value: Option<calimero_cbor::Value> = db
                    .get_meta(*group, name)
                    .map_err(|e| eyre::eyre!("group {group} {name}: {e} (wrong key?)"))?;
                out["groups"][group.to_string()]["values"][name] =
                    value.map(shown).unwrap_or_default();
            }
        }
    }
    Ok(out)
}

/// A stored CBOR value as JSON, to print: a map key that is not text is its JSON text (a
/// membership's node ids), bytes are hex, a tag is `{ tag, value }`.
fn shown(v: calimero_cbor::Value) -> Value {
    use calimero_cbor::Value as C;
    match v {
        C::Integer(n) => u64::try_from(n)
            .map(Value::from)
            .or_else(|_| i64::try_from(n).map(Value::from))
            .unwrap_or_else(|_| Value::String(n.to_string())),
        C::Float(f) => serde_json::Number::from_f64(f).map_or(Value::Null, Value::Number),
        C::Text(t) => Value::String(t),
        C::Bytes(b) => Value::String(hex::encode(b)),
        C::Bool(b) => Value::Bool(b),
        C::Null => Value::Null,
        C::Tag(tag, inner) => serde_json::json!({ "tag": tag, "value": shown(*inner) }),
        C::Array(items) => Value::Array(items.into_iter().map(shown).collect()),
        C::Map(entries) => Value::Object(
            entries
                .into_iter()
                .map(|(k, v)| {
                    let key = match k {
                        C::Text(t) => t,
                        other => shown(other).to_string(),
                    };
                    (key, shown(v))
                })
                .collect(),
        ),
    }
}
