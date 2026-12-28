# calimero-app-wit - the `calimero:app` WIT worlds

The contract between an app and the node. Everything an app component can ask of the host
is declared in one WIT file, and this crate tells the engine which of those interfaces a
component may import.

- **Crate**: `calimero-app-wit` (`publish = false`)
- **WIT**: `wit/calimero-app.wit` (package `calimero:app@1.2.0`); vendored WASI 0.2.12 in `wit/deps/`
- **Rust**: `src/lib.rs`, the version constants and the import allow-lists
- **Spec**: [What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run), [Kinds of run](https://calimero-network.github.io/core/protocol/execution/#kinds-of-run); the WIT is the authority, the docs explain it

## Where it sits

The SDK compiles an app against the WIT, and the engine links the host against the same
WIT, so the two only ever meet here.

```mermaid
flowchart LR
    subgraph wit["calimero-app-wit"]
        W["wit/calimero-app.wit<br/>world app, world compute"]
        L["src/lib.rs<br/>WORLD, COMPUTE_WORLD,<br/>allow-lists"]
    end
    SDK["calimero-sdk<br/>(the guest side)"] -- "MAX_RANDOM_BYTES_PER_CALL" --> L
    BUILD["calimero-app-build tests"] -- "check built components import only the lists" --> L
    ENG["calimero-app-engine-wasmtime<br/>(the host side)"] -- "bindgen! over wit/" --> W
    ENG -- "install-time import check" --> L
    HOST["calimero-app-host"] -- "names_compute_world" --> L
```

## The two worlds

A package ships an **app component** (world `app`), run by every node of the instance's
log, and may ship a **compute component** (world `compute`), run by one job node outside
the log. The compute world is a strict sandbox: its imports are everything it can touch.

```mermaid
flowchart TB
    subgraph app["world app · export handle(kind, method, args)"]
        direction LR
        A1["storage · rebuild<br/>context · events"]
        A2["files"]
        A3["xcall · action · runs"]
        A4["wasi:http<br/>(outbound HTTPS)"]
    end
    subgraph compute["world compute · export run(method, args)"]
        direction LR
        C1["types · files · job"]
    end
    G["guest WASI (both worlds)<br/>io · clocks · random · cli stdout/stderr/environment"]
    S["stubbed WASI (accepted, every call refused)<br/>cli stdin/exit/terminal-* · filesystem · sockets"]
    app --- G
    compute --- G
    app -. "a toolchain's libc imports these" .- S
    compute -. "a toolchain's libc imports these" .- S
```

| Interface | In `app` | In `compute` | What it is |
| --- | :-: | :-: | --- |
| `types` | ✓ (through `use`) | ✓ | Shared records: caller, audience, event, `app-error`, `blob-info`, `invocation-kind` |
| `storage` | ✓ | | The replicated state: `get`, `put`, `delete`, commutative `add`, `range`; `*-checked` writes answer a run limit as an error |
| `rebuild` | ✓ | | A migration's new key space; migrations are refused, so no run gets it |
| `context` | ✓ | | Who is calling and through what, the app, its org and teams, unique ids, `start-action` |
| `events` | ✓ | | Emit an event to an audience |
| `files` | ✓ | ✓ | Sealed files: create (optionally typed), open (compute runs only), info |
| `xcall` | ✓ | | Other apps: `send` (outbox), synchronous `call`/`view`, `batch` |
| `action` | ✓ | | Inside an action: its key, views and calls of the app, `usage` |
| `runs` | ✓ | | Start/cancel compute runs |
| `job` | | ✓ | What a compute run sees of itself: `run-id`, `inputs`, `progress` |
| `wasi:http/*` | ✓ | | Outbound HTTPS from calls, timers, deliveries and actions |

Which kind of run may call what (a view never writes, an action has no state) is the
host's rule, not the WIT's: see [Kinds of run](https://calimero-network.github.io/core/protocol/execution/#kinds-of-run).

### Why some functions live in `runs`

The compute world imports `files` whole, so anything a compute run must not do is declared in `runs`, which the compute world does not import.
A run cannot start runs: `start` and `cancel` are in `runs`.

## How the allow-lists are enforced

`src/lib.rs` exports three lists, spelled the way a component names its imports
(`calimero:app/storage@1.2.0`, `wasi:io/poll@0.2.12`):

| Function | Holds |
| --- | --- |
| `allowed_imports()` | The 24 interfaces the app world imports |
| `compute_allowed_imports()` | The 13 interfaces the compute world imports |
| `stubbed_imports()` | The 16 WASI interfaces a toolchain's libc imports: what Rust's std imports whatever the app does (`wasi:cli`'s stdin, exit and terminals, `wasi:filesystem`), and `wasi:sockets`, which code that can reach for the network and CPython import; in neither world |

```mermaid
flowchart TD
    I["a component import<br/>name@version"] --> Q{"in its world's list<br/>or stubbed_imports()?"}
    Q -- "yes, same version" --> OK["linked"]
    Q -- "yes, older patch of this or an earlier minor<br/>(1.2.z / 0.2.z, z ≤ current; 1.1.0; 1.0.z but rebuild)" --> OK
    Q -- "no (wasi:random/insecure, unknown,<br/>newer patch, other minor)" --> NO["refused at install<br/>400 BAD_BUNDLE"]
    OK --> R{"stubbed?"}
    R -- "no" --> H["served by the host"]
    R -- "yes" --> X["served by a stub<br/>that refuses every call"]
```

The engine (`import_allowed` in `crates/app-engine-wasmtime/src/lib.rs`) does the check;
this crate only supplies the lists. A component's ABI names its world, and
`names_compute_world` takes the compute world at the current patch or any older `1.0`
patch, so a compute component built before a patch bump still prepares on a job node; one of the earlier minor does not.

## How `src/lib.rs` is built

The versions are written once, in two macros (`app_version!`, `wasi_version!`); every name
is built from them, so a version bump touches one line:

```rust
const COMPUTE_ALLOWED_IMPORTS: &[&str] =
    with_guest_wasi![app!("types"), app!("files"), app!("job")];
// = ["calimero:app/types@1.2.0", …, "wasi:io/error@0.2.12", …]
```

`with_guest_wasi!` appends the WASI set both worlds share, so the two lists cannot drift
apart on it. They are `macro_rules!` rather than `const fn`s because `concat!` only joins
literals, and the lists must stay `&'static [&'static str]`.

## Version history

Each patch only adds; nothing existing changes.

| Version | Added |
| --- | --- |
| 1.0.0 | The worlds as core 1.0.0 ships them. The numbering started again at 1.0.0: a component built on any `0.y.z` world (core's release candidates) is refused at install and must be rebuilt with this release's SDK. From here a patch only adds, and an older patch of the same minor keeps linking |
| 1.0.1 | `search.query-any`: the records holding at least `min-match` of the text's words (removed in 1.2.0) |
| 1.0.2 | `jobs.submit` and `jobs.status`: a logged run submits a job a runner method drives, under the budget its caller stated ([Jobs](https://calimero-network.github.io/core/protocol/compute-actions/#jobs)) |
| 1.0.3 | `jobs.cancel`: a job's submitter cancels it from a logged write |
| 1.0.4 | `jobs.receipt`: the signed receipt of an ended job, as JSON; a view only ([Job receipts](https://calimero-network.github.io/core/protocol/compute-actions/#job-receipts)) |
| 1.0.5 | `jobs.release`: a job's submitter frees its ended job's held files and state; its receipt, status and reason stay 90 days |
| 1.0.6 | `jobs.reason`: why a job failed or was cancelled (a node code such as `EXPIRED`, or the runner's own reason), in a view only |
| 1.0.7 | `jobs.resume`: a new job from a failed or cancelled one, its done steps inherited, by its submitter or the app's owner |
| 1.0.8 | `files.join`: one new file of files the app holds, made without reading a byte; the parts are consumed |
| 1.1.0 | `rebuild.put`, `delete` and `add` answer `result<_, limit-exceeded>`, as `storage`'s `-checked` writes do; a declared hard cutover, but components built on 1.0.z still install and run; only an import of `rebuild@1.0.z` is refused |
| 1.1.1 | `events.emit-to-visitors`: an event only the public link visitors it names hear ([Events addressed to visitors](https://calimero-network.github.io/core/protocol/reads/#events-addressed-to-visitors)); refused until the cluster version brings `visitorEvents` |
| 1.2.0 | The `search` interface is gone: full-text search moved to Confidential Docs, and a component importing `calimero:app/search` at any version is refused at install; components built on 1.1.z or 1.0.z without it still install and run (1.0.z without `rebuild`); a declared hard cutover |

`context.linked`, `unit-of` and `grant-scope` are answered by the host's `Directory`
(`crates/app-host/src/types.rs`), which answers none by default.

## Changing the WIT

- **A patch bump is additive only.** Add interfaces or functions; never change an existing
  type or function, so a component built against an older patch still links. **Removing or changing a function is a minor bump** and a declared hard cutover; the engine still links the earlier minor's components, except those importing the changed interface.
- **Bump the version** in `package calimero:app@…;` and in `app_version!` (`src/lib.rs`).
  CI's `Compatibility` job fails a WIT change without it (`scripts/check-api-compat.py`).
- **A new interface** goes in its world's list in `src/lib.rs`; the `wit` tests fail until
  the list and the world agree.
- **Docs in the same change**: [What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run)
  and the version history above.
- `wit/deps/` is vendored WASI. No world imports `wit/deps/sockets`: `wasi:cli` and
  `wasi:http` reference it, and its interfaces are stubs (`allow_lists.rs` checks every one is).

## Tests

One test binary, `tests/wit/main.rs`, parses `wit/` with `wit-parser` and compares each
world with its list:

| Module | Pins |
| --- | --- |
| `common.rs` | Helpers: the parsed package (`Wit`), a world's qualified imports, its one export |
| `app_world.rs` | The app world's name, imports (= `allowed_imports()`), sole export `handle`, no `job` |
| `compute_world.rs` | The compute world's name, imports (= `compute_allowed_imports()`), sole export `run`, no state, xcall, `runs` or HTTP; `uploader` and `publish` live in `runs` |
| `allow_lists.rs` | Sixteen stubs, every `wasi:sockets` interface among them, none in either world |
| `world_name.rs` | `names_compute_world` on current, older and newer patches |

## Verify

```bash
cargo test -p calimero-app-wit
cargo clippy -p calimero-app-wit --all-targets -- -D warnings
```
