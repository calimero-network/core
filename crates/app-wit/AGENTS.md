# calimero-app-wit - the `calimero:app` WIT worlds

The contract between an app and the node. Everything an app component can ask of the host
is declared in one WIT file, and this crate tells the engine which of those interfaces a
component may import.

- **Crate**: `calimero-app-wit` (`publish = false`)
- **WIT**: `wit/calimero-app.wit` (package `calimero:app@0.10.0`); vendored WASI 0.2.12 in `wit/deps/`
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
        A2["files · search"]
        A3["xcall · action · runs"]
        A4["wasi:http<br/>(outbound HTTPS)"]
    end
    subgraph compute["world compute · export run(method, args)"]
        direction LR
        C1["types · files · job"]
    end
    G["guest WASI (both worlds)<br/>io · clocks · random · cli stdout/stderr/environment"]
    S["stubbed WASI (accepted, every call refused)<br/>cli stdin/exit/terminal-* · filesystem"]
    app --- G
    compute --- G
    app -. "Rust std imports these" .- S
    compute -. "Rust std imports these" .- S
```

| Interface | In `app` | In `compute` | What it is |
| --- | :-: | :-: | --- |
| `types` | ✓ (through `use`) | ✓ | Shared records: caller, audience, event, `app-error`, `blob-info`, `invocation-kind` |
| `storage` | ✓ | | The replicated state: `get`, `put`, `delete`, commutative `add`, `range`; `*-checked` writes answer a run limit as an error |
| `rebuild` | ✓ | | A migration's new key space; migrations are refused, so no run gets it |
| `context` | ✓ | | Who is calling and through what, the app, its org and teams, unique ids, `start-action` |
| `events` | ✓ | | Emit an event to an audience |
| `files` | ✓ | ✓ | Sealed files: create (optionally typed), open (compute runs only), info |
| `search` | ✓ | | Full-text queries over the app's own indexes, views only |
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
(`calimero:app/storage@0.10.0`, `wasi:io/poll@0.2.12`):

| Function | Holds |
| --- | --- |
| `allowed_imports()` | The 24 interfaces the app world imports |
| `compute_allowed_imports()` | The 13 interfaces the compute world imports |
| `stubbed_imports()` | The 9 WASI interfaces Rust's std imports whatever the app does; in neither world |

```mermaid
flowchart TD
    I["a component import<br/>name@version"] --> Q{"in its world's list<br/>or stubbed_imports()?"}
    Q -- "yes, same version" --> OK["linked"]
    Q -- "yes, older patch<br/>(0.10.z / 0.2.z, z ≤ current)" --> OK
    Q -- "no (wasi:sockets, unknown,<br/>newer patch, other minor)" --> NO["refused at install<br/>400 BAD_BUNDLE"]
    OK --> R{"stubbed?"}
    R -- "no" --> H["served by the host"]
    R -- "yes" --> X["served by a stub<br/>that refuses every call"]
```

The engine (`import_allowed` in `crates/app-engine-wasmtime/src/lib.rs`) does the check;
this crate only supplies the lists. A component's ABI names its world, and
`names_compute_world` takes the compute world at the current patch or any older `0.10`
patch, so a compute component built before a patch bump still prepares on a job node; one of the earlier minor does not.

## How `src/lib.rs` is built

The versions are written once, in two macros (`app_version!`, `wasi_version!`); every name
is built from them, so a version bump touches one line:

```rust
const COMPUTE_ALLOWED_IMPORTS: &[&str] =
    with_guest_wasi![app!("types"), app!("files"), app!("job")];
