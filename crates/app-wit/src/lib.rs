//! The `calimero:app` WIT worlds and the allow-lists of what an app component may import.
//!
//! The WIT files in `crates/app-wit/wit/` are the contract between an app and the node; this
//! crate points at them and lists, for each world, the interfaces a component may import.
//! The engine refuses at install any import in neither its world's list nor [`stubbed_imports`].
//!
//! Spec: [App execution](https://calimero-network.github.io/core/protocol/execution/),
//! [The env API](https://calimero-network.github.io/core/build/host-functions/).
//! Crate guide: [`crates/app-wit/AGENTS.md`](https://github.com/calimero-network/core/blob/master/crates/app-wit/AGENTS.md).

/// The `calimero:app` package version, as in `package calimero:app@…;` of the WIT.
macro_rules! app_version {
    () => {
        "1.2.0"
    };
}

/// The WASI version the worlds import, the one wasmtime and componentize-js ship.
macro_rules! wasi_version {
    () => {
        "0.2.12"
    };
}

/// `app!("storage")` is `"calimero:app/storage@<app version>"`.
macro_rules! app {
    ($interface:literal) => {
        concat!("calimero:app/", $interface, "@", app_version!())
    };
}

/// `wasi!("io/poll")` is `"wasi:io/poll@<wasi version>"`.
macro_rules! wasi {
    ($interface:literal) => {
        concat!("wasi:", $interface, "@", wasi_version!())
    };
}

/// A list of the given interfaces followed by the WASI set both worlds import, which is what
/// a Rust guest's std needs: streams, clocks, randomness, stdout/stderr and the environment.
macro_rules! with_guest_wasi {
    ($($interface:expr),* $(,)?) => {
        &[
            $($interface,)*
            wasi!("io/error"),
            wasi!("io/poll"),
            wasi!("io/streams"),
            wasi!("clocks/wall-clock"),
            wasi!("clocks/monotonic-clock"),
            wasi!("random/random"),
            wasi!("random/insecure-seed"),
            wasi!("cli/stdout"),
            wasi!("cli/stderr"),
            wasi!("cli/environment"),
        ]
    };
}

/// Absolute path of the `wit/` directory holding the worlds and their vendored WASI deps.
pub const WIT_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/wit");

/// The `calimero:app` package version both worlds carry.
pub const VERSION: &str = app_version!();

/// The world every app component targets.
pub const WORLD: &str = app!("app");

/// The world of a component holding only an app's compute methods, run on job nodes.
pub const COMPUTE_WORLD: &str = app!("compute");

/// The last patch of the 1.0 minor; a 1.2 host still links its components, but not `rebuild`.
pub const LAST_1_0_PATCH: u32 = 8;

/// The last patch of the 1.1 minor; a 1.2 host still links its components.
pub const LAST_1_1_PATCH: u32 = 0;

/// Most bytes one `wasi:random` call returns; the host refuses more and the SDK asks in pieces.
pub const MAX_RANDOM_BYTES_PER_CALL: usize = 1024 * 1024;
/// Most distinct units one app reports through `action.usage`; the host refuses another.
pub const MAX_USAGE_UNITS: usize = 32;
/// Longest unit name `action.usage` takes.
pub const MAX_USAGE_UNIT_BYTES: usize = 128;
/// Input files one run may name.
pub const MAX_RUN_INPUTS: usize = 64;
/// Bytes of a compute run's arguments; they live in the run's record.
pub const MAX_COMPUTE_ARGS_BYTES: usize = 64 * 1024;

/// What a job's runner may put in one tick's command list, and what one job holds in all.
pub mod jobs {
    pub const MAX_TICK_STARTS: usize = 256; // steps one tick starts
    pub const MAX_TICK_DELIVERS: usize = 256; // files one tick delivers
    pub const MAX_TICK_LOOKUPS: usize = 4_096; // job files one tick's commands name, all told
    pub const MAX_START_INPUTS: usize = 10_000; // files one start's inputs name, selectors expanded
    pub const MAX_TICK_START_INPUTS: usize = 40_000; // inputs named and selector rows read, one tick's starts all told
    pub const MAX_TICK_STEP_OUTPUTS: usize = 512; // step outputs one tick's args name, all told
    pub const MAX_STEP_NAME_BYTES: usize = 128; // a step's name, and a failFast group's
    pub const MAX_DELIVER_NAME_BYTES: usize = 255; // a delivered file's name
    pub const MAX_FAIL_REASON_BYTES: usize = 128; // the runner's own fail reason
    pub const MAX_JOB_RUNS: u32 = 2_000; // ticks and steps one job starts: every one its receipt proves
    pub const MAX_JOB_DELIVERIES: usize = 4_096; // files one job delivers in all
    pub const MAX_JOB_KEPT_OUTPUTS: usize = 50_000; // output ids a job's step rows keep, all told
    pub const MAX_INHERITED_STEPS: usize = 256; // done steps a resumed job inherits
    pub const MAX_INHERITED_OUTPUTS: usize = 10_000; // outputs those steps keep, all told
}

