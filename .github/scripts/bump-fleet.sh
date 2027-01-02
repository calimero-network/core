#!/usr/bin/env bash
#
# Rewrite a consumer repository's pinned Calimero dependency versions, in place.
# Edits files only - no git, no pull requests; runnable by hand to preview a bump.
#
#   bump-fleet.sh --surface cargo --version 0.11.0-rc.26 --dir ../apps --no-lock --dry-run
#   bump-fleet.sh --surface npm --pkg @calimero-network/mero-ui=1.5.1 --dir ../mero-meet --no-lock --dry-run
#   bump-fleet.sh --surface mobile --version 1.0.0-rc.36 --dir ../apps --dry-run
#
# Fixture tests, no runner or network needed:
#
#   bash .github/scripts/tests/bump-fleet.test.sh
#
# Exit status is the contract with the caller:
#
#   0  files changed - open a pull request
#   3  not applicable - this repository has nothing this surface touches
#   4  already at the requested version - nothing to do
#   1  something is wrong - do NOT open a pull request
#
# Two optional env vars are the rest of the contract with the caller:
#
#   CHANGED_FILES_OUT  every path this run means to have changed, one per line,
#                      repository-relative. The caller stages exactly these.
#   UNCLAIMED_OUT      every core pin this run RECOGNISED and did not move,
#                      grouped by why. Empty is the normal, boring case.
#
# --mode cut|promotion (default cut) matters only for a checkout carrying a
# candidate pin set, `pins/staging/pins.toml` (the apps repository, whose `main`
# holds production's pins). There a `cut` of the cargo or npm surface writes the
# release into pins/staging/ and nothing else (fleet-pins.py, beside this
# script), and a `promotion` (cargo surface) copies that staged set, pins and
# lockfiles, onto the committed files unchanged, refusing unless it is the
# promoted version and not older than production, then regenerates the ABIs and
# clients against them, putting everything back if any step fails. An
# apps-shaped checkout without pins/staging/ (before the release line landed)
# gets the rewrite below in both modes, with a warning. The mobile surface there
# has a staged set of its own, pins/staging/mobile.toml (apps' pins.toml does
# not cover the native files): a cut writes the release into it and leaves the
# native pins alone; a promotion moves them to that version, refusing any other.
# Every other repository is rewritten the same in both modes.
#
# Portability: this runs on the macOS bash 3.2 a developer has and on the
# ubuntu-latest bash a runner has. No mapfile, no associative arrays, no GNU-only
# sed. Rewrites go through perl, which behaves the same in both places.

set -euo pipefail

SURFACE=""
VERSION=""
DIR=""
DRY_RUN=0
NO_LOCK=0
NO_CODEGEN=0
ALLOW_MAJOR=0
PKGS=""
MODE="cut"

die() { printf '::error::%s\n' "$*" >&2; exit 1; }
note() { printf '  %s\n' "$*" >&2; }
head_note() { printf '%s\n' "$*" >&2; }

# Every pin this run moves across a major (`1.4.0 -> 2.0.0-rc.60`), one line each,
# written to $MAJORS_OUT for fleet-bump.yml, which flags the pull request as
# breaking. A major is crossed, never skipped, on every surface: the pull request
# says so instead (RELEASING.md, "How consumers are bumped").
MAJORS=""
record_major() {
  local what="$1" old="$2" new="${3:-$VERSION}" om nm
  om=$(printf '%s' "$old" | sed 's/^[^0-9]*//')
  nm=$(printf '%s' "$new" | sed 's/^[^0-9]*//')
  om="${om%%.*}"
  nm="${nm%%.*}"
  case "$om" in ''|*[!0-9]*) return 0 ;; esac
  case "$nm" in ''|*[!0-9]*) return 0 ;; esac
  [ "$om" != "$nm" ] || return 0
  MAJORS="${MAJORS}${what}: ${old} -> ${new}
"
  note "$what: $old -> $new crosses a major: the pull request is flagged breaking"
}

# Not `git add -A`: package managers write files of their own as side effects
# (e.g. pnpm's minimum-release-age workspace file), and those must not ride a bump.
CHANGED=""
record_change() {
  case " $CHANGED " in
    *" $1 "*) ;;
    *) CHANGED="$CHANGED $1" ;;
  esac
}

usage() {
  sed -n '2,19p' "$0" | sed 's/^# \{0,1\}//'
  exit 1
}

while [ $# -gt 0 ]; do
  case "$1" in
    --surface) SURFACE="${2:-}"; shift 2 ;;
    --version) VERSION="${2:-}"; shift 2 ;;
    --dir) DIR="${2:-}"; shift 2 ;;
    --pkg) PKGS="$PKGS ${2:-}"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --no-lock) NO_LOCK=1; shift ;;
    --no-codegen) NO_CODEGEN=1; shift ;;
    --allow-major) ALLOW_MAJOR=1; shift ;;
    --mode) MODE="${2:-}"; shift 2 ;;
    -h|--help) usage ;;
    *) die "unknown argument: $1" ;;
  esac
done

[ -n "$SURFACE" ] || die "--surface is required (cargo|npm|tee|mobile)"
[ -n "$DIR" ] || die "--dir is required"
[ -d "$DIR" ] || die "--dir '$DIR' is not a directory"
case "$MODE" in
  cut|promotion) ;;
  *) die "--mode must be cut or promotion (got '$MODE')" ;;
esac

# Canonical, so the lockfile-root walk below can compare paths and know when it
# has reached the top of the repository.
DIR=$(cd "$DIR" && pwd -P)

# --dry-run reverts tracked files via `git checkout`, which would also revert
# unrelated work - so refuse on a dirty tree. Untracked files are ignored.
if [ "$DRY_RUN" -eq 1 ]; then
  if ! ( cd "$DIR" && git rev-parse --git-dir >/dev/null 2>&1 ); then
    die "--dry-run needs '$DIR' to be a git checkout (it reverts by checking out)"
  fi
  if ! ( cd "$DIR" && git diff --quiet ); then
    die "--dry-run refuses to run: '$DIR' has uncommitted changes to tracked files.
Commit or stash them first — the revert at the end cannot tell them from ours."
  fi
fi

# ---------------------------------------------------------------------------
# cargo
# ---------------------------------------------------------------------------
#
# Three separate edits live in logic/Cargo.toml, and a naive rewrite of the
# first match gets one of the three:
#
#   [dependencies]      calimero-sdk / calimero-storage / calimero-storage-macros
#                       / calimero-wasm-abi, each { git = ".../core", tag = "..." }
#   [dev-dependencies]  a SECOND calimero-storage line, features = ["testing"]
#   [package.metadata.calimero]
#                       min-runtime-version — the floor a node checks before it
#                       will accept the bundle at all. Not decoration.
#
# The git URL is spelled ".../core" in some manifests and ".../core.git" in
# others, so the matcher tolerates both.

# The monorepo lays the same surface out differently, so `cargo` means one of
# three shapes and the script decides which by looking rather than by being told.
#
#   standalone   logic/Cargo.toml            one contract, its own pins
#   workspace    Cargo.toml [workspace]      apps/*/logic, one shared pin
#   nested       neither, but some Cargo.toml
#                deeper in the tree pins core  calimero-studio
#
# calimero-network/apps is the second: nine contracts whose SDK tag lives once,
# in [workspace.dependencies]. That is the whole reason the monorepo exists —
# "a core release is ONE edit", per its root Cargo.toml — but a release is still
# more than the three tag lines, because the repo enforces two derived values in
# CI (scripts/check-app-metadata.sh):
#
#   min-runtime-version   the workspace value, AND a copy in every app, because
#                         [package.metadata] is not on cargo's inheritable list
#   merod-image           the workspace value, AND the image any legacy merobox
#                         scenario still in the tree starts its node from
#
# Miss either and the bump PR is red on a check that names the drift precisely.
# So the rewrite covers all of it, and then re-reads to assert what that script
# asserts — a bump should not be able to open a PR that fails a check this
# script could have run itself.

# The tag any calimero-network/core git dependency is pinned to, first match.
core_tag_in() {
  perl -ne '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"([^"]*)"}) { print "$1\n"; exit }
  ' "$1"
}

# Every apps/*/logic/Cargo.toml. Deliberately not */logic/crates/*/Cargo.toml —
# a shared crate carries no [package.metadata.calimero] and the checker treats
# it as a crate, not an app.
app_manifests() {
  find "$DIR/apps" -type f -path '*/logic/Cargo.toml' 2>/dev/null | sort
}

# Every tools/*/Cargo.toml that pins core by git tag (standalone crates with
# their own lockfile, such as tools/component-bundle).
tool_manifests() {
  local m
  for m in $(find "$DIR/tools" -maxdepth 2 -type f -name 'Cargo.toml' 2>/dev/null | sort); do
    grep -Eq 'github\.com/calimero-network/core' "$m" && echo "$m"
  done
}

# Every legacy merobox scenario. calimero-network/apps has none left (its apps
# are components tested with packages/merod-local), so this finds nothing there;
# it stays for a consumer that still keeps some. The checker globs
# apps/*/logic/workflows/*.yml, one level; this recurses, so the probes/
# subdirectories that carry the same image and that the checker never looks at
# do not quietly rot.
#
# logic/workflows-parked/ too: scenarios an app keeps but CI does not run yet
# (mero-chat parks three it inherited that had never run). Parked is not
# abandoned — one that sat out a few releases on an old image would fail for
# THAT reason the day it is un-parked, and read as a regression.
scenario_files() {
  find "$DIR/apps" -type f \
       \( -path '*/logic/workflows/*' -o -path '*/logic/workflows-parked/*' \) \
       \( -name '*.yml' -o -name '*.yaml' \) 2>/dev/null | sort
}

# Every Cargo.toml anywhere in the tree that pins core by git tag, for a repo
# whose manifests sit at neither of the two known paths. calimero-studio is the
# case: its pins are workspace roots at foundation-app/base/logic/Cargo.toml (the
# scaffold template every generated app is built from) and
# foundation-app/recipes/Cargo.toml (compiler-checked CRDT idioms the build agent
# reads), and it had drifted TWELVE releases behind before anything noticed,
# because no release opened a pull request here.
#
# Only workspace roots and standalone crates match: a member crate says
# `calimero-sdk = { workspace = true }` and carries no git URL, so the grep
# excludes it and the tag stays in exactly one place per workspace.
#
# `target/` and `node_modules/` are excluded because a vendored or built copy of
# someone else's manifest is not this repository's pin.
nested_core_manifests() {
  find "$DIR" -type f -name 'Cargo.toml' \
       -not -path '*/target/*' \
       -not -path '*/node_modules/*' \
    2>/dev/null | sort | while IFS= read -r m; do
      # `if`, not `[ ... ] &&`: a false test as the loop's last command makes the
      # loop — and so this function — exit 1, which under `set -e` kills the
      # assignment that captured its output. Silently, with no diagnostic.
      if [ -n "$(core_tag_in "$m")" ]; then printf '%s\n' "$m"; fi
    done
}

# Every legacy merobox scenario / workflow document in the tree, for the nested
# shape (none in calimero-network/apps any more).
# The exclusions mirror `tooling_files`: a recorded measurement or a committed
# log states the conditions it ran under, and rewriting those rewrites history.
nested_scenario_files() {
  find "$DIR" -type f \( -name '*.workflow.yml' -o -name '*.workflow.yaml' \) \
       -not -path '*/target/*' \
       -not -path '*/node_modules/*' \
       -not -path '*/logs/*' \
       -not -path '*/test/perf/*' \
    2>/dev/null | sort
}

