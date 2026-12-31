//! What the node's RocksDB (the real store, its real tuning) makes of an app's state: each app
//! kind's records are written through the log store, then the `state` column's SST bytes are
//! read as the flushes and compactions left them and again after a full compaction, against
//! the key and value bytes written (the bytes a customer is billed).
//!
//! ```text
//! cargo bench -p calimero-node --bench state_compression --features testing -- \
//!     [--app crm|chat|wiki|issues|booking|iot|docs|agent|all] [--mb 300] [--out FILE.json]
//! ```

#![allow(
    clippy::disallowed_methods,
    clippy::unwrap_used,
    clippy::print_stdout,
    reason = "a bench's panic is its report, and it prints its measurements"
)]

use std::collections::BTreeMap;

use calimero_log::store::Db;
use calimero_log::StateTx;
use serde_json::{json, Value};

#[allow(
    dead_code,
    reason = "shared with state_on_disk, which uses the JSON form"
)]
mod realistic;

const CKV: u8 = b'c'; // the row family of an app's own rows (`rows::CKV`)
const SEED: u64 = 7; // fixed: the same bytes every run
const BATCH_BYTES: usize = 4 << 20; // one synced write per this many bytes

fn mb(bytes: u64) -> f64 {
    bytes as f64 / 1e6
}

fn levels_json(levels: &BTreeMap<i32, u64>) -> Value {
    json!(levels
        .iter()
        .map(|(l, b)| (format!("L{l}"), *b))
        .collect::<BTreeMap<_, _>>())
}

fn measure(app: &str, target: u64) -> Value {
    let dir = tempfile::tempdir().unwrap();
    let db = Db::open(dir.path(), &[7; 32]).unwrap();
    let state = db.bench_state(1);
    let mut records = realistic::Records::new(app, SEED);
    let (mut billed, mut rows, mut batch) = (0u64, 0u64, 0usize);
    let mut tx = StateTx::new(&state);
    while billed < target {
        let (key, value) = records.record(rows);
        billed += (key.len() + value.len()) as u64;
        batch += key.len() + value.len();
        tx.put_hidden(CKV, &key, &value); // as an app's own rows are stored
        rows += 1;
        if batch >= BATCH_BYTES {
            tx.commit().unwrap();
            tx = StateTx::new(&state);
            batch = 0;
        }
    }
    tx.commit().unwrap();
    db.bench_settle().unwrap();
    let settled = db.bench_state_levels().unwrap();
    db.bench_compact_state().unwrap();
    db.bench_settle().unwrap();
    let compacted = db.bench_state_levels().unwrap();
    let (s, c) = (
        settled.values().sum::<u64>(),
        compacted.values().sum::<u64>(),
    );
    let bottom = |l: &BTreeMap<i32, u64>| l.keys().max().copied().unwrap_or(0);
    println!(
        "{app:8} rows {rows:7} avg value {:5} B billed {:7.1} MB | settled {:7.1} MB {:.2}x (bottom L{} holds {:.0}%) | compacted {:7.1} MB {:.2}x",
        (billed / rows),
        mb(billed),
        mb(s),
        billed as f64 / s as f64,
        bottom(&settled),
        100.0 * settled.get(&bottom(&settled)).copied().unwrap_or(0) as f64 / s as f64,
        mb(c),
        billed as f64 / c as f64,
    );
    json!({
        "app": app, "rows": rows, "billedBytes": billed,
        "avgBilledPerRow": billed / rows,
        "settled": { "sstBytes": s, "levels": levels_json(&settled), "ratio": billed as f64 / s as f64 },
        "compacted": { "sstBytes": c, "levels": levels_json(&compacted), "ratio": billed as f64 / c as f64 },
    })
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str, default: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
            .unwrap_or_else(|| default.to_owned())
    };
    let target = arg("--mb", "300").parse::<u64>().unwrap() * 1_000_000;
    let app = arg("--app", "all");
    let apps: Vec<&str> = if app == "all" {
        realistic::APPS.to_vec()
    } else {
        vec![app.as_str()]
    };
    let results: Vec<Value> = apps.iter().map(|a| measure(a, target)).collect();
    if let Some(out) = args
        .iter()
        .position(|a| a == "--out")
        .and_then(|i| args.get(i + 1))
    {
        std::fs::write(
            out,
            serde_json::to_vec_pretty(&json!({ "apps": results })).unwrap(),
        )
        .unwrap();
    }
}