// = ["calimero:app/types@0.10.0", …, "wasi:io/error@0.2.12", …]
```

`with_guest_wasi!` appends the WASI set both worlds share, so the two lists cannot drift
apart on it. They are `macro_rules!` rather than `const fn`s because `concat!` only joins
literals, and the lists must stay `&'static [&'static str]`.

## Version history

Each patch only adds; nothing existing changes.

| Patch | Added |
| --- | --- |
| 0.5.0 | The worlds, with `search` and synchronous `xcall.call` / `xcall.view` |
| 0.5.1 | `files`, `runs` and `job` (the compute world) |
| 0.5.2 | `context.via`: the app a call came through when it called as the person it serves ([As the person](https://calimero-network.github.io/core/protocol/xcall/#as-the-person)) |
| 0.5.3 | `context.linked`: the app linked under a name of the release's `uses` |
| 0.5.4 | `xcall.batch`: several synchronous calls and views, run at once, answered in order; the SDK sends every synchronous xcall through it ([Synchronous calls and views](https://calimero-network.github.io/core/protocol/xcall/#synchronous-calls-and-views)) |
| 0.5.5 | `context.unit-of`: the app whose unit this one is a member of |
| 0.5.6 | `context.visitor` (who a public link let in; `caller` stays `public`) and `context.grant-scope` (the JSON scope of the caller's grant) |
| 0.5.7 | `storage.put-checked`, `delete-checked`, `add-checked`: a write past `MAX_WRITES` or `MAX_RUN_BYTES` answers `limit-exceeded` instead of trapping |
| 0.5.8 | `runs.grant-export` |
| 0.5.9 | `files.create-typed`, `runs.request-public`, `runs.make-private` |
| 0.5.10 | `crypto.sign` and `crypto.verify`: an HMAC-SHA256 tag under a key derived from the cluster key and the app's id, so every node of the cluster checks a tag and no other cluster or app can make one; every run but a migration, never a compute run |
| 0.5.11 | `bytes.body`: the ref of the byte body the call being run carried, none in every other run; not in the compute world |
| 0.5.12 | `bytes.open` (`files.open` in a call, a view or a timer: a read of at most 1 MiB, at most 64 MiB a run, while the node's file provider says the app's bytes egress is declared and on, else the soft error `EGRESS_OFF`) and `bytes.answer-stream` (a view answers with byte ranges of files the app holds, for the node to send) |
| 0.5.13 | `action.usage`: an action adds to its app's counter of a unit it names (`MAX_USAGE_UNITS`, `MAX_USAGE_UNIT_BYTES` in `src/lib.rs`, which the host and SDK read) |
| 0.6.0 | A minor bump: `runs.request-public` and `runs.make-private` removed, as public views replaced public files ([Public views](https://calimero-network.github.io/core/protocol/blobs/#public-views)); the `0.5.z` worlds are refused at install and a component must be rebuilt with this release's SDK |
| 0.6.1 | `xcall.send-with-bytes` and `bytes.received`: an app sends byte refs it holds with an xcall, which the target receives as its own ([Bytes in xcalls](https://calimero-network.github.io/core/protocol/xcall/#bytes-in-xcalls)) |
| 0.7.0 | A minor bump: the `blobs` interface (`info`, `grant`) and `runs.uploader`, `runs.publish`, `runs.grant-export` removed, with plain blobs, blob and export grants and published compute outputs; the `0.6.z` worlds are refused at install and a component must be rebuilt with this release's SDK |
| 0.7.1 | `rungroups.create`: a logged run opens a run group under the budget its caller stated ([Run groups](https://calimero-network.github.io/core/protocol/compute-actions/#run-groups)) |
| 0.7.2 | `runs.start-in`: a run in a run group, named by its label and index, granted from the group's budget ([Run groups](https://calimero-network.github.io/core/protocol/compute-actions/#run-groups)) |
| 0.8.0 | A minor bump: a group run names its inputs by position (`group-start.inputs` is `list<input>`) and `rungroups.policy` declares `inputs`, byte refs its creator may name; the `0.7.z` worlds are refused at install |
| 0.9.0 | A minor bump: a group run's `group-start` carries `splices`, results of earlier runs and its own input ids the node puts at JSON pointers of its args; the `0.8.z` worlds are refused at install |
| 0.10.0 | A minor bump: `rungroups.policy` names `final-labels`, whose outputs leave the app while every other output is held, and `rungroups.close-label` closes one; the `0.9.z` worlds are refused at install |

`context.linked`, `unit-of` and `grant-scope` are answered by the host's `Directory`
(`crates/app-host/src/types.rs`), which answers none by default.

## Changing the WIT

- **A patch bump is additive only.** Add interfaces or functions; never change an existing
  type or function, so a component built against an older 0.10.z still links. **Removing or changing a function is a minor bump** and a hard cutover: components of the earlier minor are refused.
- **Bump the version** in `package calimero:app@…;` and in `app_version!` (`src/lib.rs`).
  CI's `Compatibility` job fails a WIT change without it (`scripts/check-api-compat.py`).
- **A new interface** goes in its world's list in `src/lib.rs`; the `wit` tests fail until
  the list and the world agree.
- **Docs in the same change**: [What the host offers a cloud run](https://calimero-network.github.io/core/protocol/execution/#what-the-host-offers-a-cloud-run)
  and the version history above.
- `wit/deps/` is vendored WASI. `wit/deps/sockets` exists only because `wasi:cli` and
  `wasi:http` reference it; no world imports it.

## Tests

One test binary, `tests/wit/main.rs`, parses `wit/` with `wit-parser` and compares each
world with its list:

| Module | Pins |
| --- | --- |
| `common.rs` | Helpers: the parsed package (`Wit`), a world's qualified imports, its one export |
| `app_world.rs` | The app world's name, imports (= `allowed_imports()`), sole export `handle`, no `job` |
| `compute_world.rs` | The compute world's name, imports (= `compute_allowed_imports()`), sole export `run`, no state, xcall, `runs` or HTTP; `uploader` and `publish` live in `runs` |
| `allow_lists.rs` | Nine stubs, none `wasi:sockets`, none in either world |
| `world_name.rs` | `names_compute_world` on current, older and newer patches |

## Verify

```bash
cargo test -p calimero-app-wit
cargo clippy -p calimero-app-wit --all-targets -- -D warnings
```
