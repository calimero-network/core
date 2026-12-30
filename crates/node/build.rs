use std::path::PathBuf;

fn main() {
    // The release a bundle's `minRuntimeVersion` is checked against
    // (`crates/node/src/packages.rs`).
    calimero_build_utils::emit_release_version();
    deprecated_routes();
}

/// `api-deprecations.toml`'s deprecated routes, as `(method, route template, Unix seconds of
/// its `date`)` in `$OUT_DIR/deprecated_routes.rs`, for the `Deprecation` header
/// (`api::deprecation`). `scripts/check-api-compat.py` checks the file's shape; a file this
/// cannot read fails the build, since a deprecation must never be silently dropped.
fn deprecated_routes() {
    let dir =
        PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("Cargo sets CARGO_MANIFEST_DIR"));
    let file = dir.join("api-deprecations.toml");
    println!("cargo:rerun-if-changed={}", file.display());
    let text = std::fs::read_to_string(&file).unwrap_or_default();
    let doc: toml::Table = toml::from_str(&text).expect("api-deprecations.toml is not TOML");
    let mut out = String::from("&[\n");
    let entries = doc.get("deprecated").and_then(toml::Value::as_array);
    for entry in entries.into_iter().flatten() {
        let Some(route) = entry.get("route").and_then(toml::Value::as_str) else {
            continue;
        };
        let (method, path) = route
            .split_once(' ')
            .expect("api-deprecations.toml: a route is `METHOD /path`");
        let Some(toml::Value::Datetime(toml::value::Datetime {
            date: Some(date), ..
        })) = entry.get("date")
        else {
            panic!("api-deprecations.toml: {route} needs `date`, a TOML date");
        };
        let days = days_from_civil(date.year.into(), date.month.into(), date.day.into());
        out.push_str(&format!("    ({method:?}, {path:?}, {}),\n", days * 86_400));
    }
    out.push_str("]\n");
    let target = PathBuf::from(std::env::var("OUT_DIR").expect("Cargo sets OUT_DIR"));
    #[expect(clippy::disallowed_methods, reason = "a build's file, not a node's")]
    std::fs::write(target.join("deprecated_routes.rs"), out).expect("write deprecated_routes.rs");
}

/// Days from 1970-01-01 to a proleptic Gregorian date (H. Hinnant's `days_from_civil`).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let year = if month <= 2 { year - 1 } else { year };
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * ((month + 9) % 12) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    era * 146_097 + day_of_era - 719_468
}
