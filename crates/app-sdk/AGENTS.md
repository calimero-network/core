# calimero-app-sdk - the old name of calimero-sdk

A one-line crate, `pub use calimero_sdk::*;`. It keeps apps that still depend on
`calimero-app-sdk` building while they move to [`calimero-sdk`](../sdk/AGENTS.md).
Once no app depends on it, it is deleted.

## At a glance

| | |
| --- | --- |
| **Crate** | `calimero-app-sdk` (`publish = false`) |
| **Code** | `src/lib.rs`: one `pub use calimero_sdk::*;` and its crate docs |
| **Features** | `testing`: turns on `calimero-sdk/testing` (`TestApp`, `run_scenario`, ...) |
| **Depends on** | `calimero-sdk` only |
| **Used by** | apps that have not moved yet; in this repository only the test guest `crates/sdk/tests/guests/old-name` |
| **Spec** | [Build Calimero apps](https://calimero-network.github.io/core/build/) |

## How an app on the old name builds

Every path an app writes, and every path the `app` attributes generate, goes
through the name the app's `Cargo.toml` lists the SDK under. For an app on the
old name that is `calimero_app_sdk`, which this crate turns back into
`calimero_sdk`:

```mermaid
flowchart LR
    subgraph app["App (not moved yet)"]
        manifest["Cargo.toml<br/>calimero-app-sdk = ..."]
        code["use calimero_app_sdk::prelude::*;<br/>#[app::state] ..."]
    end

    subgraph macros["calimero-sdk-macros"]
        lookup["sdk::name()<br/>looks for calimero-sdk,<br/>then calimero-app-sdk"]
        expand["expands to<br/>::calimero_app_sdk::..."]
    end

    shim["calimero-app-sdk<br/>pub use calimero_sdk::*;"]
    sdk["calimero-sdk<br/>(every type, macro, feature)"]

    manifest -. read by .-> lookup
    code --> expand
    lookup --> expand
    expand --> shim
    code --> shim
    shim --> sdk
```

1. **Lookup.** `crates/sdk-macros/src/sdk.rs` reads the app's manifest with
   `proc-macro-crate`: `calimero-sdk` first, then `calimero-app-sdk`, honouring a
   renamed dependency (`sdk = { package = "calimero-sdk", .. }`).
2. **Expansion.** Generated code splices that name in (`::calimero_app_sdk::AppError`,
   `serde(with = "::calimero_app_sdk::json::u64_str")`), never a literal crate name.
3. **Re-export.** This crate's glob re-export makes each of those paths the
   `calimero-sdk` item of the same name, so an app on either name gets the same
   code.

## Where it is tested

This crate has no tests of its own: there is nothing in it to test apart from
the re-export, and that is tested from the SDK, by building and running a real
guest on the old name.

| Test | What it proves |
| --- | --- |
| `crates/sdk/tests/names.rs`, `an_app_on_the_old_name_builds_and_runs` | a guest that depends only on `calimero-app-sdk` and uses every attribute and derive builds and runs on the engine |
| `crates/sdk/tests/names.rs`, `an_upgrade_switches_the_code_and_keeps_the_state` | an app moving from the old name (`old-name` guest) to a renamed `calimero-sdk` (`renamed` guest) keeps its state |
| `crates/sdk/tests/names.rs`, `a_migration_scenario_writes_with_the_old_release_and_reads_with_the_new` | the same move, through a migration scenario |
| `crates/sdk-macros/src/sdk.rs`, `the_sdk_names_itself_by_its_new_name` | the lookup's fallback when neither name is listed |

```bash
cargo test -p calimero-sdk --test names
```

## Moving an app over

```toml
# Cargo.toml: before
calimero-app-sdk = { .. }
# after
calimero-sdk = { .. }
```

```rust
// before
use calimero_app_sdk::prelude::*;
// after
use calimero_sdk::prelude::*;
```

Nothing else changes: the items, features and generated code are the same.

## Rules

- **Add nothing here.** Every type, macro and feature lives in `calimero-sdk`.
  A feature of `calimero-sdk` that an app on the old name needs gets a one-line
  forward in `Cargo.toml`, as `testing` has.
- **Delete** once no app in this repository or calimero-network/apps depends on
  `calimero-app-sdk`. Together with the crate, remove:
  - `calimero-app-sdk` from the workspace `Cargo.toml`;
  - `"calimero-app-sdk"` from `PACKAGES` and `calimero_app_sdk` from `is_sdk` in
    `crates/sdk-macros/src/sdk.rs`;
  - the `old-name` guest and the tests on it in `crates/sdk/tests/names.rs`;
  - the `calimero-app-sdk` check in `is_component`
    (`crates/node/tests/harness/scenario.rs`);
  - the mentions in `crates/AGENTS.md`, `crates/sdk-macros/AGENTS.md`,
    `crates/app-build/AGENTS.md` and `docs/` (`git grep calimero-app-sdk`).
