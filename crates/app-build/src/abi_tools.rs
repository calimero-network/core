//! The command lines of `meroctl app codegen` and `meroctl app abi diff`: an app's OpenAPI
//! document and typed clients from its ABI ([`codegen`](crate::codegen)), and what changed
//! between two of its ABIs (`calimero_app_abi::diff`).

use std::path::PathBuf;

use calimero_app_abi::diff::diff;
use calimero_app_abi::load::load_one;
use eyre::{bail, eyre, Result as EyreResult};

use crate::codegen::{Codegen, Lang};

pub const CODEGEN_USAGE: &str = "usage: meroctl app codegen --abi <abi.json|app.wasm|app.mpk|manifest.json> --lang <ts|python|swift|kotlin|openapi> [-o <dir>] [--name <name>] [--package <kotlin package>] [--kotlin-serialization-plugin] [--service <name>] [--no-openapi]";
pub const DIFF_USAGE: &str = "usage: meroctl app abi diff <old> <new> [--service <name>] [--json]";

/// What `abi diff` found: the caller exits non-zero on a breaking change.
pub enum DiffOutcome {
    Compatible,
    Breaking,
}

/// `meroctl app codegen <args>`: prints each path it wrote.
pub fn codegen(args: impl Iterator<Item = String>) -> EyreResult<()> {
    let mut args = args;
    let (mut abi, mut lang) = (None, None);
    let mut out = PathBuf::from(".");
    let (mut name, mut service, mut package) = (None, None, None);
    let (mut plugin, mut openapi) = (false, true);
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "-h" | "--help" => {
                println!("{CODEGEN_USAGE}");
                return Ok(());
            }
            "--no-openapi" => openapi = false,
            "--kotlin-serialization-plugin" => plugin = true,
            "--abi" => abi = Some(PathBuf::from(value(&mut args, CODEGEN_USAGE)?)),
            "--lang" => {
                let value = value(&mut args, CODEGEN_USAGE)?;
                lang = Some(
                    value
                        .parse::<Lang>()
                        .map_err(|e| eyre!("{e}; {CODEGEN_USAGE}"))?,
                );
            }
            "-o" | "--out" => out = PathBuf::from(value(&mut args, CODEGEN_USAGE)?),
            "--name" => name = Some(value(&mut args, CODEGEN_USAGE)?),
            "--service" => service = Some(value(&mut args, CODEGEN_USAGE)?),
            "--package" => package = Some(value(&mut args, CODEGEN_USAGE)?),
            _ => bail!(CODEGEN_USAGE),
        }
    }
    let (Some(abi), Some(lang)) = (abi, lang) else {
        bail!(CODEGEN_USAGE);
    };
    let mut job = Codegen::new(abi, lang, out);
    job.name = name;
    job.service = service;
    job.package = package;
    job.kotlin_serialization_plugin = plugin;
    job.openapi = openapi;
    for path in job.run()? {
        println!("wrote {}", path.display());
    }
    Ok(())
}

/// `meroctl app abi diff <args>`: prints the report, as text or `--json`.
pub fn abi_diff(args: impl Iterator<Item = String>) -> EyreResult<DiffOutcome> {
    let mut args = args;
    let mut paths = Vec::new();
    let mut service = None;
    let mut as_json = false;
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "-h" | "--help" => {
                println!("{DIFF_USAGE}");
                return Ok(DiffOutcome::Compatible);
            }
            "--service" => service = Some(value(&mut args, DIFF_USAGE)?),
            "--json" => as_json = true,
            _ if arg.starts_with("--") => bail!(DIFF_USAGE),
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    let [old, new] = paths.as_slice() else {
        bail!(DIFF_USAGE);
    };
    let old = load_one(old, service.as_deref())?;
    let new = load_one(new, service.as_deref())?;
    let report = diff(&old.abi, &new.abi);
    if as_json {
        println!("{}", serde_json::to_string_pretty(&report.to_json())?);
    } else {
        print!("{report}");
    }
    Ok(if report.is_breaking() || report.state_error.is_some() {
        DiffOutcome::Breaking
    } else {
        DiffOutcome::Compatible
    })
}

/// The value after a flag, or the command's usage when there is none.
fn value(args: &mut impl Iterator<Item = String>, usage: &str) -> EyreResult<String> {
    args.next().ok_or_else(|| eyre!("{usage}"))
}
