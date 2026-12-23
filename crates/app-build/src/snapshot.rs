//! The snapshot half of [`crate::at_build`]: runs one core module on wasmtime with no host and
//! writes what it left in memory back into the module (wasmtime's Wizer).

use std::future::Future;
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use eyre::{bail, ensure, eyre, Result as EyreResult, WrapErr};
use wasmparser::ValType;
use wasmtime::{
    Config, Engine, Instance, Linker, Module, Store, StoreLimits, StoreLimitsBuilder, Val,
};
use wasmtime_wizer::{InstanceState, SnapshotVal, Wizer};

use crate::at_build::{exports, AT_BUILD};

/// An export the component model runs as every run starts, over what the build kept.
const INITIALIZE: &str = "_initialize";
/// What the function may use, five times a call's budget; bounds a loop that never ends.
const AT_BUILD_FUEL: u64 = 1_000_000_000;
/// The most memory the function may use: wasmtime maps an image of any density below this, and
/// copies a larger sparse one into every run, for fuel.
const MAX_SNAPSHOT_BYTES: usize = 16 * 1024 * 1024;

/// The module as its at-build function left it.
pub(crate) fn run_at_build(module: &[u8]) -> EyreResult<Vec<u8>> {
    ensure!(
        !exports(module, INITIALIZE)?,
        "`#[app::at_build]` needs a module that does not export `{INITIALIZE}`"
    );
    let mut wizer = Wizer::new();
    let _ = wizer.init_func(AT_BUILD);
    let (context, instrumented) = wizer.instrument(module).map_err(wasm_error)?;
    let mut ran = run(&instrumented).wrap_err("`#[app::at_build]` failed at build time")?;
    at_once(wizer.snapshot(&context, &mut ran))?.map_err(wasm_error)
}

/// The module after its at-build function ran.
fn run(module: &[u8]) -> EyreResult<Ran> {
    let mut config = Config::new();
    // One host's NaN bits would otherwise be kept in the module.
    let _ = config
        .cranelift_nan_canonicalization(true)
        .consume_fuel(true);
    let engine = Engine::new(&config).map_err(wasm_error)?;
    let module = Module::new(&engine, module).map_err(wasm_error)?;
    let mut linker = Linker::new(&engine);
    linker
        .define_unknown_imports_as_traps(&module)
        .map_err(wasm_error)?;
    let limits = StoreLimitsBuilder::new()
        .memory_size(MAX_SNAPSHOT_BYTES)
        .trap_on_grow_failure(true)
        .build();
    let mut store = Store::new(&engine, limits);
    store.limiter(|limits| limits);
    store.set_fuel(AT_BUILD_FUEL).map_err(wasm_error)?;
    let instance = linker
        .instantiate(&mut store, &module)
        .map_err(wasm_error)?;
    instance
        .get_typed_func::<(), ()>(&mut store, AT_BUILD)
        .and_then(|f| f.call(&mut store, ()))
        .map_err(wasm_error)?;
    Ok(Ran { store, instance })
}

struct Ran {
    store: Store<StoreLimits>,
    instance: Instance,
}

impl InstanceState for Ran {
    async fn global_get(&mut self, name: &str, _: ValType) -> SnapshotVal {
        let global = self.instance.get_global(&mut self.store, name);
        match global.map(|g| g.get(&mut self.store)) {
            Some(Val::I32(x)) => SnapshotVal::I32(x),
            Some(Val::I64(x)) => SnapshotVal::I64(x),
            Some(Val::F32(x)) => SnapshotVal::F32(x),
            Some(Val::F64(x)) => SnapshotVal::F64(x),
            Some(Val::V128(x)) => SnapshotVal::V128(x.as_u128()),
            // `Wizer::instrument` exports each mutable global and refuses reference types.
            _ => unreachable!("`{name}` is an instrumented number global"),
        }
    }

    async fn memory_contents(&mut self, name: &str, contents: impl FnOnce(&[u8]) + Send) {
        let memory = self.instance.get_memory(&mut self.store, name);
        // `Wizer::instrument` exports each memory it names.
        contents(memory.expect("an instrumented memory").data(&self.store));
    }
}