const ALLOWED_IMPORTS: &[&str] = with_guest_wasi![
    app!("types"),
    app!("storage"),
    app!("context"),
    app!("events"),
    app!("crypto"),
    app!("bytes"),
    app!("files"),
    app!("xcall"),
    app!("action"),
    app!("runs"),
    app!("jobs"),
    app!("rebuild"),
    wasi!("http/types"),
    wasi!("http/outgoing-handler"),
];

const COMPUTE_ALLOWED_IMPORTS: &[&str] =
    with_guest_wasi![app!("types"), app!("files"), app!("job")];

const STUBBED_IMPORTS: &[&str] = &[
    wasi!("cli/stdin"),
    wasi!("cli/exit"),
    wasi!("cli/terminal-input"),
    wasi!("cli/terminal-output"),
    wasi!("cli/terminal-stdin"),
    wasi!("cli/terminal-stdout"),
    wasi!("cli/terminal-stderr"),
    wasi!("filesystem/types"),
    wasi!("filesystem/preopens"),
    wasi!("sockets/network"),
    wasi!("sockets/instance-network"),
    wasi!("sockets/tcp"),
    wasi!("sockets/tcp-create-socket"),
    wasi!("sockets/udp"),
    wasi!("sockets/udp-create-socket"),
    wasi!("sockets/ip-name-lookup"),
];

/// Interfaces the app world imports; the host implements all of them.
#[must_use]
pub fn allowed_imports() -> &'static [&'static str] {
    ALLOWED_IMPORTS
}

/// Interfaces the compute world imports; a compute component may import these and the stubs.
#[must_use]
pub fn compute_allowed_imports() -> &'static [&'static str] {
    COMPUTE_ALLOWED_IMPORTS
}

/// WASI interfaces a toolchain's libc imports that are no part of either world: accepted at
/// install and served by stubs that refuse every call. `wasi:cli` and `wasi:filesystem` are
/// imported by Rust's std whatever the app does; `wasi:sockets` by any code that can reach for
/// the network (a dependency's socket or name lookup) and by CPython's libc, and no socket is
/// ever opened.
#[must_use]
pub fn stubbed_imports() -> &'static [&'static str] {
    STUBBED_IMPORTS
}

/// Whether an ABI's `world` names the compute world at this crate's patch or an older one,
/// or at any patch of the 1.0 or 1.1 minor.
///
/// A patch only adds to the world, and the 1.1 and 1.2 minors changed only `rebuild` and
/// `search`, which the compute world lacks, so an older compute component still runs; a newer patch, a later minor, or a
/// release candidate's `0.y.z` world (`calimero:app/compute@0.7.0`) does not.
#[must_use]
pub fn names_compute_world(world: &str) -> bool {
    let triple = |version: &str| {
        let mut parts = version.splitn(3, '.').map(|p| p.parse::<u32>().ok());
        Some((parts.next()??, parts.next()??, parts.next()??))
    };
    let (name, current) = COMPUTE_WORLD
        .split_once('@')
        .expect("COMPUTE_WORLD has a version");
    let Some((major, minor, newest)) = triple(current) else {
        return false;
    };
    let Some((w_major, w_minor, w_patch)) = world
        .strip_prefix(name)
        .and_then(|v| v.strip_prefix('@'))
        .and_then(triple)
    else {
        return false;
    };
    (w_major, w_minor) == (major, minor) && w_patch <= newest
        || (w_major, w_minor) == (1, 0) && w_patch <= LAST_1_0_PATCH
        || (w_major, w_minor) == (1, 1) && w_patch == LAST_1_1_PATCH
}
