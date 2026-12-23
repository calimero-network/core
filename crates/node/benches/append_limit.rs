//! Writers of 1 KB and 100 KB values on one kv app of a running dev cluster:
//! `append_limit --url URL --kv kv.wasm --out FILE.json`. Every client goes to the app's leader.
//! Each load runs 3 s unmeasured, then [`SECS`] seconds.

#![allow(clippy::unwrap_used, reason = "a bench's panic is its report")]

use std::sync::Arc;
use std::time::{Duration, Instant};

use calimero_client::{Client, Policy};
use calimero_identity::testing::SoftAuthenticator;
use serde_json::{from_value, json, Value};

const SECS: u64 = 15;
const WARM: Duration = Duration::from_secs(3);
const TEXT: usize = 1 << 20; // the values are slices of one text no compressor shrinks much

fn text() -> String {
    let mut x = 0x9e37_79b9_7f4a_7c15_u64;
    let mut out = String::with_capacity(TEXT);
    while out.len() < TEXT {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        out.push(char::from(b'0' + (x >> 58) as u8)); // 64 ASCII characters from '0'
    }
    out.replace('\\', "z")
}

async fn load(clients: &[Arc<Client>], app: &str, text: &Arc<String>, size: usize) -> Value {
    let from = Instant::now() + WARM;
    let until = from + Duration::from_secs(SECS);
    let workers: Vec<_> = (clients.iter().cloned().enumerate())
        .map(|(w, c)| {
            let (app, text) = (app.to_owned(), Arc::clone(text));
            tokio::spawn(async move {
                let (mut times, mut errors, mut i) = (Vec::new(), 0_u64, 0_usize);
                while Instant::now() < until {
                    i += 1;
                    let start = (w * 7919 + i * 104_729) % (TEXT - size);
                    let key = format!("w{w}-{}", i % 8);
                    let args = json!({ "key": key, "value": &text[start..start + size] });
                    let at = Instant::now();
                    let sent = c.apps().call(&app, "put", Some(args), None, None, None);
                    match sent.await {
                        Ok(_) if at >= from => times.push(at.elapsed().as_secs_f64() * 1e3),
                        Ok(_) => {}
                        Err(e) => {
                            if errors == 0 {
                                eprintln!("client {w}: {e}");
                            }
                            errors += 1;
                        }
                    }
                }
                (times, errors)
            })
        })
        .collect();
    let (mut times, mut errors) = (Vec::new(), 0);
    for w in workers {
        let (t, e) = w.await.unwrap();
        times.extend(t);
        errors += e;
    }
    times.sort_by(f64::total_cmp);
    assert!(!times.is_empty(), "no call was answered");
    let calls = times.len() as f64;
    let at = |p: f64| times[((calls - 1.0) * p).round() as usize];
    json!({ "callsPerSecond": calls / SECS as f64, "p50Ms": at(0.5), "p99Ms": at(0.99), "errors": errors })
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().collect();
    let arg = |name: &str| {
        let at = args.iter().position(|a| a == name).expect(name);
        args[at + 1].clone()
    };
    let policy = Policy {
        allow_mock: true,
        ..Policy::default()
    };
    let url = arg("--url");
    let owner = Client::connect(&url, policy.clone()).unwrap();
    let mut passkey = SoftAuthenticator::new("localhost", "http://localhost:3000");
    let _signed = owner.sign_up(&mut passkey, "bench").await.unwrap();
    let wasm = std::fs::read(arg("--kv")).unwrap();
    let bundle = owner.packages().bundle_put(wasm).await.unwrap().hash;
    let new = from_value(json!({ "name": "kv", "bundle": bundle })).unwrap();
    let app = owner.apps().create(new).await.unwrap().app_id;
    let session = owner.session().await.unwrap();
    let mut clients = Vec::new();
    for i in 0..64 {
        let c = Client::connect(&url, policy.clone()).unwrap();
        c.use_session(session.clone()).await;
        c.follow_leaders(true);
        let first = json!({ "key": format!("w{i}-0"), "value": "v" });
        let sent = c.apps().call(&app, "put", Some(first), None, None, None);
        let _answer = sent.await.unwrap();
        clients.push(Arc::new(c));
    }
    let text = Arc::new(text());
    let report = json!({
        "1 KB, 64 writers": load(&clients, &app, &text, 1000).await,
        "1 KB, 1 writer": load(&clients[..1], &app, &text, 1000).await,
        "100 KB, 16 writers": load(&clients[..16], &app, &text, 100_000).await,
        "100 KB, 1 writer": load(&clients[..1], &app, &text, 100_000).await,
    });
    std::fs::write(arg("--out"), report.to_string()).unwrap();
}
