//! Building a guest crate into its components.
//!
//! ```text
//! build_components(crate)
//!   ├─ build_component          cargo build → at_build → lift calimero:abi → Built (app)
//!   └─ when the ABI has a method of kind "compute":
//!      build_compute_component  the same, with --cfg calimero_compute,
//!                               into <target>/compute → Built (compute)
//! ```

use std::path::Path;

use eyre::{ensure, Result as EyreResult};
use serde_json::Value;

use crate::at_build;
use crate::cargo::{build_wasm, Flavor};
use crate::commons::lock_exclusive;
use crate::wasm::{abi_of, imports_of, initial_memory, lift_abi};

/// The compute build's own target dir, under the app's, so neither build invalidates the
/// other's artifacts.
const COMPUTE_TARGET_SUBDIR: &str = "compute";
/// The lock a build holds on its target dir.
const TARGET_LOCK: &str = ".calimero-app-build.lock";

/// A built component and what was read out of it.
#[derive(Debug)]
pub struct Built {
    pub component: Vec<u8>,
    /// The top-level `calimero:abi` section, parsed.
    pub abi: Option<Value>,
    /// The top-level imports ([`imports_of`]).
    pub imports: Vec<String>,
}

impl Built {
    /// A component as [`build_component`] answers it, read back from its bytes (a cached one).
    pub fn from_component(component: Vec<u8>) -> EyreResult<Self> {
        Ok(Self {
            abi: abi_of(&component)?,
            imports: imports_of(&component)?,
            component,
        })
    }

    /// Whether the ABI declares a method of kind `compute`, which needs a compute component.
    fn has_compute_methods(&self) -> bool {
        self.abi
            .as_ref()
            .and_then(|abi| abi["methods"].as_object())
            .is_some_and(|methods| methods.values().any(|m| m["kind"] == "compute"))
    }

    /// Refuses a compute method whose memory cap is below what the component starts with.
    fn starts_within_its_caps(&self) -> EyreResult<()> {
        let starts_with = initial_memory(&self.component)?;
        let methods = self.abi.as_ref().and_then(|abi| abi["methods"].as_object());
        for (name, method) in methods.into_iter().flatten() {
            let cap = method["compute"]["memoryMib"].as_u64();
            ensure!(
                cap.is_none_or(|mib| starts_with <= mib << 20),
                "`{name}`: its `memory_mib` is below the {starts_with} bytes the component \
                 starts with"
            );
        }
        Ok(())
    }
}

/// An app's components: the one replicas run and, when it declares compute methods, the one
/// job nodes run.
#[derive(Debug)]
pub struct BuiltApp {
    pub app: Built,
    pub compute: Option<Built>,
}

/// Builds the crate at `crate_dir` into `target_dir` and returns its app component.
pub fn build_component(crate_dir: &Path, target_dir: &Path) -> EyreResult<Built> {
    build(crate_dir, target_dir, Flavor::App)
}

/// Builds the compute component of the crate at `crate_dir`: the same crate under
/// `--cfg calimero_compute`, into `target_dir/compute`.
pub fn build_compute_component(crate_dir: &Path, target_dir: &Path) -> EyreResult<Built> {
    build(
        crate_dir,
        &target_dir.join(COMPUTE_TARGET_SUBDIR),
        Flavor::Compute,
    )
}

/// Builds the crate's app component and, when its ABI declares compute methods, its compute
/// component.
pub fn build_components(crate_dir: &Path, target_dir: &Path) -> EyreResult<BuiltApp> {
    let app = build_component(crate_dir, target_dir)?;
    let compute = app
        .has_compute_methods()
        .then(|| build_compute_component(crate_dir, target_dir))
        .transpose()?;
    Ok(BuiltApp { app, compute })
}

/// One build, holding the target dir's lock: builds into one target dir race on its
/// artifacts across threads and processes, so they take turns.
fn build(crate_dir: &Path, target_dir: &Path, flavor: Flavor) -> EyreResult<Built> {
    std::fs::create_dir_all(target_dir)?;
    let _lock = lock_exclusive(&target_dir.join(TARGET_LOCK))?;
    let wasm = build_wasm(crate_dir, target_dir, flavor)?;
    let built = Built::from_component(lift_abi(&at_build::apply(&std::fs::read(wasm)?)?)?)?;
    if matches!(flavor, Flavor::Compute) {
        built.starts_within_its_caps()?;
    }
    Ok(built)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn a_compute_method_capped_below_what_its_component_starts_with_is_refused() {
        let module = wat::parse_str("(component (core module (memory 33)))").unwrap();
        let capped = |mib: u64| Built {
            component: module.clone(),
            abi: Some(json!({"methods": {"tally": {"compute": {"memoryMib": mib}}}})),
            imports: Vec::new(),
        };
        capped(3).starts_within_its_caps().unwrap();
        let e = capped(2).starts_within_its_caps().unwrap_err();
        assert!(e.to_string().contains("`tally`"), "{e}");
    }
}
