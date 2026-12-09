# calimero-build-utils - Version stamping for build scripts

Every crate's own `Cargo.toml` says `version = "0.0.0"`: the real release lives in one place, `[workspace.metadata.workspaces].version` in the root `Cargo.toml` ([RELEASING.md](../../RELEASING.md)). This crate is what a `build.rs` calls so a binary still knows which release it is, and which git commit it was built from.

- **Crate**: `calimero-build-utils` (`publish = false`, a build-dependency only)
- **Entry**: `src/lib.rs`
- **Dependency**: `toml`; `tempfile` for tests
- **Spec**: [What has a version](https://calimero-network.github.io/core/operate/compatibility/#what-has-a-version)

## What it does

A build script calls one function. The function prints `cargo:` lines on stdout; Cargo turns `rustc-env` lines into compile-time variables the crate reads with `env!`.

```mermaid
flowchart LR
    subgraph build["build.rs (runs before the crate compiles)"]
        rel["emit_release_version()"]
        info["emit_build_info()"]
    end
    info --> rel
    rel -->|"walks up to the root Cargo.toml"| ws["workspace.rs<br/>release_version()"]
    info -->|"git describe, status, rev-parse"| git["git.rs<br/>GitInfo::of_or_unknown()"]
    git --> cmd["command.rs<br/>run()"]
    ws --> out["cargo:rustc-env=…<br/>cargo:rerun-if-changed=…"]
    git --> out
    out --> code["env!(&quot;CALIMERO_RELEASE_VERSION&quot;)<br/>in the crate's source"]
```

| Function | Sets | Called by |
| --- | --- | --- |
| `emit_release_version()` | `CALIMERO_RELEASE_VERSION`, `CALIMERO_BUILD_VERSION` | `crates/node/build.rs` (the release is checked against a bundle's `minRuntimeVersion` in `crates/node/src/packages.rs`; `merod --version` prints the build version), `crates/control-plane/build.rs` |
| `emit_build_info()` | those two, `CALIMERO_BUILD_DESCRIBE`, `CALIMERO_BUILD_COMMIT` | `crates/meroctl/build.rs` (`meroctl --version`, `crates/meroctl/src/main.rs`) |

Those two functions are the whole public API; everything else is `pub(crate)`.

Example values:

```text
CALIMERO_RELEASE_VERSION=1.0.0-rc.40
CALIMERO_BUILD_VERSION=1.0.0+rc.40      # what --version prints: the cut as SemVer build metadata
CALIMERO_BUILD_DESCRIBE=1.0.0-rc.40-12-gabc1234-modified   # 12 commits past the tag, uncommitted changes
CALIMERO_BUILD_COMMIT=abc1234
```

## How each value is found

### Release version (`src/workspace.rs`)

```text
crates/meroctl/Cargo.toml        version.workspace = true → "0.0.0"   skip: no metadata
crates/                          no Cargo.toml                         skip
Cargo.toml                       [workspace.metadata.workspaces]
                                 version = "1.0.0-rc.40"               ← found, stop
```

Starting at `CARGO_MANIFEST_DIR`, it checks that directory and then each parent, and takes the first `Cargo.toml` with a non-empty `[workspace.metadata.workspaces].version`. It prints `cargo:rerun-if-changed` for that file, so a release bump rebuilds the crate.

### The cut's name and the build version (`src/release.rs`)

A release build names its cut in the environment: `CALIMERO_RELEASE=1.0.0-rc.45` (`release.yml`). It replaces the workspace version, which only has to share its `MAJOR.MINOR.PATCH`; anything else fails the build, so no binary is stamped with a release it is not. The script prints `cargo:rerun-if-env-changed=CALIMERO_RELEASE`.

`CALIMERO_RELEASE_VERSION` keeps the release as it is (`1.0.0-rc.45`), for everything that orders versions. `CALIMERO_BUILD_VERSION` is what `--version` prints: the pre-release moved to SemVer build metadata (`1.0.0+rc.45`), so the same binary, promoted to the plain tag `1.0.0`, still names its cut. A final (`1.0.0`) prints as it is.

A build from a published crate tarball has no workspace above it. Then the version falls back to `CARGO_PKG_VERSION` and the build prints a `cargo:warning`.

### Git source (`src/git.rs`)

```mermaid
sequenceDiagram
    participant B as GitInfo::of(dir)
    participant G as git (read-only)
    participant C as Cargo
    B->>G: rev-parse --git-dir
    B->>C: rerun-if-changed: HEAD, logs/HEAD, index
    B->>G: describe --always --tags --match [0-9]*
    B->>G: --no-optional-locks status --porcelain --untracked-files=no
    Note over B: any output → append "-modified"
    B->>G: rev-parse --short HEAD
    B-->>C: describe + commit
```

Outside a git checkout (a source tarball), `GitInfo::of_or_unknown` gives `unknown` for both and prints a `cargo:warning` instead of failing the build.

## Gotchas

- **Never write a watched file.** The script watches `.git/index`. If it rewrote the index, Cargo would rerun the script on its next command and recompile that crate and every crate that depends on it. `git describe --dirty` does rewrite the index when its stat data is stale (a fresh checkout, or files re-dated by a CI cache restore). So dirtiness comes from a read-only `status --no-optional-locks`. `leaves_the_watched_index_unwritten` in `src/git/tests.rs` guards this and fails if `--dirty` comes back.
- **`--git-dir` can be relative.** It prints `.git` when run at the repository root. It is joined onto the crate directory before the watched paths are printed (`Path::join` keeps an absolute path as it is). Getting this wrong makes Cargo reuse a stale build across commits.
- **Two different versions.** `[workspace.metadata.workspaces].version` is the release. `[workspace.package].version` stays `0.0.0` and is managed by `cargo-workspaces`. A wrong version string usually means something read the second one.
- **Untracked files don't count.** `-modified` means a tracked file differs from `HEAD`. A new file you haven't added doesn't change it.
- **Output is trimmed.** `command::run` trims stdout, so `GitInfo` fields carry no trailing newline and callers print them as they are.

## Layout

| Path | What's there |
| --- | --- |
| `src/lib.rs` | Crate docs and the public API: `emit_release_version`, `emit_build_info` |
| `src/workspace.rs` | `release_version`: walk up to the manifest and parse the version |
| `src/release.rs` | `resolve` (the cut named in `CALIMERO_RELEASE`, or the workspace version), `build_version` (`1.0.0-rc.45` → `1.0.0+rc.45`) |
| `src/git.rs` | `GitInfo`: `describe` and `commit`, the watched files, the `unknown` fallback |
| `src/command.rs` | `run`: spawn a program, return trimmed stdout, or an error naming the command and its stderr |
| `src/*/tests.rs` | Unit tests for the module of the same name; `src/git/tests.rs` builds throwaway repositories with its `Repo` helper |

## Commands

```bash
cargo test -p calimero-build-utils
```

```bash
cargo clippy -p calimero-build-utils --all-targets -- -D warnings
```

To see what a build script emitted, read its output file after a build:

```bash
cat target/debug/build/meroctl-*/output
```

Part of [crates/](../AGENTS.md).
