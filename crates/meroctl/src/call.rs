//! `meroctl call`: a write, a view, a watched view; a write may carry a byte body and a view
//! answered as a stream is written to a file or stdout.

use std::io::Read as _;
use std::path::{Path, PathBuf};

use calimero_client::types::{IntentsRequestMaxUsage, ViewsRequestConsistency};
use clap::Args;
use serde_json::{json, Value};

use crate::env::{json_arg, read_file, to_json, DevPasskey, Env};
use crate::part::write_atomically;

const STDIO: &str = "-"; // `--body` reads stdin and `--output` writes stdout

#[derive(Debug, Args)]
pub struct CallArgs {
    /// The app instance (an id or an alias).
    #[arg(long = "instance", short = 'i', value_name = "INSTANCE")]
    #[arg(value_name = "INSTANCE")]
    context: String,
    method: String,
    /// JSON arguments.
    #[arg(long, default_value = "{}")]
    args: String,
    /// Read only (a view): no write, answered from `--min-index` or the leader.
    #[arg(long)]
    view: bool,
    /// A view from any replica at least this fresh, instead of the leader.
    #[arg(long, requires = "view")]
    min_index: Option<u64>,
    /// Watch a subscribable view: print it now, then its new answer each time it
    /// changes, one JSON line each.
    #[arg(long, requires = "view", conflicts_with = "min_index")]
    watch: bool,
    /// With `--watch`: stop after this many updates.
    #[arg(long, requires = "watch")]
    limit: Option<usize>,
    /// Retries with the same key are answered once.
    #[arg(long)]
    idempotency_key: Option<String>,
    /// For a method that needs a passkey confirmation per call (development clusters).
    #[arg(long)]
    dev_passkey: Option<PathBuf>,
    /// Send this file (`-`: stdin) as the call's byte body, up to 16 MiB; the method reads it
    /// as a file. `--args` travel beside it.
    #[arg(long, value_name = "FILE", conflicts_with_all = ["view", "dev_passkey"])]
    body: Option<PathBuf>,
    /// A view that answers a stream: write its bytes to this file (`-`: stdout), checked as
    /// they arrive. A file appears only once every check passed; stdout may already hold
    /// bytes when a check fails, which the exit status reports.
    #[arg(long, short, value_name = "FILE", requires = "view", conflicts_with_all = ["watch", "min_index"])]
    output: Option<PathBuf>,
    /// The budget of the job the call submits: `<fuel>,<wallMs>`.
    #[arg(long, value_name = "FUEL,WALL_MS", value_parser = max_usage, conflicts_with_all = ["view", "body"])]
    max_usage: Option<IntentsRequestMaxUsage>,
}

/// Runs the call; answers its JSON, or null where it wrote its own output.
pub async fn run(a: CallArgs, env: &Env) -> eyre::Result<Value> {
    // The body is read first: a missing file is refused before anything is sent.
    let body = a.body.as_deref().map(read_body).transpose()?;
    let app = env.app(&a.context).await?;
    let args = json_arg(&a.args)?;
    if a.watch {
        watch_view(&env.client, &app, &a.method, args, a.limit).await?;
        return Ok(Value::Null);
    }
    if let Some(out) = a.output.as_deref() {
        return view_to(env, &app, &a.method, &args, out).await;
    }
    if let Some(bytes) = body {
        let key = a.idempotency_key.as_deref();
        return to_json(
            &env.client
                .call_with_body(&app, &a.method, &args, key, bytes)
                .await?,
        );
    }
    let args = Some(args);
    if a.view {
        let (consistency, min_index) = match a.min_index {
            Some(i) => (ViewsRequestConsistency::Stale, Some(i)),
            None => (ViewsRequestConsistency::Strong, None),
        };
        return to_json(
            &env.client
                .apps()
                .view(&app, &a.method, args, Some(consistency), min_index)
                .await?,
        );
    }
    let mut pk = DevPasskey::load(a.dev_passkey.as_deref())?;
    let out = env
        .client
        .apps()
        .call(
            &app,
            &a.method,
            args,
            a.idempotency_key.as_deref(),
            a.max_usage,
            pk.get(),
        )
        .await;
    pk.save()?;
    to_json(&out?)
}