bump_cargo_workspace() {
  local root="$DIR/Cargo.toml"

  local current
  current=$(core_tag_in "$root")
  if [ -z "$current" ]; then
    note "Cargo.toml pins no calimero-network/core git dependency"
    exit 3
  fi

  head_note "cargo (workspace): $current -> $VERSION"

  if [ "$current" = "$VERSION" ]; then
    note "already pinned to $VERSION"
    exit 4
  fi
  record_major "Cargo.toml (calimero-network/core)" "$current"

  # ── the workspace root: dependency tags, the floor, and the node image ────
  NEW="$VERSION" perl -i -pe '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"}) {
      s{(tag\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
    }
    s{^(\s*min-runtime-version\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
    # `[workspace.metadata]` keys that check-component-pins.py in the apps repo
    # compares every app with: missing them turned the bump PR red (apps#756).
    s{^(\s*component-core-tag\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
    s{^(\s*component-min-runtime-version\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
    s{(ghcr\.io/calimero-network/merod:)[A-Za-z0-9._-]+}{$1$ENV{NEW}};
  ' "$root"
  record_change "Cargo.toml"

  local n
  n=$(NEW="$VERSION" perl -ne '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"\Q$ENV{NEW}\E"}) { $n++ }
    END { print $n + 0 }
  ' "$root")
  [ "$n" -gt 0 ] || die "rewrote no dependency lines in Cargo.toml — not shaped as expected"
  note "Cargo.toml: $n dependency line(s) now pin $VERSION"

  # ── every app's copy of the floor ────────────────────────────────────────
  local apps=0
  local m
  # Each app is its own component crate with its own `[workspace]` and
  # Cargo.lock, so its core dependencies are pinned in its own manifest too, not
  # inherited from the root: rewrite those tags alongside the floor.
  for m in $(app_manifests); do
    grep -Eq 'min-runtime-version|github\.com/calimero-network/core' "$m" || continue
    NEW="$VERSION" perl -i -pe '
      if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
          && m{tag\s*=\s*"}) {
        s{(tag\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
      }
      s{^(\s*min-runtime-version\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
    ' "$m"
    record_change "${m#$DIR/}"
    apps=$((apps + 1))
  done
  note "core pins and min-runtime-version rewritten in $apps app manifest(s)"

  # ── standalone tool crates (e.g. tools/component-bundle) ─────────────────
  # Their own `[workspace]` and Cargo.lock, pinned to core like an app, and
  # checked by the same pin check (apps#756).
  local tools=0
  for m in $(tool_manifests); do
    NEW="$VERSION" perl -i -pe '
      if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
          && m{tag\s*=\s*"}) {
        s{(tag\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
      }
    ' "$m"
    record_change "${m#$DIR/}"
    tools=$((tools + 1))
  done
  note "core pins rewritten in $tools tool manifest(s)"

  # ── every legacy merobox scenario's node image (none left in the apps repo) ──
  local scen=0
  local f
  for f in $(scenario_files); do
    grep -q 'ghcr\.io/calimero-network/merod:' "$f" || continue
    NEW="$VERSION" perl -i -pe '
      s{(ghcr\.io/calimero-network/merod:)[A-Za-z0-9._-]+}{$1$ENV{NEW}}g;
    ' "$f"
    record_change "${f#$DIR/}"
    scen=$((scen + 1))
  done
  note "merod image rewritten in $scen scenario file(s)"

  # ── the toolchain and the dev scripts ────────────────────────────────────
  # Everything above is asserted by scripts/check-app-metadata.sh in CI, so a
  # rewrite this script misses up there costs a red check on the pull request
  # it opens. Nothing below is asserted by anything — which is precisely why
  # every one of them had already drifted by the time this was written:
  #
  #   mero-stream/scripts/ensure-cargo-mero.sh   rc.25, three behind the SDK
  #   mero-calendar/Makefile                     rc.24, four behind
  #   mero-calendar/scripts/{dev-node,setup}.sh  rc.25
  #
  # Being stale here does not fail a build; it installs the WRONG TOOL. The ABI
  # emitter is versioned with core, so a cargo-mero from an older release can
  # embed an ABI describing a schema the node does not share, and a dev who
  # followed a stale `cargo install` line in a Makefile gets that silently.
  bump_workspace_toolchain

  # The client generator's pin: see bump_app_build_pin.
  bump_app_build_pin

  verify_workspace_consistency

  refresh_workspace_locks

  # After the lockfiles: the ABIs are rebuilt against the release they name,
  # then the clients from them. See "the client generator".
  [ "$GEN_MOVED" -eq 0 ] || regenerate_clients

  # Workspace path only. The report itself is repo-shape agnostic, but it has
  # only been calibrated against calimero-network/apps: turning it on for the
  # standalone repos would emit an UNEXPLAINED group nobody has triaged yet,
  # and a report that cries wolf on its first run is a report people learn to
  # scroll past. Worth extending to them deliberately, one repo at a time.
  report_unclaimed
}

refresh_workspace_locks() {
  if [ "$NO_LOCK" -eq 1 ]; then
    note "skipping Cargo.lock refresh (--no-lock)"
    return 0
  fi

  command -v cargo >/dev/null 2>&1 || die "cargo is not installed; re-run with --no-lock to edit manifests only"

  # One lockfile for the whole workspace when the root is one. `cargo update -p`
  # per crate would be nine resolutions of the same graph; the workspace root
  # resolves once. Since the apps moved to standalone component crates (each
  # apps/*/logic carries its own Cargo.lock), the root workspace lists no
  # members and `cargo update` there fails with "you can't generate a lockfile
  # for an empty workspace": refresh every app's own lockfile instead.
  if [ -f "$DIR/Cargo.lock" ] && root_has_members; then
    note "refreshing Cargo.lock"
    ( cd "$DIR" && cargo update --quiet )
    record_change "Cargo.lock"
    return 0
  fi
  local m d locks=0
  for m in $(app_manifests); do
    d=$(dirname "$m")
    [ -f "$d/Cargo.lock" ] || continue
    note "refreshing ${d#$DIR/}/Cargo.lock"
    ( cd "$d" && cargo update --quiet ) || die "cargo update failed in ${d#$DIR/}"
    record_change "${d#$DIR/}/Cargo.lock"
    locks=$((locks + 1))
  done
  for m in $(tool_manifests); do
    d=$(dirname "$m")
    [ -f "$d/Cargo.lock" ] || continue
    note "refreshing ${d#$DIR/}/Cargo.lock"
    ( cd "$d" && cargo update --quiet ) || die "cargo update failed in ${d#$DIR/}"
    record_change "${d#$DIR/}/Cargo.lock"
  done
  [ "$locks" -gt 0 ] || die "no workspace members and no per-app Cargo.lock to refresh"
  note "refreshed $locks per-app Cargo.lock file(s)"
}

# True when the root Cargo.toml's workspace resolves to at least one package.
# `cargo metadata --no-deps` is enough: it reads manifests only, no network.
root_has_members() {
  local n
  n=$(cd "$DIR" && cargo metadata --no-deps --format-version 1 2>/dev/null \
        | python3 -c 'import json,sys; print(len(json.load(sys.stdin)["packages"]))' 2>/dev/null) || return 1
  [ "${n:-0}" -gt 0 ]
}

# ---------------------------------------------------------------------------
# the pins nothing checks
# ---------------------------------------------------------------------------
#
# check-app-metadata.sh covers the workspace root, every app's floor and every
# apps/*/logic/workflows/*.yml. It does not cover the toolchain, and the
# toolchain is where a stale pin does its quietest damage: cargo-mero's ABI
# emitter is versioned with core, so a tool from an older release can embed an
# ABI describing a schema the node does not share, and the build is green.
#
# Shell scripts and Makefiles under apps/ are rewritten. Deliberately not:
#
#   *.md            prose. A sentence recording what some earlier release did
#                   is not drift, and rewriting it rewrites history.
#   **/logs/**      committed merobox output. Same, more so.
#   **/test/perf/** a recorded measurement. p2p-sheets' perf scenarios start a
#                   merod pinned to rc.8 and its PERFORMANCE.md reports numbers
#                   measured against rc.8; moving the image would leave a
#                   document whose stated conditions no longer describe what
#                   runs. Reported instead, which is the honest half.
tooling_files() {
  find "$DIR/apps" -type f \
       \( -name '*.sh' -o -name 'Makefile' -o -name '*.mk' \) \
       -not -path '*/node_modules/*' \
       -not -path '*/logs/*' \
       -not -path '*/test/perf/*' \
    2>/dev/null | sort
}

# Rewrite the `default:` belonging to the `version:` INPUT — not merely the
# first `default:` in the file. install-cargo-mero declares one input today, so
# "first default" was correct by luck; an input added above it would have moved
# the rewrite onto the wrong key with nothing anywhere to notice.
#
# Returns 0 if it rewrote a default, 1 if the input has none.
rewrite_action_version_default() {
  NEW="$VERSION" perl -i -ne '
    if (!$done) {
      if (m/^(\s*)version:\s*$/) { $ind = length($1); $in = 1; print; next; }
      if ($in) {
        if (m/^(\s*)\S/ && length($1) <= $ind) { $in = 0; }
        elsif (s{^(\s*default:\s*")[^"]*(")}{$1$ENV{NEW}$2}) { $done = 1; print; next; }
      }
    }
    print;
    END { exit($done ? 0 : 1) }
  ' "$1"
}

# Files this run recognised as carrying a core pin but chose not to rewrite,
# with the reason. Reported, never fatal.
CHECKSUM_PINNED=""

# The sha256 of one asset of the release being pinned, from the SHA256SUMS the
# release workflow uploads next to the binaries (release-binaries runs before
# fleet-bump, so it is there by the time this does). Prints nothing when the
# release has no such asset or the file cannot be had; each caller decides
# whether that is fatal.
#
# Pins next to a version used to be left to a hand update, and it was missed
# every time: the desktop's merod pins and mero-docs' cargo-mero checksums went
# out stale on rc.85 and again on rc.86, each a guaranteed red pull request.
#
# RELEASE_SUMS_FILE points at a local copy instead, for the fixture tests.
release_sha256() {
  local sums="${RELEASE_SUMS_FILE:-$TMPDIR_RUN/SHA256SUMS}"
  if [ -z "${RELEASE_SUMS_FILE:-}" ] && [ ! -f "$sums" ] && [ ! -f "$sums.missing" ]; then
    curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 -o "$sums" \
      "https://github.com/calimero-network/core/releases/download/$VERSION/SHA256SUMS" \
      || { rm -f "$sums"; : > "$sums.missing"; note "release $VERSION: no SHA256SUMS to read checksums from"; return 0; }
  fi
  [ -f "$sums" ] || return 0
  ASSET="$1" perl -ne 'print "$1\n" if m{^([0-9a-f]{64})\s+\*?\Q$ENV{ASSET}\E$}' "$sums" | head -1
}

# Rewrite every `CHECKSUM_<target>=<sha>` line of an installer to the release's
# `cargo-mero_<target>.tar.gz`, where <target> is the triple with dashes made
# underscores. All or nothing: returns 1, editing nothing, unless every line
# has its asset, since a half-refreshed installer is still a broken one.
refresh_installer_checksums() {
  local f="$1" key target sum pairs=""
  for key in $(perl -ne 'print "$1\n" if m{^\s*(CHECKSUM_[A-Za-z0-9_]+)=}' "$f"); do
    target=$(printf '%s' "${key#CHECKSUM_}" | tr '_' '-' | sed 's/^x86-64-/x86_64-/')
    sum=$(release_sha256 "cargo-mero_$target.tar.gz")
    [ -n "$sum" ] || return 1
    pairs="$pairs $key=$sum"
  done
  [ -n "$pairs" ] || return 1
  PAIRS="$pairs" perl -i -pe '
    BEGIN { %s = map { split /=/, $_, 2 } split " ", $ENV{PAIRS} }
    s{^(\s*(CHECKSUM_[A-Za-z0-9_]+)=)[0-9a-fA-F]+}{exists $s{$2} ? $1 . $s{$2} : $&}e;
  ' "$f"
}

COMMIT_PINNED=""

# The commit the release's tag points at, peeled through an annotated tag, or
# nothing when it cannot be had. Some pins name a commit, not a version:
# apps' mero-chat mobile live tests build merod (with mock attestation) from
# `CORE_REF=<sha>` in run-relay.sh, and a bundle built against the new release
# refuses to install on the old commit's runtime. Left to a hand update, it was
# missed on 0.11.1 and 0.12.0-rc.1, each a guaranteed red pull request.
#
# RELEASE_COMMIT overrides the lookup for the fixture tests; set and empty, it
# stands for a tag that cannot be resolved.
release_commit() {
  if [ -n "${RELEASE_COMMIT+x}" ]; then
    printf '%s' "$RELEASE_COMMIT"
    return 0
  fi
  local cache="$TMPDIR_RUN/release-commit"
  if [ ! -f "$cache" ]; then
    git ls-remote https://github.com/calimero-network/core \
        "refs/tags/$VERSION" "refs/tags/$VERSION^{}" 2>/dev/null \
      | perl -ne '
          $plain = $1 if m{^([0-9a-f]{40})\s+refs/tags/\S+?$} && !m{\^\{\}$};
          $peeled = $1 if m{^([0-9a-f]{40})\s+refs/tags/\S+\^\{\}$};
          END { print $peeled // $plain // "" }
        ' > "$cache" || : > "$cache"
  fi
  cat "$cache"
}

# Rewrite a `CORE_REF=<sha>` line to the release's commit. Returns 1, editing
# nothing, when the commit cannot be resolved.
refresh_core_ref() {
  local f="$1" commit
  commit=$(release_commit)
  case "$commit" in
    [0-9a-f]*) [ "${#commit}" -eq 40 ] || return 1 ;;
    *) return 1 ;;
  esac
  NEW="$commit" perl -i -pe 's{^(\s*CORE_REF=)[0-9a-f]{40}(\s*)$}{$1$ENV{NEW}$2}' "$f"
}

bump_workspace_toolchain() {
  local action=".github/actions/install-cargo-mero/action.yml"
  if [ -f "$DIR/$action" ]; then
    if rewrite_action_version_default "$DIR/$action"; then
      record_change "$action"
      note "install-cargo-mero: version input default now $VERSION"
    else
      note "WARNING: $action declares no version input default — cargo-mero is unpinned there"
    fi
  fi

  local touched=0
  local f rel installer sum
  for f in $(tooling_files); do
    rel="${f#$DIR/}"

    # Does the file say what it is installing? The bare-variable rule below is
    # only safe where it does: `VERSION=1.2.3` in an unrelated script is not a
    # core pin, and rewriting it is silent corruption rather than a bump.
    # `if grep`, not `grep && installer=1`. The second form is a command list
    # whose status is grep's when grep finds nothing, and reasoning about
    # whether `set -e` exempts that is exactly the kind of thing to not have to
    # reason about in a script that opens pull requests unattended.
    installer=0
    if grep -qE 'calimero-network/core|cargo-mero' "$f"; then installer=1; fi

    # A script that pins per-asset checksums NEXT TO the release cannot be
    # bumped by moving the version alone — the download then fails its own
    # integrity check, which is a harder break than being a release stale.
    # mero-docs/scripts/setup-cargo-mero.sh is shaped that way on purpose. Its
    # checksums move with the version, from the release's SHA256SUMS; when any
    # one is missing there, nothing in the file moves and it is named in the
    # report with the command that refreshes it.
    sum=$(cksum < "$f")
    if [ "$installer" -eq 1 ] && grep -qE 'CHECKSUM|shasum -a 256|sha256sum' "$f"; then
      if ! refresh_installer_checksums "$f"; then
        CHECKSUM_PINNED="$CHECKSUM_PINNED $rel"
        continue
      fi
    fi

    # A core commit, not a version: see release_commit. The rest of the file
    # still moves when the commit cannot be resolved; only this line waits.
    if grep -qE '^[[:space:]]*CORE_REF=[0-9a-f]{40}[[:space:]]*$' "$f"; then
      if ! refresh_core_ref "$f"; then
        COMMIT_PINNED="$COMMIT_PINNED $rel"
      fi
    fi

    NEW="$VERSION" INSTALLER="$installer" perl -i -pe '
      my $v = qr/[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.]+)?/;

      # A merod container image, wherever it appears — `docker pull`, an echo
      # naming the image about to start, a compose fragment.
      #
      # Matched on `merod:<ver>` and NOT on the full ghcr.io path: the
      # Makefile in scaffolding-e2e echoes the short form on the line above the
      # `docker pull` that uses the long one. Anchoring on the registry left
      # those two lines disagreeing after every bump, which is the shape of
      # drift that teaches people not to trust the output.
      #
      # (No apostrophes in this block. It is a single-quoted shell string, and
      # one closes it — bash then reports a syntax error on the perl below.)
      s{(\bmerod:)$v}{$1$ENV{NEW}}g;

      # A bundle manifest floor written by hand. scaffolding-e2e assembles its
      # multi-service bundle with a heredoc instead of cargo-mero, so this
      # minRuntimeVersion is not one check-app-metadata.sh reads.
      s{("minRuntimeVersion"\s*:\s*")$v(")}{$1$ENV{NEW}$2}g;

      if ($ENV{INSTALLER}) {
        # `cargo install --git .../core --tag <ver> cargo-mero`, whether it runs
        # or sits in a comment telling a developer what to run. A stale comment
        # here is not cosmetic: someone follows it and installs the wrong tool.
        # NOT `?tag=<ver>`. That form is not how anything installs anything —
        # cargo takes `--tag` — it only ever appears in `cargo install --list`
        # OUTPUT quoted in a comment, next to the commit sha it resolved to.
        # Rewriting it produced a line pairing a new tag with an old sha, which
        # is worse than the stale line it replaced.
        s{(--tag\s+"?)$v}{$1$ENV{NEW}}g if m{cargo-mero|calimero-network/core};
        # The single variable naming the release being fetched.
        s{$v}{$ENV{NEW}} if m{^\s*(?:RELEASE|VERSION|CORE_TAG|CORE_RELEASE|CARGO_MERO_TAG)=};
      }
    ' "$f"

    if [ "$sum" != "$(cksum < "$f")" ]; then
      record_change "$rel"
      note "$rel: core pins now $VERSION"
      touched=$((touched + 1))
    fi
  done
  note "$touched tooling file(s) rewritten"
}

# ---------------------------------------------------------------------------
# the client generator
# ---------------------------------------------------------------------------
#
# The apps repository commits each app's typed client (apps/<app>/app/src/
# generated/), written by core's generator (`meroctl app codegen`; before it,
# `mero-app-build codegen`) from the app's ABI, and its CI fails when running
# the generator again changes them. The generator's version is pinned in one
# place, whichever installer the repository has:
#
#   scripts/install-meroctl.sh           TAG="${MEROCTL_TAG:-<version>}"
#   scripts/install-mero-app-build.sh    TAG="${MERO_APP_BUILD_TAG:-<version>}"   (before meroctl)
#
# A release can change what the generator writes, so the pin and the clients
# move together: the pin to the release, then every package's `codegen` script
# reruns with the release's own binary (downloaded and checked against its
# SHA256SUMS, as fast as a download; no Rust build). The pin can run AHEAD of
# the SDK on purpose (a generator fix the SDK has not caught up with), so it
# never moves backwards.
#
# The clients are generated FROM each app's committed ABI
# (apps/<app>/logic/res/abi.json), and the ABI is not the generator's: the SDK's
# `#[app::logic]` writes it into the component at compile time, world included
# (`calimero:app@X`), and scripts/component-build.sh (`meroctl app build`, then
# `meroctl app abi show`) copies it out. So a release that changes what the SDK
# writes (rc.37 moved the world from 0.5.6 to 0.5.7) leaves every committed ABI
# stale, and `codegen` over a stale ABI writes stale clients (apps#1034: all 27
# `Rust (<app>)` jobs failed the stale-ABI check). No tool can re-emit an ABI
# without the build: what it holds is the macro's output for the app's source.
# So after the pin moves and the lockfiles are resolved, in this order:
#
#   1. every component app's ABI, rebuilt by scripts/component-build.sh
#      (one Cargo target directory for all of them, so core builds once)
#   2. every package's `codegen` (the web clients), from those ABIs
#   3. scripts/mobile-codegen.sh (the Swift and Kotlin clients), from them too
#
# When a step cannot run here (--no-codegen, no cargo or pnpm, a release that
# ships no such binary, a build or codegen failure), the pin still moves and the
# report says what to run, since a pull request that only lacks that step is
# still the right pull request.
CODEGEN_PENDING=""
# Set by bump_app_build_pin when it moved the pin: the regeneration is due.
GEN_MOVED=0
# Set by generator_installer: the installer, the tool it pins, and its variable.
APP_BUILD_INSTALLER=""
GEN_TOOL=""
GEN_VAR=""

generator_installer() {
  if [ -f "$DIR/scripts/install-meroctl.sh" ]; then
    APP_BUILD_INSTALLER="scripts/install-meroctl.sh" GEN_TOOL=meroctl GEN_VAR=MEROCTL_TAG
  elif [ -f "$DIR/scripts/install-mero-app-build.sh" ]; then
    APP_BUILD_INSTALLER="scripts/install-mero-app-build.sh" GEN_TOOL=mero-app-build GEN_VAR=MERO_APP_BUILD_TAG
  else
    return 1
  fi
}

# True when version $1 is later than $2, by semver precedence
# (1.0.0-rc.9 < 1.0.0-rc.18 < 1.0.0).
version_after() {
  A="$1" B="$2" perl -e '
    sub parse { my ($core, $pre) = split /-/, $_[0], 2; ([split /\./, $core], defined $pre ? [split /\./, $pre] : undef) }
    my ($ac, $ap) = parse($ENV{A});
    my ($bc, $bp) = parse($ENV{B});
    for my $i (0 .. 2) {
      my $c = ($ac->[$i] // 0) <=> ($bc->[$i] // 0);
      exit($c > 0 ? 0 : 1) if $c;
    }
    exit 1 if !defined $ap && !defined $bp;
    exit 0 if !defined $ap;
    exit 1 if !defined $bp;
    for my $i (0 .. $#$ap) {
      exit 0 if $i > $#$bp;
      my ($x, $y) = ($ap->[$i], $bp->[$i]);
      my $c = ($x =~ /^\d+$/ && $y =~ /^\d+$/) ? $x <=> $y
            : ($x =~ /^\d+$/) ? -1 : ($y =~ /^\d+$/) ? 1 : $x cmp $y;
      exit($c > 0 ? 0 : 1) if $c;
    }
    exit 1;
  '
}

bump_app_build_pin() {
  generator_installer || return 0
  local f="$DIR/$APP_BUILD_INSTALLER" current

  current=$(VAR="$GEN_VAR" perl -ne 'if (m#^\s*TAG="\$\{\Q$ENV{VAR}\E:-([^}"]+)\}"\s*$#) { print "$1\n"; exit }' "$f")
  if [ -z "$current" ]; then
    note "WARNING: $APP_BUILD_INSTALLER has no TAG=\"\${$GEN_VAR:-<version>}\" line; $GEN_TOOL is left unpinned by this bump"
    return 0
  fi
  if [ "$current" = "$VERSION" ]; then
    note "$APP_BUILD_INSTALLER: $GEN_TOOL already at $VERSION"
    return 0
  fi
  if version_after "$current" "$VERSION"; then
    note "$APP_BUILD_INSTALLER: $GEN_TOOL $current runs ahead of $VERSION; left as it is"
    return 0
  fi

  NEW="$VERSION" VAR="$GEN_VAR" perl -i -pe 's#^(\s*TAG="\$\{\Q$ENV{VAR}\E:-)[^}"]+(\}"\s*)$#$1$ENV{NEW}$2#' "$f"
  record_change "$APP_BUILD_INSTALLER"
  note "$APP_BUILD_INSTALLER: $GEN_TOOL $current -> $VERSION"

  # Run by bump_cargo_workspace once the lockfiles name the release: the ABIs
  # are rebuilt against it.
  GEN_MOVED=1
}

# The release's own generator ($GEN_TOOL), checked against its SHA256SUMS,
# printed as a path; nothing when the release has none for this machine.
# MERO_APP_BUILD_BIN names a local binary instead, for the fixture tests.
app_build_binary() {
  if [ -n "${MERO_APP_BUILD_BIN:-}" ]; then
    printf '%s' "$MERO_APP_BUILD_BIN"
    return 0
  fi
  local triple asset sum got dir="$TMPDIR_RUN/$GEN_TOOL"
  case "$(uname -s)/$(uname -m)" in
    Linux/x86_64) triple=x86_64-unknown-linux-gnu ;;
    Linux/aarch64|Linux/arm64) triple=aarch64-unknown-linux-gnu ;;
    Darwin/arm64) triple=aarch64-apple-darwin ;;
    *) return 0 ;;
  esac
  asset="${GEN_TOOL}_$triple.tar.gz"
  sum=$(release_sha256 "$asset")
  [ -n "$sum" ] || return 0
  mkdir -p "$dir"
  curl -fsSL --retry 5 --retry-all-errors --retry-delay 2 -o "$dir/$asset" \
    "https://github.com/calimero-network/core/releases/download/$VERSION/$asset" || return 0
  got=$( (sha256sum "$dir/$asset" 2>/dev/null || shasum -a 256 "$dir/$asset") | awk '{ print $1 }')
  if [ "$got" != "$sum" ]; then
    note "WARNING: $asset does not match the release's SHA256SUMS; not running it"
    return 0
  fi
  tar -xzf "$dir/$asset" -C "$dir" "$GEN_TOOL" || return 0
  printf '%s' "$dir/$GEN_TOOL"
}

# Tracked files that differ from HEAD, one per line. Tracked only: the clients
# are committed already, and anything new a package manager leaves behind is
# not this bump's to stage.
dirty_paths() {
  ( cd "$DIR" && git diff --name-only HEAD ) | sort -u
}

# One reason per line for what was not regenerated; set means the report gives
# the whole sequence to run.
pending() {
  CODEGEN_PENDING="${CODEGEN_PENDING:+$CODEGEN_PENDING
}$1"
}

# Every component app with a committed ABI, as its crate directory
# (apps/<app>/logic, or apps/hyperfeed/products/<app>/logic for Hyperfeed's
# products, holding a Cargo.toml and a tracked res/abi.json).
abi_dirs() {
  local f d
  ( cd "$DIR" && git ls-files -- ':(glob)apps/**/logic/res/abi.json' ) | while IFS= read -r f; do
    d=${f%/res/abi.json}
    [ -f "$DIR/$d/Cargo.toml" ] && printf '%s\n' "$d"
  done
}

# Whether the ABIs are this repository's to rebuild: it builds them with
# scripts/component-build.sh (meroctl's), and commits at least one.
has_abis() {
  [ "$GEN_TOOL" = meroctl ] && [ -f "$DIR/scripts/component-build.sh" ] && [ -n "$(abi_dirs)" ]
}

# The commands that regenerate everything this repository generates, in order.
regenerate_commands() {
  local cmd="$APP_BUILD_INSTALLER"
  has_abis \
    && cmd="$cmd && git ls-files ':(glob)apps/**/logic/res/abi.json' | sed 's#/res/abi.json\$##' | xargs -n1 scripts/component-build.sh"
  cmd="$cmd && pnpm -r --if-present run codegen"
  [ -f "$DIR/scripts/mobile-codegen.sh" ] && cmd="$cmd && scripts/mobile-codegen.sh"
  printf '%s' "$cmd"
}

# Step 1: every committed ABI, rebuilt with the release's meroctl ($1) against
# the manifests and lockfiles this bump wrote.
rebuild_abis() {
  local bin="$1" d n=0 failed=""
  has_abis || return 0
  if ! command -v cargo >/dev/null 2>&1; then
    pending "the ABIs: cargo is not installed where the bump ran"
    return 0
  fi
  # One target directory across the apps: they share core's crates at one tag.
  local target="${CARGO_TARGET_DIR:-$TMPDIR_RUN/target}"
  for d in $(abi_dirs); do
    if ( cd "$DIR" && PATH="$(dirname "$bin"):$PATH" CARGO_TARGET_DIR="$target" \
        bash scripts/component-build.sh "$d" ) > "$TMPDIR_RUN/abi.log" 2>&1; then
      n=$((n + 1))
    else
      note "scripts/component-build.sh $d failed:"
      tail -n 40 "$TMPDIR_RUN/abi.log" | sed 's/^/      /' >&2
      # It writes the ABI through a redirect: a failed `abi show` leaves it empty.
      ( cd "$DIR" && git checkout -- "$d/res/abi.json" ) 2>/dev/null || true
      failed="$failed $d"
    fi
  done
  note "rebuilt $n committed ABI(s) with meroctl $VERSION"
  [ -z "$failed" ] \
    || pending "the ABIs of$failed: scripts/component-build.sh failed with $VERSION's meroctl; see the bump's log"
}

regenerate_clients() {
  if [ "$NO_CODEGEN" -eq 1 ]; then
    pending "the bump ran with --no-codegen"
    return 0
  fi
  local bin
  bin=$(app_build_binary)
  if [ -z "$bin" ] || [ ! -x "$bin" ]; then
    pending "release $VERSION ships no $GEN_TOOL binary for this machine"
    return 0
  fi
  local built cut
  built=$("$bin" --version 2>/dev/null || true)
  # A cut's binaries carry its name as semver build metadata: release
  # X.Y.Z-rc.N prints X.Y.Z+rc.N (CALIMERO_RELEASE), and so does the final it is
  # promoted to.
  cut="${VERSION/-rc./+rc.}"
  # `meroctl X (describe, commit)`, `mero-app-build X (...)`, or the bare form.
  case "$built" in
    "$GEN_TOOL $VERSION" | "$GEN_TOOL $VERSION "* | "$GEN_TOOL $cut" | "$GEN_TOOL $cut "*) ;;
    *)
      pending "the release's binary says '${built:-nothing}' to --version, not $GEN_TOOL $VERSION"
      return 0
      ;;
  esac

  local before after p
  before=$(dirty_paths)

  rebuild_abis "$bin"

  # The bin directory first, so every package's `codegen` script runs this
  # binary under its plain name and not one already on PATH.
  if ! command -v pnpm >/dev/null 2>&1; then
    pending "the web clients: pnpm is not installed where the bump ran"
  elif ! ( cd "$DIR" && PATH="$(dirname "$bin"):$PATH" pnpm -r --if-present run codegen ) \
      > "$TMPDIR_RUN/codegen.log" 2>&1; then
    note "codegen failed:"
    sed 's/^/      /' "$TMPDIR_RUN/codegen.log" >&2
    pending "the web clients: pnpm -r --if-present run codegen failed with $VERSION's generator; see the bump's log"
  fi

  if [ -f "$DIR/scripts/mobile-codegen.sh" ]; then
    if ! ( cd "$DIR" && PATH="$(dirname "$bin"):$PATH" bash scripts/mobile-codegen.sh ) \
        > "$TMPDIR_RUN/mobile-codegen.log" 2>&1; then
      note "scripts/mobile-codegen.sh failed:"
      sed 's/^/      /' "$TMPDIR_RUN/mobile-codegen.log" >&2
      pending "the mobile clients: scripts/mobile-codegen.sh failed with $VERSION's generator; see the bump's log"
    fi
  fi

  after=$(dirty_paths)
  local n=0
  for p in $(comm -13 <(printf '%s\n' "$before") <(printf '%s\n' "$after")); do
    # A build resolves a lockfile --no-lock left alone; that is not this step's.
    case "$p" in Cargo.lock | */Cargo.lock) continue ;; esac
    record_change "$p"
    n=$((n + 1))
  done
  note "regenerated the committed ABIs and clients with $GEN_TOOL $VERSION: $n file(s) changed"
}

# Every occurrence of a core version pin left in the tree naming some other
# release, classified.
#
# This is not tidiness. Every silent-drift incident in this fleet looked like a
# green run: the pins something checks moved, the ones nothing checks did not,
# and no line anywhere said so. A bump that publishes its own blind spots can
# be audited; one that only reports success cannot. So the leftovers are
# grouped into the ones there is a reason for — prose, recorded output, a
# recorded measurement — and the ones there is not, which is the interesting
# list and should normally be empty.
report_unclaimed() {
  local raw
  raw=$( cd "$DIR" && NEW="$VERSION" SKIP="${UNCLAIMED_SKIP:-}" perl -e '
    use File::Find;
    my $new = $ENV{NEW};
    my @out;
    find({ no_chdir => 0, wanted => sub {
      return unless -f $_ && -s $_ < 2_000_000;
      my $p = $File::Find::name; $p =~ s{^\./}{};
      return if $p =~ m{(^|/)(\.git|node_modules|target|dist|\.venv)/};
      return if $p =~ m{\.(lock|png|jpg|jpeg|gif|svg|ico|wasm|mpk|woff2?|zip|gz)$};
      return if $p =~ m{(^|/)(Cargo\.lock|pnpm-lock\.yaml)$};
      return if $ENV{SKIP} ne "" && $p =~ m{$ENV{SKIP}};
      open my $fh, "<", $_ or return;
      my $n = 0;
      while (my $l = <$fh>) {
        $n++;
        my @v;
        push @v, $1 while $l =~ m{\bmerod:([0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.]+)?)}g;
        push @v, $1 while $l =~ m{(?:minRuntimeVersion|min-runtime-version)"?\s*[:=]\s*"([0-9][^"]*)"}g;
        push @v, $1 while $l =~ m{calimero-network/core(?:\.git)?.*?tag\s*=\s*"([^"]+)"}g;
        for my $v (@v) { push @out, "$p\t$n\t$v" if $v ne $new }
      }
      close $fh;
    }}, ".");
    print "$_\n" for @out;
  ' ) || true

  local prose="" recorded="" baseline="" unexplained=""
  local line p
  while IFS= read -r line; do
    [ -n "$line" ] || continue
    p=${line%%	*}
    case "$p" in
      */logs/*|*.log)          recorded="$recorded
  $line" ;;
      */test/perf/*)           baseline="$baseline
  $line" ;;
      *.md|*.rs|*.ts|*.tsx|*.mjs) prose="$prose
  $line" ;;
      *)                       unexplained="$unexplained
  $line" ;;
    esac
  done <<REPORT
$raw
REPORT

  local body=""
  [ -n "$CODEGEN_PENDING" ] && body="$body
NOT REGENERATED — $APP_BUILD_INSTALLER now pins $GEN_TOOL $VERSION, but what is
generated from it (the committed ABIs, then the web and mobile clients made from
them) was not all rewritten with it:
$(printf '%s\n' "$CODEGEN_PENDING" | sed 's/^/  - /')
The repository's \"ABI current\" and \"generated clients are current\" checks
fail until it is. Run, in order:
  $(regenerate_commands)
"
  [ -n "$CHECKSUM_PINNED" ] && body="$body
NOT REWRITTEN — pins asset checksums next to the release, and the release's
SHA256SUMS lacks one of them (or could not be fetched), so moving the version
alone would fail the download's own integrity check. Refresh by hand:
$(for r in $CHECKSUM_PINNED; do printf '  %s\n' "$r"; done)
  shasum -a 256 cargo-mero_<target>.tar.gz   # for each CHECKSUM_ line
"
  [ -n "$COMMIT_PINNED" ] && body="$body
NOT REWRITTEN — pins CORE_REF to a core commit, and the commit tag $VERSION
points at could not be resolved. Set it by hand:
$(for r in $COMMIT_PINNED; do printf '  %s\n' "$r"; done)
  git ls-remote https://github.com/calimero-network/core 'refs/tags/$VERSION^{}' 'refs/tags/$VERSION'
"
  [ -n "$baseline" ] && body="$body
NOT REWRITTEN — a recorded measurement, whose document states the conditions it
was measured under. Moving these needs a re-measure, not a bump:$baseline
"
  [ -n "$prose" ] && body="$body
NOT REWRITTEN — prose and source comments. A sentence about an earlier release
is history, not drift:$prose
"
  # Summarised, not listed. scaffolding-e2e has two committed merobox log
  # directories carrying 46 references to a merod from 0.10.1 — listing each
  # one buries the group above it, which is the group worth reading.
  #
  # `awk NF{print;exit}` and not `grep . | head -1`: this script runs under
  # `set -o pipefail`, and `head` closing the pipe early makes the whole
  # pipeline exit 141. Inside a command substitution that yields an EMPTY
  # string, so the sample line silently vanished while every count around it
  # stayed right — which is how it got noticed rather than shipped.
  if [ -n "$recorded" ]; then
    body="$body
NOT REWRITTEN — committed tool output: $(printf '%s' "$recorded" | grep -c .) reference(s) in $(printf '%s' "$recorded" | awk -F'\t' 'NF{print $1}' | sort -u | grep -c .) file(s), e.g.
$(printf '%s' "$recorded" | awk 'NF { print; exit }')
"
  fi

  if [ -n "$unexplained" ]; then
    body="$body
⚠️  UNEXPLAINED — a core pin this script recognised, did not move, and has no
reason for. Either it is a real miss (extend bump-fleet.sh) or it belongs in
one of the groups above:$unexplained
"
    printf '::warning::bump-fleet left %s unexplained core pin(s) — see the run summary\n' \
      "$(printf '%s' "$unexplained" | grep -c .)" >&2
  fi

  if [ -n "$body" ]; then
    head_note ""
    head_note "── pins this bump did NOT move ──────────────────────────────────"
    printf '%s\n' "$body" >&2
  fi

  if [ -n "${UNCLAIMED_OUT:-}" ]; then
    printf '%s' "$body" > "$UNCLAIMED_OUT"
  fi
}

# Re-read what was just written and assert the two invariants
# scripts/check-app-metadata.sh asserts in CI. Checking the rewrite rather than
# trusting it is the same reason bump_cargo_app re-reads: a regex that matched
# nothing fails silently, and the cost of finding out is a red PR per release.
verify_workspace_consistency() {
  local root="$DIR/Cargo.toml"
  local stale

  stale=$(NEW="$VERSION" perl -ne '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"([^"]*)"} && $1 ne $ENV{NEW}) { print "    line $.: $_" }
  ' "$root")
  [ -z "$stale" ] || die "Cargo.toml still pins another core tag:
$stale"

  local want_min
  want_min=$(perl -ne 'if (m{^\s*min-runtime-version\s*=\s*"([^"]*)"}) { print "$1\n"; exit }' "$root")
  [ "$want_min" = "$VERSION" ] \
    || die "workspace min-runtime-version is '${want_min:-<unset>}', expected '$VERSION'"

  local want_image
  want_image=$(perl -ne 'if (m{^\s*merod-image\s*=\s*"([^"]*)"}) { print "$1\n"; exit }' "$root")
  [ -n "$want_image" ] \
    || die "[workspace.metadata.mero-apps].merod-image is not set — the scenario check reads it"
  case "$want_image" in
    *":$VERSION") ;;
    *) die "workspace merod-image is '$want_image', expected it to end with ':$VERSION'" ;;
  esac

  local m got
  for m in $(app_manifests); do
    # Not a warning. check-app-metadata.sh rejects an app under apps/*/logic
    # with no floor, so continuing here would open a pull request that is red
    # for a reason this script already knows.
    grep -q 'min-runtime-version' "$m" \
      || die "${m#$DIR/} declares no min-runtime-version — the metadata check rejects that"
    got=$(perl -ne 'if (m{^\s*min-runtime-version\s*=\s*"([^"]*)"}) { print "$1\n"; exit }' "$m")
    [ "$got" = "$VERSION" ] \
      || die "${m#$DIR/}: min-runtime-version is '$got', workspace says '$VERSION'"
  done

  local f img
  for f in $(scenario_files); do
    for img in $(grep -oE 'ghcr\.io/calimero-network/merod:[A-Za-z0-9._-]+' "$f" | sort -u); do
      [ "$img" = "$want_image" ] \
        || die "${f#$DIR/}: runs $img, workspace declares $want_image"
    done
  done

  note "workspace, apps and scenarios all agree on $VERSION"
}

bump_cargo() {
  if [ -f "$DIR/logic/Cargo.toml" ]; then
    bump_cargo_app
  elif [ -f "$DIR/Cargo.toml" ] && grep -q 'calimero-network/core' "$DIR/Cargo.toml"; then
    bump_cargo_workspace
  elif [ -n "$(nested_core_manifests)" ]; then
    bump_cargo_nested
  else
    note "no logic/Cargo.toml, no workspace root pinning calimero-network/core,"
    note "and no Cargo.toml anywhere in the tree that pins it either"
    exit 3
  fi
}

# ---------------------------------------------------------------------------
# nested: the pins are somewhere else entirely
# ---------------------------------------------------------------------------
#
# One or more workspace roots deeper in the tree, each with its own lockfile,
# plus the merod images that have to move with them. Unlike the workspace shape
# there is no derived-value contract to re-assert afterwards: nothing here
# declares min-runtime-version (it is rewritten where present, and its absence
# is not an error), and no check-app-metadata.sh equivalent exists to be kept
# happy. So the verification is the narrow, honest one — every manifest touched
# now pins the new tag, and none still pins another.
bump_cargo_nested() {
  local manifests
  manifests=$(nested_core_manifests)

  local first current
  first=$(printf '%s\n' "$manifests" | head -1)
  current=$(core_tag_in "$first")

  head_note "cargo (nested): $current -> $VERSION"

  # Every manifest already there means nothing to do. Checked across all of
  # them, not just the first: two roots at different tags IS the drift, and
  # exiting 4 off the first one would hide it.
  local stale_any=0 m
  for m in $manifests; do
    [ "$(core_tag_in "$m")" = "$VERSION" ] || stale_any=1
  done
  if [ "$stale_any" -eq 0 ]; then
    note "already pinned to $VERSION in every manifest"
    exit 4
  fi
  for m in $manifests; do
    record_major "${m#"$DIR"/} (calimero-network/core)" "$(core_tag_in "$m")"
  done

  local roots="" touched=0
  for m in $manifests; do
    local before
    before=$(core_tag_in "$m")
    NEW="$VERSION" perl -i -pe '
      if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
          && m{tag\s*=\s*"}) {
        s{(tag\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
      }
      s{^(\s*min-runtime-version\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
    ' "$m"

    local n
    n=$(NEW="$VERSION" perl -ne '
      if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
          && m{tag\s*=\s*"\Q$ENV{NEW}\E"}) { $n++ }
      END { print $n + 0 }
    ' "$m")
    [ "$n" -gt 0 ] || die "${m#$DIR/}: rewrote no dependency lines — not shaped as expected"

    local left
    left=$(NEW="$VERSION" perl -ne '
      if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
          && m{tag\s*=\s*"([^"]*)"} && $1 ne $ENV{NEW}) { print "    line $.: $_" }
    ' "$m")
    [ -z "$left" ] || die "${m#$DIR/} still pins another core tag after the rewrite:
$left"

    record_change "${m#$DIR/}"
    note "${m#$DIR/}: $before -> $VERSION ($n dependency line(s))"
    touched=$((touched + 1))

    # A lockfile beside the manifest marks a workspace root worth resolving.
    if [ -f "$(dirname "$m")/Cargo.lock" ]; then roots="$roots $(dirname "$m")"; fi
  done
  note "$touched manifest(s) rewritten"

  # The node image has to move with the tag or the scenario boots a merod older
  # than the runtime the WASM was built for. calimero-studio's own smoke runs
  # --no-docker against a merod derived from the SDK tag, so the image is a
  # mirror of the pin there rather than an independent choice — which is exactly
  # why it must not be left behind.
  local scen=0 f
  for f in $(nested_scenario_files); do
    grep -q 'ghcr\.io/calimero-network/merod:' "$f" || continue
    NEW="$VERSION" perl -i -pe '
      s{(ghcr\.io/calimero-network/merod:)[A-Za-z0-9._-]+}{$1$ENV{NEW}}g;
    ' "$f"
    record_change "${f#$DIR/}"
    scen=$((scen + 1))
  done
  note "merod image rewritten in $scen scenario file(s)"

  if [ "$NO_LOCK" -eq 1 ]; then
    note "skipping Cargo.lock refresh (--no-lock)"
    return 0
  fi

  command -v cargo >/dev/null 2>&1 || die "cargo is not installed; re-run with --no-lock to edit manifests only"

  # Per workspace root: each has its own lockfile and its own dependency graph.
  local r
  for r in $roots; do
    note "refreshing ${r#$DIR/}/Cargo.lock"
    ( cd "$r" && cargo update --quiet )
    record_change "${r#$DIR/}/Cargo.lock"
  done
}

bump_cargo_app() {
  local manifest="$DIR/logic/Cargo.toml"

  local current
  current=$(perl -ne '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"([^"]*)"}) { print "$1\n"; exit }
  ' "$manifest")

  if [ -z "$current" ]; then
    note "logic/Cargo.toml pins no calimero-network/core git dependency"
    exit 3
  fi

  head_note "cargo: $current -> $VERSION"

  if [ "$current" = "$VERSION" ]; then
    note "already pinned to $VERSION"
    exit 4
  fi
  record_major "logic/Cargo.toml (calimero-network/core)" "$current"

  NEW="$VERSION" perl -i -pe '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"}) {
      s{(tag\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
    }
    s{^(\s*min-runtime-version\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2};
  ' "$manifest"

  # Verify by re-reading: comments legitimately mention old versions, so the check
  # is that no core dependency still carries a different tag.
  local stale
  stale=$(NEW="$VERSION" perl -ne '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"([^"]*)"} && $1 ne $ENV{NEW}) { print "    line $.: $_" }
  ' "$manifest")
  [ -z "$stale" ] || die "logic/Cargo.toml still pins another core tag after the rewrite:
$stale"

  local rewritten
  rewritten=$(NEW="$VERSION" perl -ne '
    if (m{git\s*=\s*"https://github\.com/calimero-network/core(?:\.git)?"}
        && m{tag\s*=\s*"\Q$ENV{NEW}\E"}) { $n++ }
    END { print $n + 0 }
  ' "$manifest")
  [ "$rewritten" -gt 0 ] || die "rewrote no dependency lines — the manifest is not shaped as expected"
  note "$rewritten dependency line(s) now pin $VERSION"

  # min-runtime-version must move with the tag: if the key exists it must agree;
  # if it does not exist, say so rather than shipping a bundle with no floor.
  if grep -q 'min-runtime-version' "$manifest"; then
    local floor
    floor=$(perl -ne 'if (m{^\s*min-runtime-version\s*=\s*"([^"]*)"}) { print "$1\n"; exit }' "$manifest")
    [ "$floor" = "$VERSION" ] || die "min-runtime-version is '$floor', expected '$VERSION'"
    note "min-runtime-version now $VERSION"
  else
    note "WARNING: no min-runtime-version key — this bundle declares no runtime floor"
  fi

  record_change "logic/Cargo.toml"

  if [ "$NO_LOCK" -eq 1 ]; then
    note "skipping Cargo.lock refresh (--no-lock)"
    return 0
  fi

  command -v cargo >/dev/null 2>&1 || die "cargo is not installed; re-run with --no-lock to edit the manifest only"

  # deploy-bundle.yml records the resolved core revision from Cargo.lock on the
  # published release, so the lock is part of the bump.
  note "refreshing logic/Cargo.lock"
  ( cd "$DIR/logic" && cargo generate-lockfile --quiet )
  record_change "logic/Cargo.lock"
}

# Read and rewrite the first value of a JSON key in place. mero-tee's
# versions.json names two versions in one object, so the key is part of the
# match; the guard is set by a successful substitution, not by visiting a line.
read_json_key() {
  KEY="$2" perl -ne 'if (m{"$ENV{KEY}"\s*:\s*"([^"]*)"}) { print "$1\n"; exit }' "$1"
}

write_json_key() {
  KEY="$2" NEW="$3" perl -i -pe '
    if (!$done && s{("$ENV{KEY}"\s*:\s*")[^"]*(")}{$1$ENV{NEW}$2}) { $done = 1 }
  ' "$1"
}

# ---------------------------------------------------------------------------
# tee
# ---------------------------------------------------------------------------
#
# mero-tee builds the confidential-VM image the hosted fleet runs, and that image
# BUNDLES a merod binary. `mero-tee/versions.json` names both: `merodVersion` is
# the binary it bundles, `imageVersion` is the image's own version.
#
# A core release moves the bundled binary, and the thing bundling it needs a
# version of its own
# so the new bundle is distinguishable from the old. An image whose contents
# changed under an unchanged `imageVersion` is indistinguishable from the one
# already deployed, which is how a fleet silently keeps running the old merod.
#
# Why mero-tee was not in fleet.json until now: it was simply missed. It sat on
# merod 0.11.0-rc.35 while core released rc.36, rc.37, rc.38 and rc.39 — 37
# commits, and every one of the account/session/warrant changes the delegated
# execution path is built out of. The fleet could not have run that path at all,
# and nothing reported it, because no automation and no test covers a pin that
# nobody bumps.
bump_tee() {
  local cfg="$DIR/mero-tee/versions.json"

  if [ ! -f "$cfg" ]; then
    note "no mero-tee/versions.json — this repository bundles no merod image"
    exit 3
  fi

  local current
  current=$(read_json_key "$cfg" merodVersion)
  [ -n "$current" ] || die "versions.json carries no merodVersion field"

  head_note "tee: bundled merod $current -> $VERSION"

  if [ "$current" = "$VERSION" ]; then
    note "already bundling $VERSION"
    exit 4
  fi
  record_major "mero-tee/versions.json merodVersion" "$current"

  write_json_key "$cfg" merodVersion "$VERSION"
  [ "$(read_json_key "$cfg" merodVersion)" = "$VERSION" ] \
    || die "versions.json did not take the new merodVersion"

  # The image's own version, patch-incremented. Left alone, the rebuilt image
  # would claim to be the one already running.
  local image next
  image=$(read_json_key "$cfg" imageVersion)
  if [ -z "$image" ]; then
    note "WARNING: no imageVersion to bump; the image will not be distinguishable from the last"
  else
    next=$(printf '%s' "$image" | awk -F. '{printf "%d.%d.%d", $1, $2, $3 + 1}')
    write_json_key "$cfg" imageVersion "$next"
    [ "$(read_json_key "$cfg" imageVersion)" = "$next" ] \
      || die "versions.json did not take the new imageVersion"
    note "image $image -> $next"
  fi

  record_change "mero-tee/versions.json"

  # `imageVersion` is ONE version wearing three hats, and the consumer enforces
  # it: scripts/policy/check_release_version_sync.sh refuses a versions.json
  # whose imageVersion disagrees with mero-kms/Cargo.toml's package.version or
  # with the mero-kms entry in Cargo.lock. Moving only the JSON produces a
  # pull request that cannot merge — which is what the first generated one would
  # have done. The repository's own config-reference documents the rule; this
  # honours it rather than rediscovering it in CI.
  [ -n "${next:-}" ] && bump_tee_companions "$next"

  # The image build checks every archive it downloads (merod among them)
  # against `mero-tee/build-inputs.lock.json`, so a new merodVersion with the
  # old lock builds nothing. The consumer ships the
  # script that rewrites the lock from each publisher's checksum file, core's
  # SHA256SUMS for this release included; run it rather than know its format.
  bump_tee_build_inputs

  # Anything under `mero-tee/` also trips that repository's docs guard, which
  # demands a docs/** or README.md change alongside. That is not a formality
  # here: the pinned versions are written out in the docs, and they had already
  # drifted two releases behind the file they describe. Rewriting them keeps the
  # documented values true AND satisfies the guard — one action, both reasons.
  bump_tee_docs "$VERSION" "${next:-}"
}

# Re-pin the image's downloaded build inputs for the versions just written.
# Optional, like the companions: a consumer without the script pins nothing.
# It fetches checksum files, so --no-lock (fixture runs, offline previews)
# skips it and says so; the consumer's CI then names the stale lock.
bump_tee_build_inputs() {
  local pin="$DIR/scripts/release/pin-build-inputs.sh"
  if [ ! -f "$pin" ]; then
    note "no scripts/release/pin-build-inputs.sh — this image pins no build inputs"
    return 0
  fi
  if [ "$NO_LOCK" -eq 1 ]; then
    note "WARNING: --no-lock: mero-tee/build-inputs.lock.json NOT re-pinned;"
    note "         the image build refuses merod $VERSION until it is"
    return 0
  fi
  # A merod bump moves no private component (mero-bot), and this job's token
  # reads only the consumer: fetching mero-bot's private release here failed
  # every tee bump with "release not found". --skip-private keeps its pin as it
  # is, and still fails if versions.json names a version the lock does not pin.
  # Scripts from before the flag existed take no such option.
  local args=(--root "$DIR")
  grep -q -- '--skip-private' "$pin" && args+=(--skip-private)
  bash "$pin" "${args[@]}" \
    || die "pin-build-inputs.sh failed; the image build would refuse merod $VERSION"
  record_change "mero-tee/build-inputs.lock.json"
  note "build-inputs.lock.json re-pinned for merod $VERSION"
}

# The two files that carry `imageVersion` under different names. Both optional:
# a consumer shaped differently is not an error, it simply has nothing here.
bump_tee_companions() {
  local image_version="$1"

  local cargo="$DIR/mero-kms/Cargo.toml"
  if [ -f "$cargo" ]; then
    # Only `version` inside `[package]`. A workspace or dependency table further
    # down carries versions too, and a first-match rewrite would take whichever
    # came first in the file rather than the package's own.
    NEW="$image_version" perl -i -pe '
      if (/^\s*\[/) { $in = /^\s*\[package\]/ ? 1 : 0 }
      if ($in && !$done && s{^(version\s*=\s*")[^"]*(")}{$1$ENV{NEW}$2}) { $done = 1 }
    ' "$cargo"
    record_change "mero-kms/Cargo.toml"
    note "mero-kms/Cargo.toml now $image_version"
  else
    note "no mero-kms/Cargo.toml — nothing to keep in sync with imageVersion"
  fi

  local lock="$DIR/Cargo.lock"
  if [ -f "$lock" ]; then
    # Only the version line of the `mero-kms` package block. Matching on
    # the name alone would rewrite the first version in the file; matching the
    # pair keeps it to the one entry the guard reads.
    NEW="$image_version" perl -0777 -i -pe '
      s{(name = "mero-kms"\nversion = ")[^"]*(")}{$1$ENV{NEW}$2}
    ' "$lock"
    record_change "Cargo.lock"
    note "Cargo.lock mero-kms now $image_version"
  fi
}

# Rewrite the versions the docs state, so they stay true and the docs guard is
# satisfied by the same edit.
#
# Scoped to lines that NAME the key. The docs also discuss versions in prose —
# an EOL'd OS release, for one — and a blind search-and-replace of a version
# string would rewrite history rather than the pin. A key and its value share a
# line in both the JSON sample and the reference table, so requiring the key on
# the line is both precise and enough.
bump_tee_docs() {
  local new_merod="$1" new_image="$2"
  local found=0 f

  # `docs/dist` is built output and `node_modules` is not ours; rewriting either
  # would be noise in the diff and neither is what anybody reads.
  while IFS= read -r f; do
    [ -n "$f" ] || continue
    # Rewrite whatever version the line currently states, rather than matching
    # the one being replaced. The docs drift on their own — mero-tee's said
    # 0.11.0-rc.33 while the file said rc.35, two releases apart — and a
    # replace-the-old-value sweep silently does nothing precisely when the docs
    # are most wrong. Anchoring on the KEY instead makes this self-healing.
    NEW="$new_merod" perl -i -pe '
      s{\d+\.\d+\.\d+(?:-[A-Za-z0-9.]+)?}{$ENV{NEW}}g if /merodVersion/
    ' "$f"
    if [ -n "$new_image" ]; then
      NEW="$new_image" perl -i -pe '
        s{\d+\.\d+\.\d+}{$ENV{NEW}}g if /imageVersion/
      ' "$f"
    fi
    if ! ( cd "$DIR" && git diff --quiet -- "${f#$DIR/}" ); then
      record_change "${f#$DIR/}"
      found=$((found + 1))
    fi
  done <<EOF
$(find "$DIR/docs" -type f \( -name '*.mdx' -o -name '*.md' \) \
    -not -path '*/dist/*' -not -path '*/node_modules/*' 2>/dev/null)
EOF

  if [ "$found" -eq 0 ]; then
    note "WARNING: no documented version was updated — this repository's docs"
    note "         guard requires a docs change alongside mero-tee/*, so the"
    note "         generated pull request will fail it"
  else
    note "updated $found documentation file(s) that state the pinned versions"
  fi
}

# ---------------------------------------------------------------------------
# npm
# ---------------------------------------------------------------------------
#
# Layouts differ and there is no table of them here on purpose. A table of "this
# repo keeps its frontend at app/, that one at apps/desktop/" is a thing that
# drifts silently. Instead: find every package.json that actually declares the
# dependency, and for each, walk up to the nearest lockfile to find the install
# root. That covers the standalone app/ repos, the pnpm workspaces
# (app-registry, apps), and anything added later, without being told about any of
# them. A workspace that resolves its versions through a pnpm CATALOG declares
# them nowhere near a package.json, so that is handled separately below.

find_lock_root() {
  local d="$1"
  while :; do
    if [ -f "$d/pnpm-lock.yaml" ]; then printf '%s\n' "$d"; return 0; fi
    if [ "$d" = "$DIR" ] || [ "$d" = "/" ]; then return 1; fi
    d=$(dirname "$d")
  done
}

# A pnpm CATALOG is the npm half of what [workspace.dependencies] is to cargo,
# and calimero-network/apps uses it: every app writes
#
#     "@calimero-network/mero-js": "catalog:"
#
# and the real range lives once, in pnpm-workspace.yaml. Rewriting package.json
# there changes nothing, and — worse — the literal string "catalog:" carries no
# digits, so the numeric guard below skips it and the run reports "everything is
# already at the requested version" and exits 4. A repository that silently
# stops receiving bumps while reporting success is the exact failure the exit
# codes exist to prevent, so the catalog is handled first and explicitly.
#
# Every catalog is its own version line. calimero-network/apps keeps the v1
# mero-js in the default `catalog:` and the 1.0 one in `catalogs.component`,
# which `"catalog:component"` resolves through. Reading only the first match
# took the v1 line for the whole repository: mero-js 29.7.0 was judged against
# 26.11.0, skipped as a major, and the 1.0 line it belonged to was never moved
# (apps#765). So each catalog is found, judged and rewritten on its own.
#
# Catalog entries are recognised only inside `catalog:` and `catalogs:`;
# `overrides:` and the like are maps too, and are not ours to move.

# The catalogs that carry a package, one per line: "<catalog>\t<version>".
# <catalog> is "default" for `catalog:` and the name for `catalogs.<name>`.
catalog_entries() {
  NAME="$1" perl -ne '
    next if /^\s*(#|$)/;
    if (/^(\S[^:]*):\s*(#.*)?$/) {
      $sec = $1; $sec =~ s/^["\x27]|["\x27]$//g; $cat = ""; $ind = -1; next;
    }
    if (/^\S/) { $sec = ""; next; }
    if ($sec eq "catalogs" && /^(\s+)["\x27]?([^"\x27:]+)["\x27]?:\s*(#.*)?$/
        && ($ind < 0 || length($1) <= $ind)) {
      $ind = length($1); $cat = $2; next;
    }
    my $c = $sec eq "catalog" ? "default" : ($sec eq "catalogs" && $cat ne "") ? $cat : next;
    if (m{^\s*["\x27]?\Q$ENV{NAME}\E["\x27]?\s*:\s*["\x27]?([^"\x27\s#]+)}) {
      print "$c\t$1\t" . (/#\s*fleet-bump:\s*hold\b/ ? "hold" : "") . "\n";
    }
  ' "$2"
}

# How a catalog is written in a package.json, for notes and reports.
catalog_label() {
  if [ "$1" = default ]; then printf 'catalog:\n'; else printf 'catalog:%s\n' "$1"; fi
}

# Rewrite one package in one catalog. Echoes the outcome as a single word so the
# caller can account for it: changed / same / major / opaque.
catalog_bump() {
  local name="$1" ver="$2" ws="$3" cat="$4" current="$5"

  local prefix current_digits current_major
  prefix=$(printf '%s' "$current" | sed 's/[0-9].*$//')
  current_digits=$(printf '%s' "$current" | sed 's/^[^0-9]*//')
  current_major="${current_digits%%.*}"

  case "$current_major" in
    ''|*[!0-9]*) printf 'opaque\n'; return 0 ;;
  esac

  if [ "$current" = "$prefix$ver" ]; then printf 'same\n'; return 0; fi

  if [ "$current_major" != "${ver%%.*}" ] && [ "$ALLOW_MAJOR" -eq 0 ]; then
    printf 'major\n'; return 0
  fi

  # The same section walk as catalog_entries, rewriting only inside $cat.
  NAME="$name" VAL="$prefix$ver" CAT="$cat" perl -i -pe '
    unless (/^\s*(#|$)/) {
      if (/^(\S[^:]*):\s*(#.*)?$/) {
        $sec = $1; $sec =~ s/^["\x27]|["\x27]$//g; $cat = ""; $ind = -1;
      } elsif (/^\S/) {
        $sec = "";
      } elsif ($sec eq "catalogs" && /^(\s+)["\x27]?([^"\x27:]+)["\x27]?:\s*(#.*)?$/
               && ($ind < 0 || length($1) <= $ind)) {
        $ind = length($1); $cat = $2;
      } else {
        my $c = $sec eq "catalog" ? "default" : ($sec eq "catalogs" && $cat ne "") ? $cat : "";
        if ($c ne "" && $c eq $ENV{CAT}) {
          s{^(\s*(["\x27]?)\Q$ENV{NAME}\E\2\s*:\s*)(["\x27]?)[^"\x27\s#]+\3(\s*(?:#.*)?)$}{$1$3$ENV{VAL}$3$4};
        }
      }
    }
  ' "$ws"

  local now
  now=$(catalog_entries "$name" "$ws" | awk -F'\t' -v c="$cat" '$1 == c { print $2; exit }')
  [ "$now" = "$prefix$ver" ] || die "pnpm-workspace.yaml: $name in $(catalog_label "$cat") is '$now' after the rewrite, expected '$prefix$ver'"

  printf 'changed\n'
}

# The versions a package.json declares for a package, one per distinct value,
# leaving out peerDependencies: a peer range is a compatibility floor the
# package states for its consumers, not a pin a release moves. apps#765 bumped
# connect's `>=29.3.0` to `>=29.7.0`, which narrowed what it accepts for no
# reason.
manifest_versions_of() {
  NAME="$1" perl -0777 -ne '
    my @peer;
    while (/"peerDependencies"\s*:\s*\{[^{}]*\}/g) { push @peer, [$-[0], $+[0]] }
    my %seen;
    while (/"\Q$ENV{NAME}\E"\s*:\s*"([^"]*)"/g) {
      my $at = $-[0];
      next if grep { $at >= $_->[0] && $at < $_->[1] } @peer;
      print "$1\n" unless $seen{$1}++;
    }
  ' "$2"
}

# Rewrite every declaration of a package whose value is exactly OLD, outside
# peerDependencies. Only that value: a manifest that also writes
# "catalog:component" for the same package keeps it.
manifest_rewrite() {
  NAME="$1" OLD="$2" VAL="$3" perl -0777 -i -pe '
    my @peer;
    while (/"peerDependencies"\s*:\s*\{[^{}]*\}/g) { push @peer, [$-[0], $+[0]] }
    s{("\Q$ENV{NAME}\E"\s*:\s*")\Q$ENV{OLD}\E(")}{
      my $at = $-[0];
      (grep { $at >= $_->[0] && $at < $_->[1] } @peer) ? $& : "$1$ENV{VAL}$2"
    }ge;
  ' "$4"
}

bump_npm() {
  [ -n "$PKGS" ] || die "--surface npm needs at least one --pkg name=version"

  local manifests
  manifests=$(find "$DIR" -name package.json \
    -not -path '*/node_modules/*' -not -path '*/.git/*' | sort)
  [ -n "$manifests" ] || { note "no package.json anywhere — nothing to bump"; exit 3; }

  local changed_manifests=""
  local touched=0
  local applicable=0
  local skipped_major=""
  local catalog_changed=0

  local workspace_yaml="$DIR/pnpm-workspace.yaml"
  [ -f "$workspace_yaml" ] || workspace_yaml=""

  for spec in $PKGS; do
    local name="${spec%%=*}"
    local ver="${spec#*=}"
    [ -n "$name" ] && [ -n "$ver" ] && [ "$name" != "$ver" ] \
      || die "--pkg expects name=version, got '$spec'"

    local new_major="${ver%%.*}"

    if [ -n "$workspace_yaml" ]; then
      local cat current_cat hold verdict label
      while IFS="$(printf '\t')" read -r cat current_cat hold; do
        [ -n "${cat:-}" ] || continue
        label=$(catalog_label "$cat")
        # `# fleet-bump: hold` on the entry's line: a pin kept on purpose (apps'
        # conformance 0.x rig stays on mero-js 26 / mero-react 10), which
        # --allow-major would otherwise move onto the release's line.
        if [ "${hold:-}" = hold ]; then
          applicable=1
          note "pnpm-workspace.yaml ($label): $name $current_cat is held (# fleet-bump: hold) — skipped"
          continue
        fi
        verdict=$(catalog_bump "$name" "$ver" "$workspace_yaml" "$cat" "$current_cat")
        case "$verdict" in
          changed)
            applicable=1
            touched=$((touched + 1))
            catalog_changed=1
            record_change "pnpm-workspace.yaml"
            note "pnpm-workspace.yaml ($label): $name $current_cat -> $ver"
            record_major "pnpm-workspace.yaml ($label) $name" "$current_cat" "$ver" ;;
          same)
            applicable=1
            note "pnpm-workspace.yaml ($label): $name already $ver" ;;
          major)
            applicable=1
            note "pnpm-workspace.yaml ($label): $name $current_cat crosses a major to $ver — skipped (use --allow-major)"
            skipped_major="$skipped_major $name:$current_cat->$ver($label)" ;;
          opaque)
            note "pnpm-workspace.yaml ($label): $name is '$current_cat', not a version this script will interpret — skipped" ;;
        esac
      done <<EOF
$(catalog_entries "$name" "$workspace_yaml")
EOF
    fi

    printf '%s\n' "$manifests" | while IFS= read -r m; do
      [ -n "$m" ] || continue
      manifest_versions_of "$name" "$m" | while IFS= read -r current; do
        [ -n "$current" ] || continue
        printf '%s\t%s\t%s\n' "$m" "$current" "$ver"
      done
    done > "$TMPDIR_RUN/hits.$$"

    while IFS="$(printf '\t')" read -r m current _; do
      [ -n "${m:-}" ] || continue
      applicable=1

      local rel="${m#$DIR/}"

      if [ "$current" = "$ver" ]; then
        note "$rel: $name already $ver"
        continue
      fi

      # Keep the repo's range operator: rewriting "^1.4.0" as "1.5.1" converts a
      # tracking range into a hard pin.
      local prefix
      prefix=$(printf '%s' "$current" | sed 's/[0-9].*$//')
      local current_digits
      current_digits=$(printf '%s' "$current" | sed 's/^[^0-9]*//')
      local current_major="${current_digits%%.*}"

      case "$current" in
        catalog:*|workspace:*)
          # The version lives in pnpm-workspace.yaml and was handled above.
          continue ;;
      esac

      case "$current_major" in
        ''|*[!0-9]*)
          note "$rel: $name is '$current', which this script will not try to interpret — skipped"
          continue ;;
      esac

      # A major jump is a migration, not a bump - report and move on.
      # --allow-major is for a deliberate migration.
      if [ "$current_major" != "$new_major" ] && [ "$ALLOW_MAJOR" -eq 0 ]; then
        note "$rel: $name $current -> $ver crosses a major — skipped (use --allow-major)"
        skipped_major="$skipped_major $name:$current->$ver"
        continue
      fi

      manifest_rewrite "$name" "$current" "$prefix$ver" "$m"
      note "$rel: $name $current -> $prefix$ver"
      record_major "$rel $name" "$current" "$ver"
      record_change "$rel"
      touched=$((touched + 1))
      case " $changed_manifests " in
        *" $m "*) ;;
        *) changed_manifests="$changed_manifests $m" ;;
      esac
    done < "$TMPDIR_RUN/hits.$$"
    rm -f "$TMPDIR_RUN/hits.$$"
  done

  if [ "$applicable" -eq 0 ]; then
    note "no package.json declares any of the requested packages"
    exit 3
  fi

  if [ "$touched" -eq 0 ]; then
    if [ -n "$skipped_major" ]; then
      note "every candidate was a major jump:$skipped_major"
      exit 4
    fi
    note "everything is already at the requested version"
    exit 4
  fi

  if [ "$NO_LOCK" -eq 1 ]; then
    note "skipping lockfile refresh (--no-lock)"
    return 0
  fi

  command -v pnpm >/dev/null 2>&1 || die "pnpm is not installed; re-run with --no-lock to edit manifests only"

  local roots=""
  if [ "$catalog_changed" -eq 1 ]; then
    roots=" $DIR"
  fi
  for m in $changed_manifests; do
    local root
    if root=$(find_lock_root "$(dirname "$m")"); then
      case " $roots " in
        *" $root "*) ;;
        *) roots="$roots $root" ;;
      esac
    else
      note "WARNING: no pnpm-lock.yaml above ${m#$DIR/} — its lockfile will not be refreshed"
    fi
  done

  for root in $roots; do
    # $DIR is absolute, so a nested root strips to "app", "apps/desktop", and so
    # on. A root that IS $DIR — the repository that keeps its lockfile at the top
    # level — strips to itself, because there is no "$DIR/" prefix to remove. The
    # recorded path then stayed absolute, and `git add --pathspec-from-file`,
    # which reads paths as repository-relative, failed the whole bump with
    #
    #   fatal: pathspec 'home/runner/work/.../pnpm-lock.yaml' did not match any files
    #
    # app-registry and the apps monorepo are both shaped that way.
    local rel="${root#$DIR}"; rel="${rel#/}"
    local lock="${rel:+$rel/}pnpm-lock.yaml"

    note "refreshing $lock"
    # Captured but replayed in full on failure: pnpm's diagnostics (e.g.
    # ERR_PNPM_NO_MATCHING_VERSION) go to stdout and must stay visible.
    if ! ( cd "$root" && pnpm install --lockfile-only --ignore-scripts ) \
        > "$TMPDIR_RUN/pnpm.log" 2>&1; then
      note "pnpm failed refreshing $lock:"
      sed 's/^/      /' "$TMPDIR_RUN/pnpm.log" >&2
      die "lockfile refresh failed for $lock"
    fi
    record_change "$lock"
  done
}

# ---------------------------------------------------------------------------
# mobile
# ---------------------------------------------------------------------------
#
# The native apps take the SDKs core publishes with each release: Swift from
# this repository's tag (the root Package.swift), Kotlin from Maven Central as
# network.calimero:mero-kotlin(-compose,-testkit). Four kinds of file hold the
# version, and they are found by what they pin, not by where they sit:
#
#   project.yml        XcodeGen: a `packages:` entry whose url is core, with
#                      `exactVersion: <ver>`
#   Package.swift      .package(url: ".../core", exact: "<ver>"), one line or
#                      several
#   Package.resolved   the pin whose location is core: its `revision` is the
#                      tag's commit and its `version` the tag. It follows the
#                      Package.swift beside it, so a held manifest keeps its pin
#   libs.versions.toml the [versions] key that the mero-kotlin entries'
#                      `version.ref` names (or an inline `version`)
#
# A pin pointing anywhere else (the archived swift-sdk, a fork) is not this
# release's to move and is left alone. `fleet-bump: hold` on a line keeps it,
# behind `#` or `//`, as the npm catalog's hold does.
#
# Package.resolved may carry an `originHash` (format 3): a hash of the
# manifest's requirements, which the new `exact:` no longer matches. SwiftPM
# treats a missing hash as "resolve and check the pins", so the line is
# dropped rather than left stale; the next resolve writes it back.

CORE_GIT_RE='https://github\.com/calimero-network/core(?:\.git)?'
MOBILE_HOLD_RE='(?:#|//)\s*fleet-bump:\s*hold\b'

mobile_files() {
  ( cd "$DIR" && find . \( -name .git -o -name node_modules -o -name .build \
      -o -name build -o -name DerivedData -o -name .sdk -o -name .gradle \) -prune \
      -o -type f \( -name project.yml -o -name Package.swift \
      -o -name Package.resolved -o -name libs.versions.toml \) -print ) \
    | sed 's|^\./||' | sort
}

# One pass over one file. Prints `<line>\t<current>\t<hold|>` for every core
# pin it recognises and, with WRITE=1, rewrites the unheld ones to $NEW in
# place. For Package.resolved, REV is the commit and FOLLOW the version the
# sibling manifest asks for (empty: none beside it, so the release's).
mobile_scan() {
  local kind="$1" f="$2"
  KIND="$kind" CORE="$CORE_GIT_RE" HOLD="$MOBILE_HOLD_RE" perl -e '
    my ($kind, $core, $hold) = @ENV{qw(KIND CORE HOLD)};
    my ($new, $rev, $write) = ($ENV{NEW} // "", $ENV{REV} // "", $ENV{WRITE} // 0);
    my $f = shift; local $/; open my $fh, "<", $f or die "$f: $!"; my $s = <$fh>; close $fh;
    my @out; my $o = $s;
    my $lineof = sub { 1 + (substr($s, 0, $_[0]) =~ tr/\n//) };

    if ($kind eq "xcodegen") {
      # A url line naming core, then exactVersion at the same indent before the
      # entry ends (a line indented less than the url).
      my @l = split /(?<=\n)/, $s; my ($ind, $held);
      for my $i (0..$#l) {
        my $t = $l[$i];
        if ($t =~ m{^(\s*)url:\s*["\x27]?$core["\x27]?\s*(?:#.*)?$}) {
          $ind = length $1; $held = ($t =~ /$hold/) ? 1 : 0; next;
        }
        next unless defined $ind;
        next if $t =~ /^\s*(#.*)?$/;
        $t =~ /^(\s*)/; if (length($1) < $ind) { undef $ind; next }
        if ($t =~ m{^(\s*exactVersion:\s*["\x27]?)([^"\x27\s#]+)}) {
          my $v = $2;
          my $h = ($held || $t =~ /$hold/) ? "hold" : "";
          push @out, ($i + 1) . "\t$v\t$h";
          $l[$i] =~ s{^(\s*exactVersion:\s*["\x27]?)[^"\x27\s#]+}{$1$new} if $write && !$h;
          undef $ind;
        }
      }
      $s = join "", @l;
    }
    elsif ($kind eq "swiftpm") {
      my @hits;
      while ($s =~ m{\.package\(\s*url:\s*"$core"\s*,\s*exact:\s*"([^"]+)"[^\n]*}g) {
        my ($v, $start, $vs, $end) = ($1, $-[0], $-[1], $+[0]);
        my $h = (substr($s, $start, $end - $start) =~ /$hold/) ? "hold" : "";
        push @out, $lineof->($vs) . "\t$v\t$h";
        push @hits, [$vs, length $v] if $write && !$h;
      }
      substr($s, $_->[0], $_->[1]) = $new for reverse @hits;
    }
    elsif ($kind eq "resolved") {
      my $want = $ENV{FOLLOW} ne "" ? $ENV{FOLLOW} : $new;
      my @hits;
      while ($s =~ m{"location"\s*:\s*"$core"\s*,\s*"state"\s*:\s*\{\s*"revision"\s*:\s*"([0-9a-f]*)"\s*,\s*"version"\s*:\s*"([^"]+)"}g) {
        my ($r, $v, $rs, $vs) = ($1, $2, $-[1], $-[2]);
        my $h = $want ne $new ? "hold" : "";
        push @out, $lineof->($vs) . "\t$v\t$h";
        push @hits, [$rs, length $r, $vs, length $v] if $write && !$h;
      }
      for (reverse @hits) {
        substr($s, $_->[2], $_->[3]) = $new;
        substr($s, $_->[0], $_->[1]) = $rev;
      }
      $s =~ s{^\s*"originHash"\s*:\s*"[^"]*",\n}{}m if $write && @hits;
    }
    elsif ($kind eq "gradle") {
      # The keys the mero-kotlin entries take their version from.
      my (%keys, @hits);
      while ($s =~ m{^[^#\n]*module\s*=\s*"network\.calimero:mero-kotlin(?:-compose|-testkit)?"[^\n]*$}mg) {
        my $e = $&; my $es = $-[0];
        if ($e =~ m{version\.ref\s*=\s*"([^"]+)"}) { $keys{$1} = 1 }
        elsif ($e =~ m{\bversion\s*=\s*"([^"]+)"}) {
          my ($v, $vs) = ($1, $es + $-[1]);
          my $h = $e =~ /$hold/ ? "hold" : "";
          push @out, $lineof->($vs) . "\t$v\t$h";
          push @hits, [$vs, length $v] if $write && !$h;
        }
      }
      if (%keys && $s =~ m{^\[versions\]\s*$}m) {
        my $from = $+[0];
        my $rest = substr($s, $from);
        my $to = $rest =~ m{^\[}m ? $from + $-[0] : length $s;
        my $sect = substr($s, $from, $to - $from);
        for my $k (sort keys %keys) {
          if ($sect =~ m{^[ \t]*\Q$k\E[ \t]*=[ \t]*"([^"]+)"[^\n]*}m) {
            my ($v, $vs, $line) = ($1, $from + $-[1], $&);
            my $h = $line =~ /$hold/ ? "hold" : "";
            push @out, $lineof->($vs) . "\t$v\t$h";
            push @hits, [$vs, length $v] if $write && !$h;
          }
        }
      }
      substr($s, $_->[0], $_->[1]) = $new for sort { $b->[0] <=> $a->[0] } @hits;
    }
    print "$_\n" for @out;
    if ($write && $s ne $o) { open my $w, ">", $f or die "$f: $!"; print $w $s; close $w }
  ' "$f"
}

mobile_kind() {
  case "$1" in
    */project.yml|project.yml) printf 'xcodegen' ;;
    */Package.swift|Package.swift) printf 'swiftpm' ;;
    */Package.resolved|Package.resolved) printf 'resolved' ;;
    *) printf 'gradle' ;;
  esac
}

# The version the Package.swift beside a Package.resolved asks core for, once
# this run has rewritten it. Empty when there is none.
mobile_follow() {
  local man
  man="$(dirname "$DIR/$1")/Package.swift"
  [ -f "$man" ] || return 0
  mobile_scan swiftpm "$man" | head -1 | cut -f2
}

bump_mobile() {
  local files f kind rows row cur held line
  local applicable=0 touched=0 rev=""
  files=$(mobile_files)
  [ -n "$files" ] || { note "no project.yml, Package.swift or libs.versions.toml — no native app here"; exit 3; }

  head_note "mobile: Swift and Kotlin SDK pins -> $VERSION"

  # Manifests before lockfiles: a Package.resolved follows the Package.swift
  # beside it, as rewritten.
  for pass in manifests resolved; do
    for f in $files; do
      kind=$(mobile_kind "$f")
      case "$pass:$kind" in
        manifests:resolved|resolved:xcodegen|resolved:swiftpm|resolved:gradle) continue ;;
      esac

      local follow=""
      if [ "$kind" = resolved ]; then
        follow=$(mobile_follow "$f")
      fi
      rows=$(NEW="$VERSION" FOLLOW="$follow" mobile_scan "$kind" "$DIR/$f")
      [ -n "$rows" ] || continue
      applicable=1

      local moving=0
      while IFS="$(printf '\t')" read -r line cur held; do
        if [ "$held" = hold ]; then
          if [ "$kind" = resolved ]; then
            note "$f:$line: core $cur follows its Package.swift (${follow}) — left"
          else
            note "$f:$line: core $cur is held (fleet-bump: hold) — skipped"
          fi
        elif [ "$cur" != "$VERSION" ] || [ "$kind" = resolved ]; then
          moving=1
          # A lockfile follows its manifest, already recorded.
          [ "$kind" = resolved ] || record_major "$f:$line" "$cur"
        fi
      done <<EOF
$rows
EOF
      [ "$moving" -eq 1 ] || continue

      if [ "$kind" = resolved ]; then
        if [ -z "$rev" ]; then
          rev=$(release_commit)
          if [ "${#rev}" -ne 40 ]; then
            [ "$NO_LOCK" -eq 1 ] && { note "$f: the release's commit is unknown — pin left (--no-lock)"; continue; }
            die "cannot resolve core's $VERSION tag to a commit for $f"
          fi
        fi
        # Already at this tag and commit: nothing to write.
        if ! printf '%s\n' "$rows" | awk -F'\t' -v v="$VERSION" '$3 != "hold" && $2 != v' | grep -q . \
            && grep -q "\"revision\" *: *\"$rev\"" "$DIR/$f"; then
          continue
        fi
      fi

      NEW="$VERSION" REV="$rev" FOLLOW="$follow" WRITE=1 mobile_scan "$kind" "$DIR/$f" >/dev/null

      # Re-read: every unheld pin must now say the release, and a lockfile pin
      # the release's commit.
      rows=$(NEW="$VERSION" FOLLOW="$follow" mobile_scan "$kind" "$DIR/$f")
      while IFS="$(printf '\t')" read -r line cur held; do
        [ "$held" = hold ] && continue
        [ "$cur" = "$VERSION" ] || die "$f:$line still pins core $cur after the rewrite"
      done <<EOF
$rows
EOF
      if [ "$kind" = resolved ]; then
        grep -q "\"revision\" *: *\"$rev\"" "$DIR/$f" || die "$f did not take the release's commit $rev"
      fi
      note "$f: core -> $VERSION"
      record_change "$f"
      touched=$((touched + 1))
    done
  done

  if [ "$applicable" -eq 0 ]; then
    note "no native project here pins core's Swift or Kotlin SDK"
    exit 3
  fi
  if [ "$touched" -eq 0 ]; then
    note "every mobile pin is already at $VERSION (or held)"
    exit 4
  fi
}

# The apps release line's mobile set: pins/staging/mobile.toml, one version, the
# candidate the native apps take next (apps' scripts/pins.py leaves the native
# files out of pins.toml, so they have this file instead). A cut writes the
# release there and leaves the native pins at production's; a promotion refuses
# unless the file names the promoted version, then rewrites the native pins to it
# as bump_mobile does. A version older than a native pin is refused: a rollback
# is a revert pull request.
MOBILE_STAGE="pins/staging/mobile.toml"

staged_mobile_version() {
  [ -f "$DIR/$MOBILE_STAGE" ] || return 0
  sed -n 's/^version *= *"\([^"]*\)".*$/\1/p' "$DIR/$MOBILE_STAGE" | head -1
}

# The unheld core pins of every native manifest, `<file>:<line>\t<version>` per
# line (a Package.resolved follows its manifest, so it is not read here).
mobile_manifest_pins() {
  local f kind
  for f in $(mobile_files); do
    kind=$(mobile_kind "$f")
    [ "$kind" != resolved ] || continue
    NEW="$VERSION" FOLLOW="" mobile_scan "$kind" "$DIR/$f" \
      | awk -F'\t' -v f="$f" '$3 != "hold" { print f ":" $1 "\t" $2 }'
  done
}

stage_mobile() {
  local pins staged
  pins=$(mobile_manifest_pins)
  [ -n "$pins" ] || { note "no native project here pins core's Swift or Kotlin SDK (or every pin is held)"; exit 3; }
  staged=$(staged_mobile_version)
  head_note "mobile (pins/staging): ${staged:-nothing staged} -> $VERSION"
  if [ "$staged" = "$VERSION" ]; then
    note "$MOBILE_STAGE already stages $VERSION"
    exit 4
  fi
  [ -z "$staged" ] || record_major "$MOBILE_STAGE version" "$staged"
  note "the native pins stay at production's; $MOBILE_STAGE takes $VERSION"
  if [ "$DRY_RUN" -eq 1 ]; then
    note "--dry-run: $MOBILE_STAGE would read version = \"$VERSION\""
    return 0
  fi
  if [ -n "$staged" ]; then
    NEW="$VERSION" perl -pi -e 's/^(version\s*=\s*")[^"]*(")/$1$ENV{NEW}$2/' "$DIR/$MOBILE_STAGE"
  else
    mkdir -p "$(dirname "$DIR/$MOBILE_STAGE")"
    {
      echo "# The core release the native apps (Swift and Kotlin SDK pins) take next: the"
      echo "# candidate staging tests. core's fleet-bump writes it on a cut; main's native"
      echo "# pins move to it only at promotion (bump-fleet.sh --mode promotion --surface"
      echo "# mobile), so a store build never takes a candidate."
      echo "version = \"$VERSION\""
    } > "$DIR/$MOBILE_STAGE"
  fi
  [ "$(staged_mobile_version)" = "$VERSION" ] || die "$MOBILE_STAGE does not read back as $VERSION"
  record_change "$MOBILE_STAGE"
}

promote_mobile() {
  local staged row cur
  staged=$(staged_mobile_version)
  [ -n "$staged" ] || die "--mode promotion: $MOBILE_STAGE is missing, so no mobile candidate is staged; nothing written"
  [ "$staged" = "$VERSION" ] \
    || die "--mode promotion: $MOBILE_STAGE stages $staged, not $VERSION; only the staged candidate is promoted; nothing written"
  while IFS="$(printf '\t')" read -r row cur; do
    [ -n "$row" ] || continue
    if version_after "$cur" "$VERSION"; then
      die "--mode promotion: $row pins core $cur, newer than $VERSION; a promotion only moves forward (a rollback is a revert pull request); nothing written"
    fi
  done <<PINS
$(mobile_manifest_pins)
PINS
  head_note "mobile promotion: the native pins take the staged $VERSION"
  bump_mobile
}

# The apps release line: a checkout with pins/staging/pins.toml. A cut moves the
# candidate set there, not main's pins; a promotion copies that set onto main
# as staging tested it, then regenerates what is generated from it. Before the
# release line lands, both modes fall back to the rewrite below, with a warning.
RELEASE_LINE=0
if [ "$SURFACE" = cargo ] || [ "$SURFACE" = npm ]; then
  if [ -f "$DIR/pins/staging/pins.toml" ]; then
    RELEASE_LINE=1
  elif [ -f "$DIR/Cargo.toml" ] && grep -q '^\[workspace\.metadata\.mero-apps\]' "$DIR/Cargo.toml"; then
    printf '::warning::%s\n' "--mode $MODE: this apps checkout has no pins/staging/pins.toml (its release line has not landed), so the $MODE rewrites main's committed pins as before" >&2
  fi
fi
# Everything a promotion writes is put back with `git checkout`, so it starts
# from a tree with no tracked changes (a CI checkout always is).
if [ "$RELEASE_LINE" -eq 1 ] && [ "$MODE" = promotion ] && [ "$DRY_RUN" -eq 0 ] \
    && ! ( cd "$DIR" && git diff --quiet HEAD -- ); then
  die "--mode promotion refuses to run: '$DIR' has uncommitted changes to tracked files, and a failed promotion restores by checking out"
fi
SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd -P)

# fleet-pins.py does the pin work (see its header); this adds what only this
# script knows how to do: the promoted release's ABIs and clients, and the
# report of core pins left in the tree.
release_line() {
  local code=0 p
  set -- --mode "$MODE" --surface "$SURFACE" --dir "$DIR"
  [ -z "$VERSION" ] || set -- "$@" --version "$VERSION"
  for p in $PKGS; do set -- "$@" --pkg "$p"; done
  [ "$NO_LOCK" -eq 0 ] || set -- "$@" --no-lock
  [ "$DRY_RUN" -eq 0 ] || set -- "$@" --dry-run
  : > "$TMPDIR_RUN/fleet-pins.changed"
  CHANGED_FILES_OUT="$TMPDIR_RUN/fleet-pins.changed" UNCLAIMED_OUT="$TMPDIR_RUN/fleet-pins.unclaimed" \
    python3 "$SCRIPT_DIR/fleet-pins.py" "$@" || code=$?
  # 1, 3 and 4 are fleet-pins.py's verdict, which is this script's contract too.
  [ "$code" -eq 0 ] || exit "$code"
  while IFS= read -r p; do
    [ -n "$p" ] && record_change "$p"
  done < "$TMPDIR_RUN/fleet-pins.changed"
  # The staged pins fleet-pins.py moved: each value it took out of
  # pins/staging/pins.toml, against the release it moved to.
  local moved key old
  moved=$(cd "$DIR" && git diff -U0 -- pins/staging/pins.toml 2>/dev/null \
    | perl -ne 'print "$1\t$2\n" if /^-\s*([^#=\s][^=]*?)\s*=\s*"([^"]+)"/' || true)
  while IFS="$(printf '\t')" read -r key old; do
    [ -n "${key:-}" ] || continue
    record_major "pins/staging/pins.toml $key" "$old"
  done <<MOVED
$moved
MOVED

  if [ "$MODE" = promotion ] && [ "$DRY_RUN" -eq 0 ]; then
    promote_regenerate
  fi

  # The same report as every other repository, over the files no pin set owns:
  # after a cut main's pins are production's on purpose, and pins/staging/ is
  # the candidate on purpose, so neither is a leftover.
  UNCLAIMED_SKIP='^pins/'
  [ "$MODE" = promotion ] \
    || UNCLAIMED_SKIP='^(pins/|Cargo\.toml$|apps/.+/logic/Cargo\.toml$|\.github/actions/install-cargo-mero/|scripts/install-meroctl\.sh$|pnpm-workspace\.yaml$)'
  report_unclaimed
  if [ -s "$TMPDIR_RUN/fleet-pins.unclaimed" ] && [ -n "${UNCLAIMED_OUT:-}" ]; then
    { cat "$TMPDIR_RUN/fleet-pins.unclaimed"; [ -s "$UNCLAIMED_OUT" ] && { echo; cat "$UNCLAIMED_OUT"; }; } > "$TMPDIR_RUN/unclaimed.all"
    cp "$TMPDIR_RUN/unclaimed.all" "$UNCLAIMED_OUT"
  fi
}

# After a promotion's copy (and its --check production): the committed ABIs and
# the web and mobile clients, regenerated with the promoted release's generator,
# exactly as a bump does (regenerate_clients). They build against the copied
# lockfiles; a lockfile that comes out different from its staged copy means
# something re-resolved, and fails the promotion like any other step. On any
# failure every file the promotion wrote is put back: nothing is half-done.
promote_regenerate() {
  local lock bad=""
  generator_installer || return 0
  regenerate_clients
  for lock in $(cd "$DIR/pins/staging" && find . -type f \( -name Cargo.lock -o -name pnpm-lock.yaml \) | sed 's#^\./##' | sort); do
    cmp -s "$DIR/pins/staging/$lock" "$DIR/$lock" || bad="$bad $lock"
  done
  if [ "$NO_CODEGEN" -eq 1 ]; then
    CODEGEN_PENDING=""
    note "--no-codegen: the ABIs and clients are not regenerated"
  fi
  if [ -n "$CODEGEN_PENDING" ] || [ -n "$bad" ]; then
    [ -z "$bad" ] || note "re-resolved during regeneration, so not the staged set:$bad"
    [ -z "$CODEGEN_PENDING" ] || printf '%s\n' "$CODEGEN_PENDING" | sed 's/^/  not regenerated: /' >&2
    ( cd "$DIR" && git checkout -- . )
    die "promotion of $VERSION failed while regenerating the ABIs and clients; every file it wrote is put back"
  fi
}

TMPDIR_RUN=$(mktemp -d)

# Revert on every exit path, not just the happy one: a dry run dying partway
# would leave the tree dirty and the clean-tree guard stuck.
cleanup() {
  status=$?
  rm -rf "$TMPDIR_RUN"
  if [ "$DRY_RUN" -eq 1 ]; then
    ( cd "$DIR" && git checkout -- . ) >/dev/null 2>&1 || true
  fi
  exit "$status"
}
trap cleanup EXIT

case "$SURFACE" in
  cargo)
    [ -n "$VERSION" ] || die "--surface cargo needs --version"
    if [ "$RELEASE_LINE" -eq 1 ]; then release_line; else bump_cargo; fi
    ;;
  npm)
    if [ "$RELEASE_LINE" -eq 1 ]; then release_line; else bump_npm; fi
    ;;
  tee)
    [ -n "$VERSION" ] || die "--surface tee needs --version"
    bump_tee
    ;;
  mobile)
    [ -n "$VERSION" ] || die "--surface mobile needs --version"
    if [ -f "$DIR/pins/staging/pins.toml" ]; then
      if [ "$MODE" = cut ]; then stage_mobile; else promote_mobile; fi
    else
      bump_mobile
    fi
    ;;
  *) die "--surface must be cargo, npm, tee or mobile (got '$SURFACE')" ;;
esac

# The majors crossed, for the pull request's title and label.
if [ -n "${MAJORS_OUT:-}" ]; then
  printf '%s' "$MAJORS" > "$MAJORS_OUT"
fi

# Hand the caller exactly the paths to stage; anything else the tooling left
# behind is reported, not committed.
if [ -n "${CHANGED_FILES_OUT:-}" ]; then
  : > "$CHANGED_FILES_OUT"
  for f in $CHANGED; do printf '%s\n' "$f" >> "$CHANGED_FILES_OUT"; done
fi

if [ "$DRY_RUN" -eq 1 ]; then
  head_note ""
  head_note "--dry-run: showing the diff, then reverting it"
  ( cd "$DIR" && git --no-pager diff --stat && echo && git --no-pager diff )
fi

exit 0
