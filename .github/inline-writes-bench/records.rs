//! Prints JSON records of the storage benches' generator, one a line, or writes them to a cluster:
//! records KIND FIRST COUNT
//! records write URL API_KEY APP KIND PREFIX KEYS FIRST COUNT SECS WRITERS RATE
//! Write `n` from FIRST on sets the key `PREFIX<n mod KEYS>`; it ends after COUNT writes or SECS
//! seconds. RATE is all writers' writes a second; 0: each writes back to back.
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

#[allow(dead_code)]
#[path = "../benches/realistic.rs"]
mod realistic;

fn record(kind: &str, n: u64) -> String {
    realistic::Records::new(kind, 7 ^ n).json(n)
}

#[tokio::main]
async fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args[0] != "write" {
        let (first, count): (u64, u64) = (args[1].parse().unwrap(), args[2].parse().unwrap());
        for i in first..first + count {
            println!("{}", record(&args[0], i));
        }
        return;
    }
    let [url, api_key, app, kind, prefix, numbers @ ..] = &args[1..] else {
        panic!("records write URL API_KEY APP KIND PREFIX KEYS FIRST COUNT SECS WRITERS RATE")
    };
    let numbers: Vec<u64> = numbers.iter().map(|n| n.parse().unwrap()).collect();
    let [keys, first, count, secs, writers, rate] = numbers[..] else {
        panic!("six numbers")
    };
    let intents = Arc::<str>::from(format!("{url}apps/{app}/intents"));
    let http = reqwest::Client::builder().no_proxy().build().unwrap();
    let (next, start) = (Arc::new(AtomicU64::new(0)), Instant::now());
    let end = start + Duration::from_secs(secs);
    let mut tasks = Vec::new();
    for _ in 0..writers {
        let (http, next, intents) = (http.clone(), Arc::clone(&next), Arc::clone(&intents));
        let (api_key, kind, prefix) = (api_key.clone(), kind.clone(), prefix.clone());
        tasks.push(tokio::spawn(async move {
            let (mut times, mut errors, mut bytes, mut last) = (Vec::new(), 0_u64, 0, 0);
            loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                if i >= count || Instant::now() >= end {
                    break;
                }
                let n = first + i;
                let (key, value) = (format!("{prefix}{:08}", n % keys), record(&kind, n));
                let size = (key.len() + value.len()) as u64;
                let body = serde_json::json!({"method": "put", "args": {"key": key, "value": value}});
                if let Some(due) = (i * 1_000_000).checked_div(rate) {
                    tokio::time::sleep_until((start + Duration::from_micros(due)).into()).await;
                }
                // A loaded node, or one without a leader, answers an error: again.
                loop {
                    let sent = Instant::now();
                    let answer = http.post(&*intents).bearer_auth(&api_key).json(&body).send();
                    if let Ok(ok) = answer.await.and_then(|a| a.error_for_status()) {
                        let ok: serde_json::Value = ok.json().await.unwrap();
                        times.push(sent.elapsed().as_secs_f64() * 1e3);
                        bytes += size;
                        last = last.max(ok["index"].as_u64().unwrap());
                        break;
                    }
                    errors += 1;
                    if Instant::now() >= end {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                }
            }
            (times, errors, bytes, last)
        }));
    }
    let (mut times, mut errors, mut bytes, mut last) = (Vec::new(), 0, 0, 0);
    for task in tasks {
        let (t, e, b, l) = task.await.unwrap();
        times.extend(t);
        (errors, bytes, last) = (errors + e, bytes + b, last.max(l));
    }
    let seconds = start.elapsed().as_secs_f64();
    times.sort_by(f64::total_cmp);
    let pct = |p: f64| times.get(((times.len() as f64 - 1.0) * p).round() as usize);
    println!(
        "{}",
        serde_json::json!({
            "writes": times.len(), "seconds": seconds, "errors": errors, "bytes": bytes, "last": last,
            "writesPerSecond": times.len() as f64 / seconds, "p50Ms": pct(0.5), "p99Ms": pct(0.99),
        })
    );
}