/// The answer of a future that never waits: [`Ran`] reads memory it already holds.
fn at_once<T>(future: impl Future<Output = T>) -> EyreResult<T> {
    match pin!(future).poll(&mut Context::from_waker(Waker::noop())) {
        Poll::Ready(answer) => Ok(answer),
        Poll::Pending => bail!("the snapshot waited"),
    }
}

fn wasm_error(e: wasmtime::Error) -> eyre::Report {
    eyre!("{e:?}")
}

#[cfg(test)]
mod tests {
    use sha2::{Digest as _, Sha256};

    use super::*;

    /// A module whose at-build function is `body`, over a page of memory, a global and an import.
    fn module(body: &str) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(module
                (import "wasi:clocks/monotonic-clock@0.2.12" "now" (func $now (result i64)))
                (memory (export "memory") 1)
                (global $g (mut i32) (i32.const 0))
                (func (export "get") (result i32)
                    (i32.add (global.get $g) (i32.load (i32.const 8))))
                (func (export "calimero:at-build") {body}))"#
        ))
        .unwrap()
    }

    /// What `get` answers in a fresh instance.
    fn get(module: &[u8]) -> i32 {
        let engine = Engine::default();
        let module = Module::new(&engine, module).unwrap();
        let mut linker = Linker::new(&engine);
        linker.define_unknown_imports_as_traps(&module).unwrap();
        let mut store = Store::new(&engine, ());
        let run = linker.instantiate(&mut store, &module).unwrap();
        let get = run.get_typed_func::<(), i32>(&mut store, "get").unwrap();
        get.call(&mut store, ()).unwrap()
    }

    #[test]
    fn memory_and_globals_are_kept() {
        let module =
            module("(global.set $g (i32.const 40)) (i32.store (i32.const 8) (i32.const 2))");
        assert_eq!(get(&module), 0);
        let built = run_at_build(&module).unwrap();
        assert_eq!(get(&built), 42);
        assert!(!exports(&built, AT_BUILD).unwrap());
    }

    #[test]
    fn every_host_builds_the_same_bytes() {
        // A NaN with bits of its own, which a host may keep or drop.
        let built = run_at_build(&module(
            "(f64.store (i32.const 8)
                (f64.add (f64.const nan:0x8000000000123) (f64.convert_i32_s (global.get $g))))",
        ))
        .unwrap();
        assert_eq!(
            hex(&Sha256::digest(built)),
            "8c4226783d7bde8d40b3233067e56090ca5dc60e74bf5c7c998fc433c962d51f"
        );
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    #[test]
    fn a_module_that_starts_with_code_of_its_own_is_refused() {
        let module = wat::parse_str(
            r#"(module (func (export "_initialize")) (func (export "calimero:at-build")))"#,
        );
        let e = run_at_build(&module.unwrap()).unwrap_err();
        assert!(format!("{e:?}").contains("_initialize"), "{e:?}");
    }

    #[test]
    fn a_call_out_of_the_module_fails_the_build() {
        let e = run_at_build(&module("(drop (call $now))")).unwrap_err();
        assert!(format!("{e:?}").contains("monotonic-clock"), "{e:?}");
    }

    #[test]
    fn a_function_that_never_ends_fails_the_build() {
        let e = run_at_build(&module("(loop (br 0))")).unwrap_err();
        assert!(format!("{e:?}").contains("fuel"), "{e:?}");
    }

    #[test]
    fn growing_past_what_a_run_maps_fails_the_build() {
        let pages = MAX_SNAPSHOT_BYTES / 65_536;
        let grow = |n: usize| module(&format!("(drop (memory.grow (i32.const {n})))"));
        let _built = run_at_build(&grow(pages - 1)).unwrap();
        let e = run_at_build(&grow(pages)).unwrap_err();
        assert!(format!("{e:?}").contains("growing memory"), "{e:?}");
    }
}
