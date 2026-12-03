use std::io::{Error as IoError, ErrorKind};
use std::path::Path;

use super::{command, Flavor};
use crate::commons::missing_tool;

/// A relative target dir names a directory under the caller's working directory, not one
/// nested under the crate, where cargo runs.
#[test]
fn a_relative_target_dir_is_the_callers_not_the_crates() {
    let cargo = command(
        Path::new("apps/kv"),
        Path::new("apps/kv/target"),
        Flavor::App,
    )
    .unwrap();
    let args: Vec<_> = cargo.get_args().collect();
    let at = args.iter().position(|a| *a == "--target-dir").unwrap();
    let target = Path::new(args[at + 1]);
    assert!(target.is_absolute(), "{}", target.display());
    assert_eq!(
        target,
        std::env::current_dir().unwrap().join("apps/kv/target")
    );
    assert_eq!(cargo.get_current_dir(), Some(Path::new("apps/kv")));
}

/// A build with no `cargo` on PATH names the tool and how to install it.
#[test]
fn a_missing_cargo_is_named_with_how_to_get_it() {
    let msg = missing_tool("cargo", IoError::from(ErrorKind::NotFound)).to_string();
    assert!(
        msg.contains("cargo not found") && msg.contains("rustup"),
        "{msg}"
    );
}