/// `--max-usage <fuel>,<wallMs>`, each an unsigned 64-bit integer.
fn max_usage(s: &str) -> Result<IntentsRequestMaxUsage, String> {
    let parts: Vec<&str> = s.split(',').collect();
    let [fuel, wall_ms] = parts[..] else {
        return Err("expected <fuel>,<wallMs>".into());
    };
    let int = |v: &str| {
        v.parse::<u64>()
            .map(|n| n.to_string())
            .map_err(|e| format!("{v}: {e}"))
    };
    Ok(IntentsRequestMaxUsage {
        fuel: int(fuel)?,
        wall_ms: int(wall_ms)?,
    })
}

/// The body file's bytes, or stdin's for `-`.
fn read_body(path: &Path) -> eyre::Result<Vec<u8>> {
    if path != Path::new(STDIO) {
        return read_file(path);
    }
    let mut bytes = Vec::new();
    let _read = std::io::stdin().lock().read_to_end(&mut bytes)?;
    Ok(bytes)
}

/// A streamed view into `out`: `{ size, sha256, path }`, or for stdout the same on stderr.
async fn view_to(
    env: &Env,
    app: &str,
    method: &str,
    args: &Value,
    out: &Path,
) -> eyre::Result<Value> {
    let client = &env.client;
    if out == Path::new(STDIO) {
        let done = client
            .view_stream_to(app, method, args, None, &mut tokio::io::stdout())
            .await?;
        eprintln!("{}", summary(&done, out));
        return Ok(Value::Null);
    }
    let done = write_atomically(out, async |file| {
        Ok(client.view_stream_to(app, method, args, None, file).await?)
    })
    .await?;
    Ok(summary(&done, out))
}

fn summary(done: &calimero_client::StreamedView, out: &Path) -> Value {
    json!({ "size": done.size, "sha256": hex::encode(done.sha256), "path": out.display().to_string() })
}

/// `call --view --watch`: the view now (`{ index, result }`), then its new answer each
/// time it changes (`{ index, result }`, `{ index, error }` for an app error, or `{ notice,
/// index, result }` read again when the answer was too large to push), one JSON line each;
/// `{ "ended": true, "reason" }` when the node drops the watch.
async fn watch_view(
    client: &calimero_client::Client,
    app: &str,
    method: &str,
    args: Value,
    limit: Option<usize>,
) -> eyre::Result<()> {
    use calimero_client::WatchNotice;
    use futures_util::StreamExt;

    let mut watch = client.watch(app, method, args.clone()).await?;
    println!(
        "{}",
        json!({ "index": watch.index, "result": watch.answer })
    );
    let mut reads = 0;
    while limit.is_none_or(|l| reads < l) {
        let line = match watch.notices.next().await {
            Some(WatchNotice::Answer { index, answer }) => {
                json!({ "index": index, "result": answer })
            }
            Some(WatchNotice::Failed { index, error }) => json!({ "index": index, "error": error }),
            Some(WatchNotice::Changed { index }) => {
                let v = client
                    .apps()
                    .view(
                        app,
                        method,
                        Some(args.clone()),
                        Some(ViewsRequestConsistency::Stale),
                        Some(index),
                    )
                    .await?;
                json!({ "notice": index, "index": v.index, "result": v.result })
            }
            Some(WatchNotice::Ended { reason }) => {
                println!("{}", json!({ "ended": true, "reason": reason }));
                break;
            }
            None => {
                println!("{}", json!({ "ended": true }));
                break;
            }
        };
        println!("{line}");
        reads += 1;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        call: CallArgs,
    }

    fn parse(extra: &[&str]) -> Result<CallArgs, clap::Error> {
        let args = ["meroctl", "-i", "app", "submit"].iter().chain(extra);
        Cli::try_parse_from(args).map(|c| c.call)
    }

    #[test]
    fn a_call_states_its_jobs_max_usage_as_fuel_and_wall_ms() {
        let stated = parse(&["--max-usage", "5000000,60000"]).unwrap().max_usage;
        let want = IntentsRequestMaxUsage {
            fuel: "5000000".into(),
            wall_ms: "60000".into(),
        };
        assert_eq!(stated, Some(want));
        for bad in ["5000000", "a,60000", "5,6,7", "-1,5"] {
            assert!(parse(&["--max-usage", bad]).is_err(), "{bad}");
        }
        assert!(
            parse(&["--max-usage", "5,6", "--view"]).is_err(),
            "a view submits nothing"
        );
    }
}
