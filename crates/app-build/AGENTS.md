# calimero-app-build - Rust guest to `calimero:app` component

Turns an app's Rust crate into the WASM components a node runs, and holds the ABI tooling
`meroctl app` runs over them: typed clients, ABI diffs and the apps an app `uses`.

## Package Identity

- **Crate**: `calimero-app-build`, a library (`publish = false`); `meroctl`, which ships with each release, is its command line.
- **Used by**: `meroctl app build`, `app codegen`, `app abi diff`, `app uses` and `app pack DIR` (`crates/meroctl/src/make.rs`); every test that builds a guest (`build_in_repo_cache`); an app's `build.rs` (`uses::build`, in `apps/planner` and `apps/booking`).
- **Entry**: `src/lib.rs`
- **Docs**: [Packaging & signing](https://calimero-network.github.io/core/build/packaging-signing/)

## Map

```text
src/
├── lib.rs          the public surface: re-exports, nothing else
├── component.rs    build_component(s): one build per component, Built / BuiltApp
├── cargo.rs        the `cargo build` command, compute rustflags, picking the crate's .wasm
├── at_build.rs     run the app's `#[app::at_build]` function, keep the memory it left
├── snapshot.rs     its half that needs wasmtime (feature `at-build`)
├── wasm.rs         section surgery: lift calimero:abi to the top level; abi_of, imports_of, with_abi
├── cache.rs        content-addressed component cache shared by processes; cache_key
├── commons.rs      file lock, TOML reading, the "cargo not found" error
├── codegen.rs      Codegen: OpenAPI and a typed TS/Python/Swift/Kotlin client from an ABI
├── abi_tools.rs    argument parsing for `meroctl app codegen` and `meroctl app abi diff`
└── uses.rs         [package.metadata.calimero.uses] ⇄ calimero.lock ⇄ calimero/abi/*.json
tests/
├── common/mod.rs   shared helpers: repo and guest paths, the shared target dir, import checks
├── build.rs        guests into components: imports, ABI, compute component, which .wasm
├── cache.rs        what the key hashes; what a cache entry keeps
├── concurrent_build.rs   4 threads, one target dir
├── concurrent_cache.rs   6 processes, a cold cache, one `cargo build`
├── uses.rs         declarations, lock, vendored ABI, generated module
└── guests/         echo, and chain/{top,dep,no-wasm}: standalone crates (own [workspace])
src/cargo/tests.rs  unit tests of private helpers (target dir, missing cargo)
examples/
├── build-test-apps.rs   CI: fills the repository cache with every guest the tests build
└── codegen.rs           `meroctl app codegen` without meroctl, for the SDKs' vendored clients
```

## Building a component

```text
build_components(crate_dir, target_dir)
│
├─ build_component ────────────────── lock <target>/.calimero-app-build.lock
│    cargo build --release --target wasm32-wasip2 --message-format json
│    pick the .wasm whose manifest_path is this crate (a cdylib dependency emits one too)
│    at_build::apply: run `#[app::at_build]`, if the app has one, and keep its memory
│    lift_abi: move calimero:abi from the nested core module to the top level
│    └─▶ Built { component, abi, imports }
│
└─ ABI has a method of kind "compute"?
     yes ─▶ build_compute_component ── same crate, CARGO_ENCODED_RUSTFLAGS + --cfg calimero_compute,
            into <target>/compute (so neither build invalidates the other's artifacts)
     └─▶ BuiltApp { app, compute: Option<Built> }
```

- **The ABI lift** (`src/wasm.rs`): rustc puts the app's `calimero:abi` custom section inside the nested core module; readers (`abi_of`, the node, `meroctl`) look only at the component's top level. The lift is raw byte surgery on section boundaries:

  ```text
  cargo's component                  after lift_abi
  ┌──────────────────────────┐       ┌──────────────────────────┐
  │ module ┌───────────────┐ │       │ module ┌───────────────┐ │
  │        │ code, data, … │ │  ──▶  │        │ code, data, … │ │
  │        │ calimero:abi  │ │       │        └───────────────┘ │
  │        └───────────────┘ │       │ imports, exports, …      │
  │ imports, exports, …      │       │ calimero:abi             │
  └──────────────────────────┘       └──────────────────────────┘
  ```

- **The at-build step** (`src/at_build.rs`, `src/snapshot.rs`): a module that exports `calimero:at-build` is run alone on wasmtime with every import a trap and at most 16 MiB of memory, and its memory and globals become the module's initial ones (wasmtime's Wizer). The export runs the constructors first through wit-bindgen's `run_ctors_once`, whose flag is kept, so no run repeats them; a module that exports `_initialize` is refused, as every run would. A compute component that starts with more memory than one of its methods' `memoryMib` is refused too. wasmtime comes with the feature `at-build`, which `meroctl` and the engine's tests turn on; without it a component that has the export is an error, never a slower app. Every app's `build.rs` compiles this crate for `uses`, so the feature is off by default.
- **Locking**: a build holds an exclusive `File::lock` on its target dir, so threads and processes sharing one (nextest runs each test in its own process) take turns rather than race on artifacts.
- **A relative `--target-dir`** is made absolute before cargo runs inside the crate; otherwise it would land at `<crate>/<crate>/target`.
- **No Rust installed**: `cargo` or `rustc` missing names the tool and `rustup target add wasm32-wasip2`, not the OS's "No such file or directory".
- `meroctl app build [<crate>] [--out <file>] [--compute-out <file>] [--target-dir <dir>]` writes both components: the crate defaults to `.`, `--out` to `<crate>/app.component.wasm`, the compute one to `compute.component.wasm` beside `--out`.

## The component cache

`build_components_cached(crate_dir, also_hash, cache_dir)` is `build_components` behind a content-addressed cache that many processes share; `build_component_cached` returns its app component alone.

```text
<cache_dir>/
├── <crate>-<key>.wasm            the app component
├── <crate>-<key>.compute.wasm    the compute component; written first, so an app file that
│                                 exists says whether there is a compute one
└── target/
    ├── <crate>.build.lock        held while <crate> builds on a miss
    └── shared/                   one cargo target dir for every crate: shared dependencies
                                  (the SDK, wit-bindgen, serde) compile once
```

```text
key = cache_key(crate)  ──▶ files there? ──yes──▶ read them (no lock, no cargo)
                                │ no
                                ▼
                 lock target/<crate>.build.lock
                 recompute the key, look again ──hit──▶ another process built it: read it
                                │ miss
                                ▼
                 build_components into target/shared
                 write <file>.<pid>.tmp, rename into place (a reader never sees half a file)
```

`cache_key` is the first 16 hex digits of a SHA-256 over every file under the crate and each `also_hash` root (relative path, length, bytes; `target/` skipped, a file that vanishes mid-walk skipped), the nearest `rust-toolchain(.toml)`, `rustc -V` run in the crate, this crate's version, `POST_PROCESSING_VERSION` and the source of the `BUILD_SOURCES` modules. Moving a tree does not change its key; one byte in it does.

`build_in_repo_cache(crate_dir)` is that cache at the repository's `target/app-components` (under `CARGO_TARGET_DIR` when set), hashing the SDK, its macros and the WIT; `build_in_repo_cache_with` adds a guest's other path dependencies. It answers a `BuiltApp`, read back with `Built::from_component`; `build_bytes_in_repo_cache` answers the same entry as a `CachedApp`, without reading the ABI, and takes a path relative to the repository root. Every test that builds a guest goes through one of them (the node's, the engine's, the SDK's, meroctl's), so a guest compiles once per tree; CI fills it first with `cargo run -p calimero-app-build --example build-test-apps` and keeps it in its test-app cache. A new guest that a test builds belongs in that example's lists.

## Codegen and ABI diff

```text
abi.json │ app.wasm │ app.mpk │ manifest.json
        └─ calimero_app_abi::load ─┐
                                   ├─▶ Codegen::run ─▶ openapi.json + client.ts | client.py | <Name>Client.swift | <Name>Client.kt
                                   └─▶ abi_diff     ─▶ report (text or --json); Breaking ⇒ meroctl exits 1
```

- `meroctl app codegen --abi <file> --lang ts|python|swift|kotlin|openapi [-o <dir>] [--name <n>] [--service <s>] [--package <p>] [--kotlin-serialization-plugin] [--no-openapi]`; in process, `codegen::Codegen::new(abi, lang, out)` then `run()`, which returns the paths written.
- **The client's name**: `--name`, else the service, else the bundle's package (`com.example.kv-store` → `kv-store`), else the file's stem. A stem that names no app (`abi`, `app`, `component`, `compute`, `manifest`) falls back to the `[package] name` of the nearest `Cargo.toml` above the file; with none, the run asks for `--name`.
- **A multi-service bundle** gets a directory per service, and a Kotlin package per service (`<package>.<service>`).
- `meroctl app abi diff <old> <new> [--json] [--service <s>]` prints what changed and exits 1 on a breaking change; `meroctl app abi show <file>` prints one ABI.
- `src/abi_tools.rs` is the argument parsing only; the work is `calimero-app-abi`'s. Tests: `crates/meroctl/tests/app_abi_tools.rs`.

## `uses`: the apps an app calls

```text
Cargo.toml                         calimero.lock                  calimero/abi/<name>.json
[package.metadata.calimero.uses]   [[uses]] name, package,        the pinned release's ABI,
  <name> = { package, range,         version, range, mode,          pretty JSON
             mode, methods }         abi = "sha256:<file hash>"
        │ declared()                       │ read_lock()                   │
        └──────────────────────────────────┴──────────── check() ─────────┘
                                                             │ Vec<Reference>
                                                             ▼
                                         module() ─▶ calimero_app_abi::codegen::rust::uses_module
                                                             │
                     an app's build.rs: uses::build() ─▶ $OUT_DIR/uses.rs ─▶ app::uses!()
```

- `vendor(dir, name, version, abi)` writes the ABI file and the reference's lock entry; `meroctl app uses update` calls it after checking `version` is inside the declared range (`crates/meroctl/src/make/uses.rs`).
- `check` refuses a reference declared but not locked, a lock entry not declared, a package, range or mode that differs, a vendored ABI whose hash is not the lock's, and a listed method the ABI lacks. Semver (is the version in the range?) is `meroctl`'s; this crate has none.
- `mode` is `create` (made with each instance) or `attach` (the owner links one); a reference's name follows `calimero_bundle::is_use_name`, the rule the node enforces at install.
- `build()` panics with the error, a build script's way to fail; it reruns on `Cargo.toml`, the lock and `calimero/abi`. It lives here rather than in `calimero-sdk-macros` because the example apps already depend on this crate, and a `build.rs` reruns on the files it reads where a proc macro would not.

## Rules

- Section lifting is raw byte surgery on section boundaries (no re-encode of contents); keep it that way.
- A change to how a component's bytes come out without a change to a `BUILD_SOURCES` module (another `wasmtime-wizer` or `wasmtime` release is one: `every_host_builds_the_same_bytes` may fail) raises `POST_PROCESSING_VERSION`, or caches keep stale components.
- A new module that decides a component's bytes joins `BUILD_SOURCES` in `src/cache.rs`.
- Table `partition` refusal is not here; it is a compile error in the `#[table]` derive.
- The guests under `tests/guests` are standalone crates (own `[workspace]`), not members of the core workspace.
- A dependency change here rewrites every app's `Cargo.lock` that reaches this crate: run `cargo update --workspace --manifest-path apps/<app>/Cargo.toml` for each (see `apps/AGENTS.md`).

## Verify

```bash
cargo test -p calimero-app-build
cargo test -p meroctl --test app_abi_tools
cargo clippy -p calimero-app-build --all-targets -- -D warnings
```

The build tests run a real `cargo build` of each guest into `target/tmp/app-build-tests`; the first run compiles the SDK and takes minutes.

Docs teach `meroctl app build|codegen|abi`; an app's CI that only runs `codegen` downloads the release's prebuilt `meroctl_<target>.tar.gz` (Linux x86_64/aarch64 and macOS aarch64, in `SHA256SUMS`). Core's own scripts and CI jobs call `meroctl app build` (from `target/release`, or `cargo install --locked --path crates/meroctl`).
