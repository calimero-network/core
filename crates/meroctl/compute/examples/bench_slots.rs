//! Local benchmark: `cargo run --release -p meroctl-compute --example bench_slots -- COMPONENT METHOD SECS SLOTS INPUT...`
//!
//! SLOTS is a comma-separated list of concurrent run counts, e.g. `1,4,8,16`.
fn main() -> eyre::Result<()> {
    let a: Vec<String> = std::env::args().collect();
    eyre::ensure!(
        a.len() >= 5,
        "usage: bench_slots COMPONENT METHOD SECS SLOTS INPUT..."
    );
    let slots = a[4]
        .split(',')
        .map(str::parse)
        .collect::<Result<Vec<usize>, _>>()?;
    let inputs: Vec<std::path::PathBuf> = a[5..].iter().map(Into::into).collect();
    let rows = meroctl_compute::bench_slots(
        std::path::Path::new(&a[1]),
        &a[2],
        &inputs,
        &slots,
        a[3].parse()?,
    )?;
    println!("{}", serde_json::to_string(&rows)?);
    Ok(())
}
