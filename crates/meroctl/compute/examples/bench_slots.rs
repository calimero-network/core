//! Local benchmark: `cargo run --release -p meroctl-compute --example bench_slots -- COMPONENT METHOD SECS SLOTS INPUT...`
fn main() {
    let a: Vec<String> = std::env::args().collect();
    let slots: Vec<usize> = a[4].split(',').map(|s| s.parse().unwrap()).collect();
    let inputs: Vec<std::path::PathBuf> = a[5..].iter().map(Into::into).collect();
    let rows = meroctl_compute::bench_slots(
        std::path::Path::new(&a[1]),
        &a[2],
        &inputs,
        &slots,
        a[3].parse().unwrap(),
    )
    .unwrap();
    println!("{}", serde_json::to_string(&rows).unwrap());
}
