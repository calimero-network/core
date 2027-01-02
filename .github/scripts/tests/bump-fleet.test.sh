#!/usr/bin/env bash
#
# Fixture tests for bump-fleet.sh. No runner, no token, no network.
#
#   bash .github/scripts/tests/bump-fleet.test.sh
#
# This exists because every defect this script has shipped was silent. The
# pnpm probe that died at exit 123 took out 7 of 12 consumers and read as
# "Process completed with exit code 123" with no hint of the cause; the
# absolute-path lockfile bug made three repositories sit out a release while
# the run looked fine. Both were reproducible in a directory of fixture files
# and neither was caught, because there was nowhere to put the fixture.
#
# The cases that matter are the ones where "nothing happened" and "this does not
# apply" have to stay distinguishable — exit 4 versus exit 3 — and the layouts
# where a plausible-looking rewrite silently edits the wrong file.

set -uo pipefail

HERE=$(cd "$(dirname "$0")" && pwd -P)
BUMP="$HERE/../bump-fleet.sh"
[ -f "$BUMP" ] || { echo "cannot find bump-fleet.sh next to the tests"; exit 1; }

PASS=0
FAIL=0
ROOT=$(mktemp -d)
trap 'rm -rf "$ROOT"' EXIT

# No network: a release's SHA256SUMS is never fetched. A case that needs one
# writes it and points this at it; everywhere else the release has none.
export RELEASE_SUMS_FILE="$ROOT/no-such-SHA256SUMS"
# Nor is a tag resolved to its commit: set and empty, it resolves to nothing.
export RELEASE_COMMIT=""

ok()   { PASS=$((PASS + 1)); printf '  ok    %s\n' "$1"; }
bad()  { FAIL=$((FAIL + 1)); printf '  FAIL  %s\n     %s\n' "$1" "$2"; }

# Each fixture is a real git checkout: --dry-run reverts by checking out, and
# refuses to run at all against a dirty tree.
mkfixture() {
  local d="$ROOT/$1"; mkdir -p "$d"; printf '%s\n' "$d"
}
commit() {
  ( cd "$1" && git init -q . && git add -A \
      && git -c user.email=t@t -c user.name=t commit -qm fixture )
}

expect_exit() {
  local want="$1" label="$2"; shift 2
  local out; out=$("$@" 2>&1); local got=$?
  if [ "$got" -eq "$want" ]; then ok "$label (exit $got)"
  else bad "$label" "expected exit $want, got $got: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-160)"; fi
}

# `-- "$pat"`, not `"$pat"`. A pattern that starts with a dash — asserting on
# `--tag 0.11.0-rc.2`, say — is otherwise read by grep as an option, and the
# assertion fails with "unrecognized option" for a rewrite that worked fine.
expect_file() {
  local f="$1" pat="$2" label="$3"
  if grep -qF -- "$pat" "$f" 2>/dev/null; then ok "$label"
  else bad "$label" "'$pat' not found in ${f##*/}"; fi
}

expect_absent() {
  local f="$1" pat="$2" label="$3"
  if grep -qF -- "$pat" "$f" 2>/dev/null; then bad "$label" "'$pat' is still present in ${f##*/}"
  else ok "$label"; fi
}

# ─────────────────────────────────────────────────────────────────────────────
echo "standalone app repository (logic/Cargo.toml)"
# ─────────────────────────────────────────────────────────────────────────────
D=$(mkfixture standalone); mkdir -p "$D/logic"
cat > "$D/logic/Cargo.toml" <<'EOF'
[dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }
calimero-storage = { git = "https://github.com/calimero-network/core.git", tag = "0.11.0-rc.1" }

[package.metadata.calimero]
min-runtime-version = "0.11.0-rc.1"
EOF
commit "$D"
expect_exit 0 "rewrites the pins" bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/logic/Cargo.toml" 'tag = "0.11.0-rc.2"' "  tag moved"
expect_file "$D/logic/Cargo.toml" 'min-runtime-version = "0.11.0-rc.2"' "  floor moved with it"
expect_absent "$D/logic/Cargo.toml" '0.11.0-rc.1' "  no stale tag left"
expect_exit 4 "second run is a no-op" bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock

# ─────────────────────────────────────────────────────────────────────────────
echo "workspace monorepo (apps/*/logic, one shared pin)"
# ─────────────────────────────────────────────────────────────────────────────
D=$(mkfixture workspace)
mkdir -p "$D/apps/one/logic/workflows/probes" "$D/apps/one/logic/workflows-parked" "$D/apps/two/logic" \
         "$D/.github/actions/install-cargo-mero"
cat > "$D/Cargo.toml" <<'EOF'
[workspace]
members = ["apps/*/logic"]

[workspace.dependencies]
calimero-sdk            = { git = "https://github.com/calimero-network/core.git", tag = "0.11.0-rc.1" }
calimero-storage        = { git = "https://github.com/calimero-network/core.git", tag = "0.11.0-rc.1" }

[workspace.metadata.mero-apps]
min-runtime-version = "0.11.0-rc.1"
merod-image = "ghcr.io/calimero-network/merod:0.11.0-rc.1"
EOF
for a in one two; do
cat > "$D/apps/$a/logic/Cargo.toml" <<'EOF'
[package.metadata.calimero]
package = "com.calimero.x"
min-runtime-version = "0.11.0-rc.1"
EOF
done
echo 'image: ghcr.io/calimero-network/merod:0.11.0-rc.1' > "$D/apps/one/logic/workflows/e2e.yml"
echo 'image: ghcr.io/calimero-network/merod:0.11.0-rc.1' > "$D/apps/one/logic/workflows/probes/smoke.yml"
echo 'image: ghcr.io/calimero-network/merod:0.11.0-rc.1' > "$D/apps/one/logic/workflows-parked/blocked.yml"
printf 'inputs:\n  version:\n    default: "0.11.0-rc.1"\n' > "$D/.github/actions/install-cargo-mero/action.yml"
commit "$D"

expect_exit 0 "rewrites the workspace" bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/Cargo.toml" 'tag = "0.11.0-rc.2"' "  workspace tag moved"
expect_file "$D/Cargo.toml" 'merod-image = "ghcr.io/calimero-network/merod:0.11.0-rc.2"' "  merod-image moved"
expect_file "$D/apps/one/logic/Cargo.toml" 'min-runtime-version = "0.11.0-rc.2"' "  app one's floor moved"
expect_file "$D/apps/two/logic/Cargo.toml" 'min-runtime-version = "0.11.0-rc.2"' "  app two's floor moved"
expect_file "$D/apps/one/logic/workflows/e2e.yml" 'merod:0.11.0-rc.2' "  scenario image moved"
# The repo's own checker globs one level and never sees probes/; drift there is
# invisible until a probe runs against a node two releases old.
expect_file "$D/apps/one/logic/workflows/probes/smoke.yml" 'merod:0.11.0-rc.2' "  probes/ scenario moved too"
# Parked scenarios are kept but not run by CI (mero-chat parks three). One left
# on an old image fails for THAT reason the day it is un-parked.
expect_file "$D/apps/one/logic/workflows-parked/blocked.yml" 'merod:0.11.0-rc.2' "  workflows-parked/ scenario moved too"
expect_file "$D/.github/actions/install-cargo-mero/action.yml" '"0.11.0-rc.2"' "  cargo-mero default moved"
expect_exit 4 "second run is a no-op" bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock

# An app whose floor trailed the tag is HEALED, not carried forward. This is the
# drift that started the rc.25 sweep: six repositories pinned one release with
# the floor still on the one before, each edited by hand by someone who moved
# the tag and forgot the floor.
printf '[package.metadata.calimero]\nmin-runtime-version = "0.9.9"\n' \
  > "$D/apps/two/logic/Cargo.toml"
expect_exit 0 "a drifted app is healed" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.3 --dir "$D" --no-lock
expect_file "$D/apps/two/logic/Cargo.toml" 'min-runtime-version = "0.11.0-rc.3"' "  drift healed"

# An app with no floor at all is a hard stop: check-app-metadata.sh rejects it,
# so opening the pull request would only spend a CI run to say so.
printf '[package.metadata.calimero]\npackage = "com.calimero.x"\n' \
  > "$D/apps/two/logic/Cargo.toml"
expect_exit 1 "an app with no floor stops the run" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.4 --dir "$D" --no-lock

# ─────────────────────────────────────────────────────────────────────────────
echo "monorepo toolchain pins (the ones no CI check covers)"
# ─────────────────────────────────────────────────────────────────────────────
#
# Every case below is a real file shape from calimero-network/apps, and every
# one of them was either drifting or a rewrite waiting to go wrong.
D=$(mkfixture toolchain)
mkdir -p "$D/apps/one/logic/workflows" "$D/apps/one/scripts" \
         "$D/apps/two/logic" "$D/apps/two/test/perf" \
         "$D/.github/actions/install-cargo-mero"
cat > "$D/Cargo.toml" <<'EOF'
[workspace]
members = ["apps/*/logic"]

[workspace.dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core.git", tag = "0.11.0-rc.1" }

[workspace.metadata.mero-apps]
min-runtime-version = "0.11.0-rc.1"
merod-image = "ghcr.io/calimero-network/merod:0.11.0-rc.1"
EOF
for a in one two; do
  printf '[package.metadata.calimero]\npackage = "com.calimero.%s"\nmin-runtime-version = "0.11.0-rc.1"\n' \
    "$a" > "$D/apps/$a/logic/Cargo.toml"
done
echo 'image: ghcr.io/calimero-network/merod:0.11.0-rc.1' > "$D/apps/one/logic/workflows/e2e.yml"

# The action declares a DECOY input first. "Rewrite the first default: in the
# file" was correct only by luck — install-cargo-mero happens to declare one
# input — and would silently move the wrong key the day a second was added.
cat > "$D/.github/actions/install-cargo-mero/action.yml" <<'EOF'
inputs:
  cache-key-suffix:
    description: decoy
    required: false
    default: "none"
  version:
    description: The core tag to install cargo-mero from.
    required: false
    default: "0.11.0-rc.1"
EOF

# A plain installer script: the tag is a variable default, and the file quotes
# `cargo install --list` OUTPUT in a comment. The output line pairs a tag with
# the commit it resolved to, so rewriting it would invent a tag/sha pair that
# never existed.
cat > "$D/apps/one/scripts/ensure-cargo-mero.sh" <<'EOF'
#!/usr/bin/env bash
CARGO_MERO_TAG="${CARGO_MERO_TAG:-0.11.0-rc.1}"
# Installed from https://github.com/calimero-network/core
#   cargo install --git https://github.com/calimero-network/core --tag 0.11.0-rc.1 cargo-mero
# cargo install --list prints:
#   cargo-mero v0.1.0 (https://github.com/calimero-network/core?tag=0.11.0-rc.1#c2e8ec3f):
EOF

# A Makefile naming the image twice, once WITHOUT the registry prefix. Both
# lines have to move or the echo describes an image the pull does not fetch.
cat > "$D/apps/one/Makefile" <<'EOF'
node:
	@echo "==> docker pull merod:0.11.0-rc.1"
	docker pull ghcr.io/calimero-network/merod:0.11.0-rc.1
EOF

# A bundle manifest assembled by hand rather than by cargo-mero, so its floor
# is not one check-app-metadata.sh reads.
cat > "$D/apps/one/logic/build-bundle.sh" <<'EOF'
#!/usr/bin/env bash
# built against https://github.com/calimero-network/core
cat > manifest.json <<JSON
{
  "minRuntimeVersion": "0.11.0-rc.1"
}
JSON
EOF

# An unrelated script with a VERSION= that is NOT a core pin. Nothing here may
# touch it; a bump that corrupts a neighbouring version is worse than a bump
# that misses one.
printf '#!/usr/bin/env bash\nVERSION="2.4.1"   # our own tool\n' \
  > "$D/apps/one/scripts/package-icons.sh"

# A checksum-pinned installer. Moving the version alone makes the download fail
# its own integrity check — a harder break than being a release stale. This
# release has no SHA256SUMS, so the checksums cannot move and nothing may.
cat > "$D/apps/two/scripts-setup-cargo-mero.sh" <<'EOF'
#!/usr/bin/env bash
# from https://github.com/calimero-network/core
RELEASE=0.11.0-rc.1
CHECKSUM_aarch64_apple_darwin=9c28ec40692669cbf2249c07afa824ab
EOF

# A recorded measurement: the scenario pins an old node and the document next
# to it reports numbers measured against that node.
echo 'image: ghcr.io/calimero-network/merod:0.10.0' > "$D/apps/two/test/perf/perf.yml"
printf '| merod image | `ghcr.io/calimero-network/merod:0.10.0` |\n' > "$D/apps/two/test/perf/PERF.md"
# Prose.
printf 'The image used by workflows is `ghcr.io/calimero-network/merod:0.9.0`.\n' > "$D/apps/two/README.md"
commit "$D"

UNCLAIMED="$ROOT/unclaimed.txt"
expect_exit 0 "rewrites the toolchain too" \
  env UNCLAIMED_OUT="$UNCLAIMED" bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock

A="$D/.github/actions/install-cargo-mero/action.yml"
expect_file "$A" 'default: "0.11.0-rc.2"' "  version input default moved"
expect_file "$A" 'default: "none"' "  the decoy input above it was NOT touched"

S="$D/apps/one/scripts/ensure-cargo-mero.sh"
expect_file "$S" 'CARGO_MERO_TAG:-0.11.0-rc.2' "  installer tag default moved"
expect_file "$S" '--tag 0.11.0-rc.2 cargo-mero' "  the cargo install line moved"
expect_file "$S" '?tag=0.11.0-rc.1#c2e8ec3f' "  quoted --list output left alone (tag/sha pair)"

M="$D/apps/one/Makefile"
expect_file "$M" 'docker pull merod:0.11.0-rc.2' "  short-form image in the echo moved"
expect_file "$M" 'merod:0.11.0-rc.2"' "  ...and agrees with the pull below it"
expect_absent "$M" '0.11.0-rc.1' "  no stale image left in the Makefile"

expect_file "$D/apps/one/logic/build-bundle.sh" '"minRuntimeVersion": "0.11.0-rc.2"' \
  "  hand-written manifest floor moved"
expect_file "$D/apps/one/scripts/package-icons.sh" 'VERSION="2.4.1"' \
  "  an unrelated VERSION= is not corrupted"

# The three groups the report exists to keep visible.
expect_file "$D/apps/two/scripts-setup-cargo-mero.sh" 'RELEASE=0.11.0-rc.1' \
  "  a checksum-pinned installer is NOT rewritten"
expect_file "$UNCLAIMED" 'scripts-setup-cargo-mero.sh' "  ...and is named in the report"
expect_file "$UNCLAIMED" 'shasum -a 256' "  ...with the command that refreshes it"
expect_file "$D/apps/two/test/perf/perf.yml" 'merod:0.10.0' \
  "  a recorded measurement is NOT rewritten"
expect_file "$UNCLAIMED" 'test/perf/perf.yml' "  ...and is named in the report"
expect_file "$D/apps/two/README.md" 'merod:0.9.0' "  prose is NOT rewritten"
expect_file "$UNCLAIMED" 'README.md' "  ...and is named in the report"
expect_absent "$UNCLAIMED" 'UNEXPLAINED' "  nothing is left unexplained"

# A pin in a place none of the reasons cover has to be LOUD, not absorbed. This
# is the guard on the report staying meaningful as the repo grows.
printf 'image: ghcr.io/calimero-network/merod:0.9.9\n' > "$D/apps/one/logic/stray.yml"
( cd "$D" && git add -A && git -c user.email=t@t -c user.name=t commit -qm stray )
expect_exit 0 "an unrecognised pin still lets the bump through" \
  env UNCLAIMED_OUT="$UNCLAIMED" bash "$BUMP" --surface cargo --version 0.11.0-rc.3 --dir "$D" --no-lock
expect_file "$UNCLAIMED" 'UNEXPLAINED' "  ...but is reported as unexplained"
expect_file "$UNCLAIMED" 'stray.yml' "  ...naming the file"

# ─────────────────────────────────────────────────────────────────────────────
echo "pnpm catalog (versions live in pnpm-workspace.yaml)"
# ─────────────────────────────────────────────────────────────────────────────
D=$(mkfixture catalog); mkdir -p "$D/apps/one/app"
cat > "$D/pnpm-workspace.yaml" <<'EOF'
packages:
  - "apps/*/app"

catalog:
  "@calimero-network/mero-js": ^13.2.5
  "@calimero-network/mero-ui": ^1.5.1
EOF
cat > "$D/apps/one/app/package.json" <<'EOF'
{
  "name": "one",
  "dependencies": {
    "@calimero-network/mero-js": "catalog:",
    "@calimero-network/mero-icons": "0.0.6"
  }
}
EOF
touch "$D/pnpm-lock.yaml"
commit "$D"

expect_exit 0 "bumps through the catalog" \
  bash "$BUMP" --surface npm --pkg @calimero-network/mero-js=13.2.9 --dir "$D" --no-lock
expect_file "$D/pnpm-workspace.yaml" '"@calimero-network/mero-js": ^13.2.9' "  catalog entry moved, ^ kept"
expect_file "$D/apps/one/app/package.json" '"@calimero-network/mero-js": "catalog:"' "  package.json left alone"
expect_exit 4 "second run is a no-op" \
  bash "$BUMP" --surface npm --pkg @calimero-network/mero-js=13.2.9 --dir "$D" --no-lock

# The regression this guards: "catalog:" has no digits, so the numeric guard
# skipped it and the run exited 4 — a repository silently receiving no bumps
# while reporting success.
expect_exit 0 "a literal version alongside the catalog still moves" \
  bash "$BUMP" --surface npm --pkg @calimero-network/mero-icons=0.0.7 --dir "$D" --no-lock
expect_file "$D/apps/one/app/package.json" '"@calimero-network/mero-icons": "0.0.7"' "  literal dep moved"

expect_exit 4 "a major is skipped by default" \
  bash "$BUMP" --surface npm --pkg @calimero-network/mero-js=15.0.0 --dir "$D" --no-lock
expect_exit 0 "--allow-major crosses it" \
  bash "$BUMP" --surface npm --pkg @calimero-network/mero-js=15.0.0 --dir "$D" --no-lock --allow-major
expect_exit 3 "a package nobody declares is 'not applicable'" \
  bash "$BUMP" --surface npm --pkg @calimero-network/nothing=1.0.0 --dir "$D" --no-lock

# ─────────────────────────────────────────────────────────────────────────────
echo "named pnpm catalogs (calimero-network/apps: a v1 line and a component line)"
# ─────────────────────────────────────────────────────────────────────────────
# apps keeps two mero-js lines: the default `catalog:` is the v1 line, and
# `catalogs.component` is the 1.0 line its component apps and packages/connect
# use. mero-js 29.7.0 then opened apps#765: only the default catalog was read
# (26.11.0, so 29.7.0 was "a major" and skipped), the component catalog was
# never moved, and `catalog:component` in connect was rewritten to the peer
# range ">=29.7.0" - off the catalog. The right bump was apps#766: one line in
# catalogs.component and the lockfile.
D=$(mkfixture named-catalogs); mkdir -p "$D/apps/v1/app" "$D/packages/connect"
cat > "$D/pnpm-workspace.yaml" <<'EOF'
packages:
  - "apps/*/app"
  - "packages/*"

catalog:
  # v1 line
  "@calimero-network/mero-js": 26.11.0
  typescript: ^5.6.0

catalogs:
  component:
    # 1.0 line
    "@calimero-network/mero-js": 29.6.0
EOF
cat > "$D/apps/v1/app/package.json" <<'EOF'
{
  "name": "v1",
  "dependencies": {
    "@calimero-network/mero-js": "catalog:"
  }
}
EOF
cat > "$D/packages/connect/package.json" <<'EOF'
{
  "name": "@calimero-apps/connect",
  "peerDependencies": {
    "@calimero-network/mero-js": ">=29.3.0"
  },
  "devDependencies": {
    "@calimero-network/mero-js": "catalog:component"
  }
}
EOF
touch "$D/pnpm-lock.yaml"
commit "$D"

OUT="$ROOT/named-catalogs.out"
CH="$ROOT/named-catalogs.changed"
CHANGED_FILES_OUT="$CH" bash "$BUMP" --surface npm --pkg @calimero-network/mero-js=29.7.0 \
  --dir "$D" --no-lock > "$OUT" 2>&1
expect_exit 0 "a release on the component line moves the component catalog" sh -c "exit $?"
expect_file "$D/pnpm-workspace.yaml" '"@calimero-network/mero-js": 29.7.0' "  catalogs.component moved to 29.7.0"
expect_file "$D/pnpm-workspace.yaml" '"@calimero-network/mero-js": 26.11.0' "  the default (v1) catalog is NOT moved"
expect_absent "$D/pnpm-workspace.yaml" '29.6.0' "  no stale component pin left"
expect_file "$OUT" '(catalog:): @calimero-network/mero-js 26.11.0 crosses a major' "  the skip names the default catalog it judged"
expect_absent "$OUT" '(catalog:component): @calimero-network/mero-js 29.6.0 crosses' "  ...and not the component catalog"
P="$D/packages/connect/package.json"
expect_file "$P" '"@calimero-network/mero-js": "catalog:component"' "  catalog:component specifier left alone"
expect_file "$P" '"@calimero-network/mero-js": ">=29.3.0"' "  peer range left alone"
expect_absent "$P" '29.7.0' "  connect's package.json carries no 29.7.0"
expect_file "$D/apps/v1/app/package.json" '"@calimero-network/mero-js": "catalog:"' "  v1 app's catalog: specifier left alone"
expect_file "$CH" 'pnpm-workspace.yaml' "  the workspace file is staged"
expect_absent "$CH" 'package.json' "  ...and no package.json is"
expect_exit 4 "second run is a no-op" \
  bash "$BUMP" --surface npm --pkg @calimero-network/mero-js=29.7.0 --dir "$D" --no-lock

# `# fleet-bump: hold` keeps a catalog pin where it is, even across a major
# with --allow-major: apps' default catalog holds the conformance 0.x rig on
# mero-js 26 while the component line moves to core's 1.0 release.
D=$(mkfixture held-catalog); mkdir -p "$D/apps/v1/app"
cat > "$D/pnpm-workspace.yaml" <<'YAML'
packages:
  - "apps/*/app"

catalog:
  "@calimero-network/mero-js": 26.11.0 # fleet-bump: hold
  "@calimero-network/mero-icons": ^0.0.5

catalogs:
  component:
    "@calimero-network/mero-js": ^36.0.0
YAML
cat > "$D/apps/v1/app/package.json" <<'JSON'
{
  "name": "v1",
  "dependencies": {
    "@calimero-network/mero-js": "catalog:",
    "@calimero-network/mero-icons": "catalog:"
  }
}
JSON
touch "$D/pnpm-lock.yaml"
commit "$D"
OUT="$ROOT/held-catalog.out"
bash "$BUMP" --surface npm --allow-major \
  --pkg @calimero-network/mero-js=1.0.0-rc.32 --pkg @calimero-network/mero-icons=1.0.0-rc.32 \
  --dir "$D" --no-lock > "$OUT" 2>&1
expect_exit 0 "a held catalog pin stays while the rest move" sh -c "exit $?"
expect_file "$D/pnpm-workspace.yaml" '"@calimero-network/mero-js": 26.11.0 # fleet-bump: hold' "  the held pin and its marker are untouched"
expect_file "$D/pnpm-workspace.yaml" '"@calimero-network/mero-js": ^1.0.0-rc.32' "  the component catalog moves across the major"
expect_file "$D/pnpm-workspace.yaml" '"@calimero-network/mero-icons": ^1.0.0-rc.32' "  an unheld default-catalog pin moves"
expect_file "$OUT" 'is held (# fleet-bump: hold)' "  the hold is reported"

# Peer ranges are floors, not pins: a manifest that pins the package literally
# moves, and its peer range beside it does not.
D=$(mkfixture peer-range); mkdir -p "$D/lib"
cat > "$D/lib/package.json" <<'EOF'
{
  "name": "lib",
  "peerDependencies": {
    "@calimero-network/mero-js": ">=29.3.0"
  },
  "devDependencies": {
    "@calimero-network/mero-js": "^29.6.0"
  }
}
EOF
commit "$D"
expect_exit 0 "a literal pin beside a peer range moves" \
  bash "$BUMP" --surface npm --pkg @calimero-network/mero-js=29.7.0 --dir "$D" --no-lock
expect_file "$D/lib/package.json" '"@calimero-network/mero-js": "^29.7.0"' "  devDependency moved, ^ kept"
expect_file "$D/lib/package.json" '"@calimero-network/mero-js": ">=29.3.0"' "  peer range left alone"

# ─────────────────────────────────────────────────────────────────────────────
echo "nested workspace roots (calimero-studio: neither known path)"
# ─────────────────────────────────────────────────────────────────────────────
# Two workspace roots deep in the tree, each with its own lockfile, plus the
# merod images that have to move with them. Before this shape existed the
# script exited 3 here — "this does not apply" — and calimero-studio's pin sat
# twelve releases behind because nothing ever opened a pull request.
D=$(mkfixture nested)
mkdir -p "$D/foundation-app/base/logic/crates/service" \
         "$D/foundation-app/base/test" \
         "$D/foundation-app/recipes/tally" \
         "$D/foundation-app/overlays/rooms/test"
cat > "$D/foundation-app/base/logic/Cargo.toml" <<'EOF'
[workspace]
members = ["crates/service"]

[workspace.dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }
calimero-storage = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }
EOF
echo '[[package]]' > "$D/foundation-app/base/logic/Cargo.lock"
# A MEMBER crate: inherits the pin, carries no git URL. Must not be rewritten,
# and must not be counted as a root to resolve.
cat > "$D/foundation-app/base/logic/crates/service/Cargo.toml" <<'EOF'
[package]
name = "svc"

[dependencies]
calimero-sdk = { workspace = true }
EOF
cat > "$D/foundation-app/recipes/Cargo.toml" <<'EOF'
[workspace]
members = ["tally"]

[workspace.dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }
EOF
echo '[[package]]' > "$D/foundation-app/recipes/Cargo.lock"
cat > "$D/foundation-app/base/test/smoke.workflow.yml" <<'EOF'
nodes:
  image: ghcr.io/calimero-network/merod:0.11.0-rc.1
EOF
cat > "$D/foundation-app/overlays/rooms/test/smoke.workflow.yml" <<'EOF'
nodes:
  image: ghcr.io/calimero-network/merod:0.11.0-rc.1
EOF
commit "$D"

CH="$ROOT/nested-changed.txt"
expect_exit 0 "bumps every nested root" env CHANGED_FILES_OUT="$CH" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/foundation-app/base/logic/Cargo.toml" 'tag = "0.11.0-rc.2"' "  base logic root moved"
expect_file "$D/foundation-app/recipes/Cargo.toml" 'tag = "0.11.0-rc.2"' "  recipes root moved"
expect_file "$D/foundation-app/base/test/smoke.workflow.yml" 'merod:0.11.0-rc.2' "  base merod image moved"
expect_file "$D/foundation-app/overlays/rooms/test/smoke.workflow.yml" 'merod:0.11.0-rc.2' "  overlay merod image moved"
expect_absent "$D/foundation-app/base/logic/crates/service/Cargo.toml" '0.11.0-rc.2' "  a member crate is left alone"
expect_file "$CH" 'foundation-app/recipes/Cargo.toml' "  changed-files names the nested manifest"
expect_absent "$CH" 'crates/service/Cargo.toml' "  ...and not the member crate"

expect_exit 4 "second run is a no-op" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock

# One root behind the other IS the drift, so it must not read as "already done".
# Reporting off the first manifest alone would have hidden exactly this.
( cd "$D" && perl -i -pe 's{0\.11\.0-rc\.2}{0.11.0-rc.1}g' foundation-app/recipes/Cargo.toml \
    && git -c user.email=t@t -c user.name=t commit -qam skew )
expect_exit 0 "one root left behind is not 'already pinned'" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/foundation-app/recipes/Cargo.toml" 'tag = "0.11.0-rc.2"' "  the straggler moved"

# A tree whose only core pin is at a nested path the script does not know still
# has to be distinguishable from a tree with no pin at all.
D=$(mkfixture nested-only-member); mkdir -p "$D/somewhere/deep"
cat > "$D/somewhere/deep/Cargo.toml" <<'EOF'
[dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }
EOF
commit "$D"
expect_exit 0 "an unconventional path is still bumped" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/somewhere/deep/Cargo.toml" 'tag = "0.11.0-rc.2"' "  ...and rewritten"

# ─────────────────────────────────────────────────────────────────────────────
echo "no surface at all"
# ─────────────────────────────────────────────────────────────────────────────
D=$(mkfixture bare); echo '{}' > "$D/package.json"; commit "$D"
expect_exit 3 "no contract anywhere" bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock

# ─────────────────────────────────────────────────────────────────────────────
echo "tee — the fleet image bundles a merod"
# ─────────────────────────────────────────────────────────────────────────────
#
# Two versions in ONE object: a positional rewrite would move whichever version
# happened to come first.
# These cases pin that both fields move, and that the OTHERS do not.
mkversions() {
  mkdir -p "$1/mero-tee"
  cat > "$1/mero-tee/versions.json" <<EOF
{
  "traefikVersion": "3.5.0",
  "nodeExporterVersion": "1.9.1",
  "vectorVersion": "0.50.0",
  "imageVersion": "$2",
  "merodVersion": "$3"
}
EOF
}

# The full shape mero-tee actually has: the image version is ONE version in
# THREE files, and the docs state both pins. A surface that moved only the JSON
# produced a pull request that failed the consumer's own guards — which is what
# the first generated one would have done.
mkkms() {
  mkdir -p "$1/mero-kms"
  cat > "$1/mero-kms/Cargo.toml" <<EOF
[package]
name = "mero-kms"
version = "$2"

[dependencies]
serde = { version = "1.0.200" }
EOF
  cat > "$1/Cargo.lock" <<EOF
[[package]]
name = "serde"
version = "1.0.200"

[[package]]
name = "mero-kms"
version = "$2"
EOF
}
mkteedocs() {
  mkdir -p "$1/docs/src/content/docs/operate" "$1/docs/dist"
  cat > "$1/docs/src/content/docs/operate/config-reference.mdx" <<EOF
| \`imageVersion\` | the image, currently \`$2\` |
| \`merodVersion\` | the core tag, currently \`$3\` |

The interim 25.10 release reached EOL and was dropped.
EOF
  echo "imageVersion 9.9.9" > "$1/docs/dist/index.html"
}

D=$(mkfixture tee-companions); mkversions "$D" 2.3.56 0.11.0-rc.35
mkkms "$D" 2.3.56; mkteedocs "$D" 2.3.56 0.11.0-rc.35; commit "$D"
expect_exit 0 "the companion files move with the image version" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/mero-kms/Cargo.toml" 'version = "2.3.57"' "  the KMS package version tracks imageVersion"
expect_file "$D/mero-kms/Cargo.toml" 'serde = { version = "1.0.200" }' "  a dependency version is NOT rewritten"
expect_file "$D/Cargo.lock" 'name = "mero-kms"' "  the lock still names the package"
expect_absent "$D/Cargo.lock" 'version = "2.3.56"' "  the lock entry moved"
expect_file "$D/Cargo.lock" 'version = "1.0.200"' "  an unrelated lock entry did not"
expect_file "$D/docs/src/content/docs/operate/config-reference.mdx" '`2.3.57`' "  the docs state the new image"
expect_file "$D/docs/src/content/docs/operate/config-reference.mdx" '`0.11.0-rc.39`' "  ...and the new core tag"
expect_file "$D/docs/src/content/docs/operate/config-reference.mdx" 'interim 25.10 release' "  prose about another version is untouched"
expect_file "$D/docs/dist/index.html" 'imageVersion 9.9.9' "  built output under dist/ is left alone"

# Docs drift on their own, and a sweep that matched the OLD value would do
# nothing in exactly that case — which is the state mero-tee was really in, two
# releases apart. Anchoring on the key makes it self-healing.
D=$(mkfixture tee-docs-drifted); mkversions "$D" 2.3.56 0.11.0-rc.35
mkkms "$D" 2.3.56; mkteedocs "$D" 2.3.52 0.11.0-rc.33; commit "$D"
expect_exit 0 "already-drifted docs still get corrected" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/docs/src/content/docs/operate/config-reference.mdx" '`0.11.0-rc.39`' "  a doc two releases behind is repaired"
expect_absent "$D/docs/src/content/docs/operate/config-reference.mdx" '2.3.52' "  ...and its stale image version is gone"

# A repository with no KMS crate and no docs is not an error: the surface is
# shaped for mero-tee but must not hard-fail on a consumer without those.
D=$(mkfixture tee-json-only); mkversions "$D" 2.3.56 0.11.0-rc.35; commit "$D"
expect_exit 0 "versions.json alone still bumps" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/mero-tee/versions.json" '"merodVersion": "0.11.0-rc.39"' "  the pin moved anyway"

D=$(mkfixture tee-image); mkversions "$D" 2.3.56 0.11.0-rc.35; commit "$D"
expect_exit 0 "the bundled merod moves" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/mero-tee/versions.json" '"merodVersion": "0.11.0-rc.39"' "  merodVersion took the release"
expect_file "$D/mero-tee/versions.json" '"imageVersion": "2.3.57"' "  imageVersion patch-incremented"
expect_file "$D/mero-tee/versions.json" '"traefikVersion": "3.5.0"' "  an unrelated version is untouched"
expect_file "$D/mero-tee/versions.json" '"vectorVersion": "0.50.0"' "  ...and so is the one after it"

# Re-running a release must be a no-op, not a second image version. Without the
# early exit this would walk imageVersion forward on every re-run.
D=$(mkfixture tee-already); mkversions "$D" 2.3.57 0.11.0-rc.39; commit "$D"
expect_exit 4 "already bundling this merod" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/mero-tee/versions.json" '"imageVersion": "2.3.57"' "  the image version did NOT drift on a re-run"

# `nothing to do here` and `this does not apply here` stay distinguishable.
D=$(mkfixture tee-absent); echo '{}' > "$D/package.json"; commit "$D"
expect_exit 3 "no versions.json is not-applicable, not failure" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"

# A version with no patch field would silently print `2.4.0` from awk's empty $3
# if the increment were not explicit about it.
D=$(mkfixture tee-two-field); mkversions "$D" 2.4 0.11.0-rc.35; commit "$D"
expect_exit 0 "a two-field image version still bumps" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/mero-tee/versions.json" '"imageVersion": "2.4.1"' "  missing patch reads as 0 and becomes 1"

# The image build checks each download against build-inputs.lock.json, so a
# bump must re-pin it with the consumer's own script. A stub stands in for it:
# it records how it was called and writes the lock from the new versions.json.
mkpinner() {
  mkdir -p "$1/scripts/release"
  cat > "$1/scripts/release/pin-build-inputs.sh" <<EOF
#!/usr/bin/env bash
set -euo pipefail
[ "\$1" = "--root" ] || exit 9
echo "\$@" > "\$2/pin-args"
[ -z "${2:-}" ] || exit ${2:-}
python3 -c 'import json,sys; v=json.load(open(sys.argv[1]))["merodVersion"]; print(json.dumps({"merod":{"version":v}}))' \
  "\$2/mero-tee/versions.json" > "\$2/mero-tee/build-inputs.lock.json"
EOF
}

D=$(mkfixture tee-pin); mkversions "$D" 2.3.56 0.11.0-rc.35; mkpinner "$D"; commit "$D"
expect_exit 0 "the build-input lock is re-pinned for the new merod" \
  env CHANGED_FILES_OUT="$D/changed" bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/pin-args" "--root $D" "  the consumer's own script ran, rooted at the consumer"
expect_file "$D/mero-tee/build-inputs.lock.json" '"version": "0.11.0-rc.39"' "  ...after versions.json moved, so it pins the new merod"
expect_file "$D/changed" 'mero-tee/build-inputs.lock.json' "  ...and the lock is staged with the bump"

if grep -q -- '--skip-private' "$D/pin-args"; then
  bad "  a script with no --skip-private is not passed it" "it was"
else
  ok "  a script with no --skip-private is not passed it"
fi

# mero-bot is private and the bump's token reads only mero-tee, so fetching its
# release failed every tee bump ("release not found"). A merod bump never moves
# it: the pin script is told to keep it as pinned.
D=$(mkfixture tee-pin-private); mkversions "$D" 2.3.56 0.11.0-rc.35; mkpinner "$D"
echo '# --skip-private: keep private components as pinned' >> "$D/scripts/release/pin-build-inputs.sh"
commit "$D"
expect_exit 0 "a pin script that can skip private components is told to" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"
expect_file "$D/pin-args" "--root $D --skip-private" "  ...so mero-bot's private release is not fetched"

D=$(mkfixture tee-pin-fails); mkversions "$D" 2.3.56 0.11.0-rc.35; mkpinner "$D" 1; commit "$D"
expect_exit 1 "a failed re-pin stops the bump, rather than opening a PR the image cannot build" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D"

D=$(mkfixture tee-pin-nolock); mkversions "$D" 2.3.56 0.11.0-rc.35; mkpinner "$D"; commit "$D"
expect_exit 0 "--no-lock skips the re-pin (it fetches checksums)" \
  bash "$BUMP" --surface tee --version 0.11.0-rc.39 --dir "$D" --no-lock
if [ -f "$D/pin-args" ]; then
  bad "  the pin script did not run" "it ran under --no-lock"
else
  ok "  the pin script did not run"
fi

# ─────────────────────────────────────────────────────────────────────────────
echo "checksums move with the version, from the release's SHA256SUMS"
# ─────────────────────────────────────────────────────────────────────────────
# Both were hand updates, missed on rc.85 and again on rc.86: each bump opened a
# pull request with the old release's hashes, red until someone re-pinned it.
OLD=1111111111111111111111111111111111111111111111111111111111111111
SUMS="$ROOT/SHA256SUMS"
cat > "$SUMS" <<'EOF'
f5d81939a5821361846539cc2021dbe477e14b91db06f454a57f48fe8affcdff  cargo-mero_aarch64-apple-darwin.tar.gz
e7dc4e046834b3b27a1590d3978bd90a83202a1fc31a45e3b9eec280e8b48ffc  cargo-mero_x86_64-unknown-linux-gnu.tar.gz
7f580cf9022a6c94ced4758ed649598153d2149a261ef23ae94d82e9fe41fcd5  merod_aarch64-apple-darwin.tar.gz
94f11f2a83508190734b46fe37237ba03e0facd84dc1e8a340f327c865e42b4a  merod_x86_64-pc-windows-msvc.tar.gz
EOF

mkinstaller() {
  local d="$1"; shift
  mkdir -p "$d/apps/docs/scripts"
  {
    printf '#!/usr/bin/env bash\n# from https://github.com/calimero-network/core\n'
    printf 'RELEASE=0.11.0-rc.1\n'
    for t in "$@"; do printf 'CHECKSUM_%s=%s\n' "$t" "$OLD"; done
    printf 'shasum -a 256 -c\n'
  } > "$d/apps/docs/scripts/setup-cargo-mero.sh"
  printf '[workspace.dependencies]\ncalimero-sdk = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }\n\n[workspace.metadata.mero-apps]\nmin-runtime-version = "0.11.0-rc.1"\nmerod-image = "ghcr.io/calimero-network/merod:0.11.0-rc.1"\n' \
    > "$d/Cargo.toml"
  mkdir -p "$d/apps/docs/logic"
  printf '[package.metadata.calimero]\nmin-runtime-version = "0.11.0-rc.1"\n' > "$d/apps/docs/logic/Cargo.toml"
}

D=$(mkfixture sums-installer)
mkinstaller "$D" aarch64_apple_darwin x86_64_unknown_linux_gnu; commit "$D"
I="$D/apps/docs/scripts/setup-cargo-mero.sh"
UNCLAIMED="$ROOT/unclaimed-sums.txt"
expect_exit 0 "a checksum-pinned installer is bumped when the release has every asset" \
  env RELEASE_SUMS_FILE="$SUMS" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$I" 'RELEASE=0.11.0-rc.2' "  the version moved"
expect_file "$I" 'CHECKSUM_aarch64_apple_darwin=f5d81939a5821361846539cc2021dbe477e14b91db06f454a57f48fe8affcdff' \
  "  the darwin checksum moved with it"
expect_file "$I" 'CHECKSUM_x86_64_unknown_linux_gnu=e7dc4e046834b3b27a1590d3978bd90a83202a1fc31a45e3b9eec280e8b48ffc' \
  "  x86_64 keeps its underscore in the asset name"
expect_absent "$I" "$OLD" "  no old checksum left"
expect_absent "$UNCLAIMED" 'setup-cargo-mero.sh' "  ...and it is not reported as left behind"

D=$(mkfixture sums-installer-partial)
mkinstaller "$D" aarch64_apple_darwin aarch64_unknown_linux_gnu; commit "$D"
I="$D/apps/docs/scripts/setup-cargo-mero.sh"
UNCLAIMED="$ROOT/unclaimed-partial.txt"
expect_exit 0 "an asset missing from SHA256SUMS still lets the rest of the bump through" \
  env RELEASE_SUMS_FILE="$SUMS" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$I" 'RELEASE=0.11.0-rc.1' "  ...but nothing in that installer moves"
expect_absent "$I" 'f5d81939' "  ...not even the checksum it could have refreshed"
expect_file "$UNCLAIMED" 'setup-cargo-mero.sh' "  ...and it is named in the report"

# The desktop app (tauri-app) is retired and 1.0 ships no macOS merod: the
# surface is gone, and naming it is an error rather than a silent no-op.
D=$(mkfixture tauri-gone); commit "$D"
expect_exit 1 "tauri: the surface no longer exists" \
  bash "$BUMP" --surface tauri --version 0.11.0-rc.2 --dir "$D"

# A pin naming a core commit, not a version: apps' run-relay.sh builds the
# mobile live tests' merod from CORE_REF, and a bundle built against the new
# release refuses the old commit's runtime.
OLDREF=2222222222222222222222222222222222222222
NEWREF=bd82bae8d68c896a23cae127c38ce12023f227af
mkrelay() {
  mkinstaller "$1" aarch64_apple_darwin
  mkdir -p "$1/apps/chat/mobile/e2e"
  printf '#!/usr/bin/env bash\n# builds merod from calimero-network/core\nCORE_REF=%s\nexport CORE_REF\n' "$OLDREF" \
    > "$1/apps/chat/mobile/e2e/run-relay.sh"
}

D=$(mkfixture core-ref); mkrelay "$D"; commit "$D"
R="$D/apps/chat/mobile/e2e/run-relay.sh"
CH="$ROOT/changed-core-ref.txt"
expect_exit 0 "a CORE_REF pin moves to the release's commit" \
  env RELEASE_SUMS_FILE="$SUMS" RELEASE_COMMIT="$NEWREF" CHANGED_FILES_OUT="$CH" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$R" "CORE_REF=$NEWREF" "  CORE_REF is the release commit"
expect_absent "$R" "$OLDREF" "  no old commit left"
expect_file "$CH" 'apps/chat/mobile/e2e/run-relay.sh' "  ...and the file is staged with the bump"

D=$(mkfixture core-ref-unresolved); mkrelay "$D"; commit "$D"
R="$D/apps/chat/mobile/e2e/run-relay.sh"
UNCLAIMED="$ROOT/unclaimed-core-ref.txt"
expect_exit 0 "a tag that cannot be resolved still lets the rest of the bump through" \
  env RELEASE_SUMS_FILE="$SUMS" RELEASE_COMMIT="" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$R" "CORE_REF=$OLDREF" "  ...but CORE_REF is left as it was"
expect_file "$UNCLAIMED" 'apps/chat/mobile/e2e/run-relay.sh' "  ...and it is named in the report"

# The apps repository pins the client generator (mero-app-build) in
# scripts/install-mero-app-build.sh and commits the clients it writes; the bump
# moves the pin and reruns every package's `codegen` with the release's binary.
# Stubs stand in for both: pnpm runs the one app's codegen, and the generator
# writes what version it is into the client.
mkgenerator() {
  local d="$1" tag="$2"
  printf '[workspace.dependencies]\ncalimero-sdk = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }\n\n[workspace.metadata.mero-apps]\nmin-runtime-version = "0.11.0-rc.1"\nmerod-image = "ghcr.io/calimero-network/merod:0.11.0-rc.1"\n' \
    > "$d/Cargo.toml"
  mkdir -p "$d/apps/kv/logic" "$d/apps/kv/app/src/generated" "$d/scripts"
  printf '[package.metadata.calimero]\nmin-runtime-version = "0.11.0-rc.1"\n' > "$d/apps/kv/logic/Cargo.toml"
  printf '#!/usr/bin/env bash\n# installs calimero-network/core mero-app-build at the tag below\nset -euo pipefail\n\nTAG="${MERO_APP_BUILD_TAG:-%s}"\nROOT="${MERO_APP_BUILD_ROOT:-$HOME/.cargo}"\n' "$tag" \
    > "$d/scripts/install-mero-app-build.sh"
  printf 'written by 0.11.0-rc.1\n' > "$d/apps/kv/app/src/generated/client.ts"
}
STUBS="$ROOT/stubs"; mkdir -p "$STUBS/pnpm" "$STUBS/gen" "$STUBS/old-gen"
printf '#!/usr/bin/env bash\n[ "$*" = "-r --if-present run codegen" ] || exit 9\ncd apps/kv/app && mero-app-build codegen\n' > "$STUBS/pnpm/pnpm"
printf '#!/usr/bin/env bash\ncase "$1" in\n  --version) echo "mero-app-build %s" ;;\n  codegen) echo "written by %s" > src/generated/client.ts ;;\nesac\n' 0.11.0-rc.2 0.11.0-rc.2 \
  > "$STUBS/gen/mero-app-build"
printf '#!/usr/bin/env bash\necho "mero-app-build 0.11.0-rc.1"\n' > "$STUBS/old-gen/mero-app-build"
chmod +x "$STUBS/pnpm/pnpm" "$STUBS/gen/mero-app-build" "$STUBS/old-gen/mero-app-build"

D=$(mkfixture generator); mkgenerator "$D" 0.11.0-rc.1; commit "$D"
G="$D/scripts/install-mero-app-build.sh"
C="$D/apps/kv/app/src/generated/client.ts"
CH="$ROOT/changed-generator.txt"
UNCLAIMED="$ROOT/unclaimed-generator.txt"
expect_exit 0 "the generator pin moves and the committed clients are regenerated" \
  env PATH="$STUBS/pnpm:$PATH" MERO_APP_BUILD_BIN="$STUBS/gen/mero-app-build" \
  CHANGED_FILES_OUT="$CH" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$G" 'TAG="${MERO_APP_BUILD_TAG:-0.11.0-rc.2}"' "  the pin is the release"
expect_file "$C" 'written by 0.11.0-rc.2' "  the client is the release generator's"
expect_file "$CH" 'scripts/install-mero-app-build.sh' "  the installer is staged with the bump"
expect_file "$CH" 'apps/kv/app/src/generated/client.ts' "  ...and so is the regenerated client"
expect_absent "$UNCLAIMED" 'NOT REGENERATED' "  ...and nothing is left to regenerate by hand"

D=$(mkfixture generator-no-codegen); mkgenerator "$D" 0.11.0-rc.1; commit "$D"
UNCLAIMED="$ROOT/unclaimed-generator-no-codegen.txt"
expect_exit 0 "--no-codegen still moves the generator pin" \
  env PATH="$STUBS/pnpm:$PATH" MERO_APP_BUILD_BIN="$STUBS/gen/mero-app-build" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock --no-codegen
expect_file "$D/scripts/install-mero-app-build.sh" ':-0.11.0-rc.2}' "  the pin is the release"
expect_file "$D/apps/kv/app/src/generated/client.ts" 'written by 0.11.0-rc.1' "  ...the client is left"
expect_file "$UNCLAIMED" 'pnpm -r --if-present run codegen' "  ...and the report says how to regenerate it"

D=$(mkfixture generator-wrong-binary); mkgenerator "$D" 0.11.0-rc.1; commit "$D"
UNCLAIMED="$ROOT/unclaimed-generator-wrong.txt"
expect_exit 0 "a generator that is not the release's is not run" \
  env PATH="$STUBS/pnpm:$PATH" MERO_APP_BUILD_BIN="$STUBS/old-gen/mero-app-build" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/apps/kv/app/src/generated/client.ts" 'written by 0.11.0-rc.1' "  ...the client is left"
expect_file "$UNCLAIMED" 'NOT REGENERATED' "  ...and it is named in the report"

D=$(mkfixture generator-ahead); mkgenerator "$D" 0.11.0-rc.3; commit "$D"
CH="$ROOT/changed-generator-ahead.txt"
expect_exit 0 "a generator pin ahead of the release is left where it is" \
  env PATH="$STUBS/pnpm:$PATH" MERO_APP_BUILD_BIN="$STUBS/gen/mero-app-build" CHANGED_FILES_OUT="$CH" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/scripts/install-mero-app-build.sh" ':-0.11.0-rc.3}' "  the pin still runs ahead"
expect_file "$D/apps/kv/app/src/generated/client.ts" 'written by 0.11.0-rc.1' "  ...and the client is not rewritten"
expect_absent "$CH" 'install-mero-app-build.sh' "  ...nor staged"

# The same repository after it moved to meroctl: scripts/install-meroctl.sh pins it
# (MEROCTL_TAG), and the codegen scripts run `meroctl app codegen`. meroctl prints
# `meroctl X (describe, commit)` to --version.
mkmeroctl() {
  local d="$1" tag="$2"
  mkgenerator "$d" "$tag"
  rm "$d/scripts/install-mero-app-build.sh"
  printf '#!/usr/bin/env bash\n# installs calimero-network/core meroctl at the tag below\nset -euo pipefail\n\nTAG="${MEROCTL_TAG:-%s}"\n' "$tag" \
    > "$d/scripts/install-meroctl.sh"
}
mkdir -p "$STUBS/pnpm-meroctl" "$STUBS/meroctl"
printf '#!/usr/bin/env bash\n[ "$*" = "-r --if-present run codegen" ] || exit 9\ncd apps/kv/app && meroctl app codegen\n' > "$STUBS/pnpm-meroctl/pnpm"
printf '#!/usr/bin/env bash\ncase "$1" in\n  --version) echo "meroctl %s (%s-0-gabc, abc)" ;;\n  app) echo "written by meroctl %s" > src/generated/client.ts ;;\nesac\n' 0.11.0-rc.2 0.11.0-rc.2 0.11.0-rc.2 \
  > "$STUBS/meroctl/meroctl"
chmod +x "$STUBS/pnpm-meroctl/pnpm" "$STUBS/meroctl/meroctl"

D=$(mkfixture generator-meroctl); mkmeroctl "$D" 0.11.0-rc.1; commit "$D"
CH="$ROOT/changed-generator-meroctl.txt"
UNCLAIMED="$ROOT/unclaimed-generator-meroctl.txt"
expect_exit 0 "a meroctl pin moves and the clients are regenerated with the release's meroctl" \
  env PATH="$STUBS/pnpm-meroctl:$PATH" MERO_APP_BUILD_BIN="$STUBS/meroctl/meroctl" \
  CHANGED_FILES_OUT="$CH" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/scripts/install-meroctl.sh" 'TAG="${MEROCTL_TAG:-0.11.0-rc.2}"' "  the pin is the release"
expect_file "$D/apps/kv/app/src/generated/client.ts" 'written by meroctl 0.11.0-rc.2' "  the client is the release meroctl's"
expect_file "$CH" 'scripts/install-meroctl.sh' "  the installer is staged with the bump"
expect_absent "$UNCLAIMED" 'NOT REGENERATED' "  ...and nothing is left to regenerate by hand"

# A cut's meroctl prints its name as build metadata: release 0.11.0-rc.2 says
# `meroctl 0.11.0+rc.2 (...)`, and it is that release's binary.
mkdir -p "$STUBS/meroctl-cut"
printf '#!/usr/bin/env bash\ncase "$1" in\n  --version) echo "meroctl %s (abc, abc)" ;;\n  app) echo "written by meroctl %s" > src/generated/client.ts ;;\nesac\n' 0.11.0+rc.2 0.11.0-rc.2 \
  > "$STUBS/meroctl-cut/meroctl"
chmod +x "$STUBS/meroctl-cut/meroctl"
D=$(mkfixture generator-meroctl-cut); mkmeroctl "$D" 0.11.0-rc.1; commit "$D"
UNCLAIMED="$ROOT/unclaimed-generator-meroctl-cut.txt"
expect_exit 0 "a cut's meroctl, which says X+rc.N to --version, regenerates the clients" \
  env PATH="$STUBS/pnpm-meroctl:$PATH" MERO_APP_BUILD_BIN="$STUBS/meroctl-cut/meroctl" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/apps/kv/app/src/generated/client.ts" 'written by meroctl 0.11.0-rc.2' "  the client is the release meroctl's"
expect_absent "$UNCLAIMED" 'NOT REGENERATED' "  ...and nothing is left to regenerate by hand"

D=$(mkfixture generator-meroctl-wrong); mkmeroctl "$D" 0.11.0-rc.1; commit "$D"
UNCLAIMED="$ROOT/unclaimed-generator-meroctl-wrong.txt"
expect_exit 0 "a meroctl of another release is not run" \
  env PATH="$STUBS/pnpm-meroctl:$PATH" MERO_APP_BUILD_BIN="$STUBS/gen/mero-app-build" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/apps/kv/app/src/generated/client.ts" 'written by 0.11.0-rc.1' "  ...the client is left"
expect_file "$UNCLAIMED" 'scripts/install-meroctl.sh && pnpm' "  ...and the report names the meroctl installer"

# A release can move the WIT world the SDK writes into every app's ABI
# (rc.37: calimero:app@0.5.6 -> 0.5.7). The apps repository commits each
# component app's ABI (apps/<app>/logic/res/abi.json, written by
# scripts/component-build.sh: `meroctl app build` then `meroctl app abi show`),
# and the web and mobile clients are generated FROM it. Moving the pin and
# rerunning `codegen` over the old ABI left all three stale (apps#1034: every
# `Rust (<app>)` job failed the stale-ABI check). The ABI is rebuilt first, then
# the web clients, then the mobile ones (scripts/mobile-codegen.sh).
mkworld() {
  local d="$1"
  mkmeroctl "$d" 0.11.0-rc.1
  mkdir -p "$d/apps/kv/logic/res" "$d/apps/kv/mobile/android/generated"
  printf '{"abiVersion":1,"methods":{},"world":"calimero:app@0.5.7"}\n' > "$d/apps/kv/logic/res/abi.json"
  # A Hyperfeed product, a folder deeper than the other apps.
  mkdir -p "$d/apps/hyperfeed/products/chat/logic/res"
  cp "$d/apps/kv/logic/Cargo.toml" "$d/apps/hyperfeed/products/chat/logic/Cargo.toml"
  cp "$d/apps/kv/logic/res/abi.json" "$d/apps/hyperfeed/products/chat/logic/res/abi.json"
  printf '// from calimero:app@0.5.7\n' > "$d/apps/kv/app/src/generated/client.ts"
  printf '// from calimero:app@0.5.7\n' > "$d/apps/kv/mobile/android/generated/KvClient.kt"
  printf '#!/usr/bin/env bash\nset -euo pipefail\nmeroctl app build "$1" --out "$1/res/kv.wasm" --target-dir "${CARGO_TARGET_DIR:-$1/target}" >&2\nmeroctl app abi show "$1/res/kv.wasm" > "$1/res/abi.json"\n' \
    > "$d/scripts/component-build.sh"
  printf '#!/usr/bin/env bash\nset -euo pipefail\nmeroctl app codegen --abi apps/kv/logic/res/abi.json --lang kotlin -o apps/kv/mobile/android/generated\n' \
    > "$d/scripts/mobile-codegen.sh"
  printf 'apps/**/logic/res/*.wasm\n' > "$d/.gitignore"
  chmod +x "$d/scripts/component-build.sh" "$d/scripts/mobile-codegen.sh"
}
mkdir -p "$STUBS/pnpm-world" "$STUBS/meroctl-world" "$STUBS/meroctl-nobuild"
printf '#!/usr/bin/env bash\n[ "$*" = "-r --if-present run codegen" ] || exit 9\ncd apps/kv/app && meroctl app codegen --abi ../logic/res/abi.json --lang ts -o src/generated\n' \
  > "$STUBS/pnpm-world/pnpm"
# The release's meroctl, whose SDK writes calimero:app@0.5.8: a build answers an
# ABI naming it, and codegen writes the world of the ABI it was handed.
cat > "$STUBS/meroctl-world/meroctl" <<'STUB'
#!/usr/bin/env bash
case "$1 ${2:-}" in
  "--version "*) echo "meroctl 0.11.0-rc.2 (0.11.0-rc.2-0-gabc, abc)" ;;
  "app build")
    [ -n "${MEROCTL_BUILD_FAILS:-}" ] && { echo "error: the wasm32-wasip2 target is not installed" >&2; exit 1; }
    while [ $# -gt 0 ]; do [ "$1" = --out ] && out="$2"; shift; done
    echo wasm > "$out" ;;
  "app abi") printf '{"abiVersion":1,"methods":{},"world":"calimero:app@0.5.8"}\n' ;;
  "app codegen")
    lang=ts
    while [ $# -gt 0 ]; do
      case "$1" in --abi) abi="$2" ;; -o) out="$2" ;; --lang) lang="$2" ;; esac
      shift
    done
    world=$(sed -n 's/.*"world":"\([^"]*\)".*/\1/p' "$abi")
    case "$lang" in kotlin) f=KvClient.kt ;; *) f=client.ts ;; esac
    echo "// from $world" > "$out/$f" ;;
  *) exit 9 ;;
esac
STUB
printf '#!/usr/bin/env bash\nMEROCTL_BUILD_FAILS=1 exec "%s" "$@"\n' "$STUBS/meroctl-world/meroctl" > "$STUBS/meroctl-nobuild/meroctl"
chmod +x "$STUBS/pnpm-world/pnpm" "$STUBS/meroctl-world/meroctl" "$STUBS/meroctl-nobuild/meroctl"

D=$(mkfixture world); mkworld "$D"; commit "$D"
CH="$ROOT/changed-world.txt"
UNCLAIMED="$ROOT/unclaimed-world.txt"
expect_exit 0 "a release that moves the WIT world rebuilds the ABIs, then the clients made from them" \
  env PATH="$STUBS/pnpm-world:$PATH" MERO_APP_BUILD_BIN="$STUBS/meroctl-world/meroctl" \
  CHANGED_FILES_OUT="$CH" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/apps/kv/logic/res/abi.json" '"world":"calimero:app@0.5.8"' "  the committed ABI names the release's world"
expect_file "$D/apps/hyperfeed/products/chat/logic/res/abi.json" '"world":"calimero:app@0.5.8"' "  ...and so does a Hyperfeed product's"
expect_file "$CH" 'apps/hyperfeed/products/chat/logic/res/abi.json' "  ...which is staged too"
expect_file "$D/apps/kv/app/src/generated/client.ts" '// from calimero:app@0.5.8' "  the web client is generated from the rebuilt ABI"
expect_file "$D/apps/kv/mobile/android/generated/KvClient.kt" '// from calimero:app@0.5.8' "  ...and so is the mobile client"
expect_file "$CH" 'apps/kv/logic/res/abi.json' "  the ABI is staged with the bump"
expect_file "$CH" 'apps/kv/app/src/generated/client.ts' "  ...the web client"
expect_file "$CH" 'apps/kv/mobile/android/generated/KvClient.kt' "  ...and the mobile client"
expect_absent "$CH" 'apps/kv/logic/res/kv.wasm' "  ...but not the build's wasm"
expect_absent "$UNCLAIMED" 'NOT REGENERATED' "  ...and nothing is left to regenerate by hand"

D=$(mkfixture world-nobuild); mkworld "$D"; commit "$D"
UNCLAIMED="$ROOT/unclaimed-world-nobuild.txt"
expect_exit 0 "an ABI that cannot be rebuilt still opens the pull request" \
  env PATH="$STUBS/pnpm-world:$PATH" MERO_APP_BUILD_BIN="$STUBS/meroctl-nobuild/meroctl" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/scripts/install-meroctl.sh" ':-0.11.0-rc.2}' "  the pin is the release"
expect_file "$D/apps/kv/logic/res/abi.json" '"world":"calimero:app@0.5.7"' "  the ABI is left as it was, not emptied"
expect_file "$UNCLAIMED" 'NOT REGENERATED' "  ...the report says so"
expect_file "$UNCLAIMED" 'the ABIs of apps/hyperfeed/products/chat/logic apps/kv/logic' "  ...names the apps"
expect_file "$UNCLAIMED" 'xargs -n1 scripts/component-build.sh' "  ...and the step to run"

D=$(mkfixture world-no-codegen); mkworld "$D"; commit "$D"
UNCLAIMED="$ROOT/unclaimed-world-no-codegen.txt"
expect_exit 0 "--no-codegen leaves the ABIs and clients for later" \
  env PATH="$STUBS/pnpm-world:$PATH" MERO_APP_BUILD_BIN="$STUBS/meroctl-world/meroctl" UNCLAIMED_OUT="$UNCLAIMED" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock --no-codegen
expect_file "$D/apps/kv/logic/res/abi.json" '"world":"calimero:app@0.5.7"' "  the ABI is left"
expect_file "$UNCLAIMED" 'scripts/component-build.sh' "  ...the report names the ABI step"
expect_file "$UNCLAIMED" 'pnpm -r --if-present run codegen' "  ...the web clients"
expect_file "$UNCLAIMED" 'scripts/mobile-codegen.sh' "  ...and the mobile clients"

# ─────────────────────────────────────────────────────────────────────────────
echo "mobile: the native apps' Swift and Kotlin SDK pins"
# ─────────────────────────────────────────────────────────────────────────────
OLD_SHA=1111111111111111111111111111111111111111
NEW_SHA=2222222222222222222222222222222222222222
D=$(mkfixture mobile)
mkdir -p "$D/apps/chat/mobile/ios" "$D/apps/vote/mobile/ios/VoteCore" "$D/apps/held/mobile/ios" \
  "$D/apps/chat/mobile/android/gradle" "$D/apps/old/mobile/ios" "$D/apps/inline/mobile/android/gradle"
cat > "$D/apps/chat/mobile/ios/project.yml" <<'YAML'
name: MeroChat
packages:
  MeroKit:
    url: https://github.com/calimero-network/core
    exactVersion: 1.0.0-rc.35
  Other:
    url: https://github.com/apple/swift-collections
    exactVersion: 1.1.0
targets: {}
YAML
cat > "$D/apps/held/mobile/ios/project.yml" <<'YAML'
packages:
  MeroKit:
    url: https://github.com/calimero-network/core
    exactVersion: 1.0.0-rc.30 # fleet-bump: hold
YAML
cat > "$D/apps/old/mobile/ios/project.yml" <<'YAML'
packages:
  MeroKit:
    url: https://github.com/calimero-network/swift-sdk
    exactVersion: 4.1.0
YAML
cat > "$D/apps/vote/mobile/ios/VoteCore/Package.swift" <<'SWIFT'
// swift-tools-version: 5.9
import PackageDescription
let package = Package(
    name: "VoteCore",
    dependencies: [
        .package(
            url: "https://github.com/calimero-network/core",
            exact: "1.0.0-rc.35"),
        .package(url: "https://github.com/apple/swift-collections", exact: "1.1.0"),
    ],
    targets: [.target(name: "VoteCore", dependencies: [.product(name: "MeroKit", package: "core")])]
)
SWIFT
cat > "$D/apps/vote/mobile/ios/VoteCore/Package.resolved" <<JSON
{
  "originHash" : "abc123",
  "pins" : [
    {
      "identity" : "core",
      "kind" : "remoteSourceControl",
      "location" : "https://github.com/calimero-network/core",
      "state" : {
        "revision" : "$OLD_SHA",
        "version" : "1.0.0-rc.35"
      }
    },
    {
      "identity" : "swift-collections",
      "kind" : "remoteSourceControl",
      "location" : "https://github.com/apple/swift-collections",
      "state" : {
        "revision" : "$OLD_SHA",
        "version" : "1.1.0"
      }
    }
  ],
  "version" : 3
}
JSON
cat > "$D/apps/chat/mobile/android/gradle/libs.versions.toml" <<'TOML'
[versions]
agp = "8.7.0"
meroSdk = "1.0.0-rc.35"

[libraries]
mero-core = { module = "network.calimero:mero-kotlin", version.ref = "meroSdk" }
mero-compose = { module = "network.calimero:mero-kotlin-compose", version.ref = "meroSdk" }
mero-testkit = { module = "network.calimero:mero-kotlin-testkit", version.ref = "meroSdk" }
agp = { module = "com.android.tools.build:gradle", version.ref = "agp" }
TOML
cat > "$D/apps/inline/mobile/android/gradle/libs.versions.toml" <<'TOML'
[libraries]
mero-core = { module = "network.calimero:mero-kotlin", version = "1.0.0-rc.35" }
TOML
commit "$D"
CH="$ROOT/mobile.changed"; OUT="$ROOT/mobile.out"
RELEASE_COMMIT="$NEW_SHA" CHANGED_FILES_OUT="$CH" bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D" > "$OUT" 2>&1
expect_exit 0 "the mobile pins move to the release" sh -c "exit $?"
expect_file "$D/apps/chat/mobile/ios/project.yml" 'exactVersion: 1.0.0-rc.36' "  project.yml: core's exactVersion"
expect_file "$D/apps/chat/mobile/ios/project.yml" 'exactVersion: 1.1.0' "  ...another package's version is left"
expect_file "$D/apps/held/mobile/ios/project.yml" 'exactVersion: 1.0.0-rc.30 # fleet-bump: hold' "  a held project.yml pin stays"
expect_file "$D/apps/old/mobile/ios/project.yml" 'exactVersion: 4.1.0' "  a swift-sdk pin is not core's to move"
expect_file "$D/apps/vote/mobile/ios/VoteCore/Package.swift" 'exact: "1.0.0-rc.36"),' "  Package.swift over several lines"
expect_file "$D/apps/vote/mobile/ios/VoteCore/Package.swift" 'swift-collections", exact: "1.1.0"' "  ...another package is left"
expect_file "$D/apps/vote/mobile/ios/VoteCore/Package.resolved" "\"revision\" : \"$NEW_SHA\"" "  Package.resolved: the tag's commit"
expect_file "$D/apps/vote/mobile/ios/VoteCore/Package.resolved" '"version" : "1.0.0-rc.36"' "  ...and the tag"
expect_file "$D/apps/vote/mobile/ios/VoteCore/Package.resolved" "\"revision\" : \"$OLD_SHA\"" "  ...another pin is left"
expect_absent "$D/apps/vote/mobile/ios/VoteCore/Package.resolved" 'originHash' "  ...and the stale originHash is dropped"
expect_file "$D/apps/chat/mobile/android/gradle/libs.versions.toml" 'meroSdk = "1.0.0-rc.36"' "  libs.versions.toml: the mero-kotlin version key"
expect_file "$D/apps/chat/mobile/android/gradle/libs.versions.toml" 'agp = "8.7.0"' "  ...another key is left"
expect_file "$D/apps/inline/mobile/android/gradle/libs.versions.toml" 'mero-kotlin", version = "1.0.0-rc.36"' "  ...and an inline version"
expect_file "$OUT" 'is held (fleet-bump: hold)' "  the hold is reported"
expect_file "$CH" 'apps/vote/mobile/ios/VoteCore/Package.resolved' "  the lockfile is staged"
expect_absent "$CH" 'apps/old/' "  ...the swift-sdk app is not"
( cd "$D" && git add -A && git -c user.email=t@t -c user.name=t commit -qm bumped )
expect_exit 4 "a second run is a no-op" env RELEASE_COMMIT="$NEW_SHA" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"

# A held manifest keeps its lockfile pin with it.
D=$(mkfixture mobile-held-swiftpm); mkdir -p "$D/Core"
cat > "$D/Core/Package.swift" <<'SWIFT'
let package = Package(name: "Core", dependencies: [
    .package(url: "https://github.com/calimero-network/core", exact: "1.0.0-rc.30"), // fleet-bump: hold
])
SWIFT
cat > "$D/Core/Package.resolved" <<JSON
{
  "pins" : [
    {
      "identity" : "core",
      "kind" : "remoteSourceControl",
      "location" : "https://github.com/calimero-network/core",
      "state" : {
        "revision" : "$OLD_SHA",
        "version" : "1.0.0-rc.30"
      }
    }
  ],
  "version" : 2
}
JSON
commit "$D"
expect_exit 4 "a held Package.swift and its lockfile stay" env RELEASE_COMMIT="$NEW_SHA" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"
expect_file "$D/Core/Package.resolved" '"version" : "1.0.0-rc.30"' "  ...the lockfile pin follows its manifest"

# The tag cannot be resolved: a lockfile is not left pointing at the old commit.
D=$(mkfixture mobile-no-commit); mkdir -p "$D/Core"
sed 's/1.0.0-rc.30"), \/\/ fleet-bump: hold/1.0.0-rc.35"),/' "$ROOT/mobile-held-swiftpm/Core/Package.swift" > "$D/Core/Package.swift"
sed 's/1.0.0-rc.30/1.0.0-rc.35/' "$ROOT/mobile-held-swiftpm/Core/Package.resolved" > "$D/Core/Package.resolved"
commit "$D"
expect_exit 1 "an unresolvable tag stops the bump" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"

D=$(mkfixture mobile-none); mkdir -p "$D/ios"
cp "$ROOT/mobile/apps/old/mobile/ios/project.yml" "$D/ios/project.yml"; commit "$D"
expect_exit 3 "only swift-sdk pins: nothing for this surface" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"
D=$(mkfixture mobile-empty); touch "$D/README.md"; commit "$D"
expect_exit 3 "no native project at all" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"

# ─────────────────────────────────────────────────────────────────────────────
echo "--mode: the apps release line (pins/staging/)"
# ─────────────────────────────────────────────────────────────────────────────
# A cut moves the candidate set in pins/staging/ only; promotion moves the
# committed pins. The apps repository's scripts/pins.py and apply-pins.py are
# stubbed: a flat pinned.json stands for the pins in the tree, so these cases
# test fleet-pins.py's selection and file handling, not the apps parser.
mkreleaseline() {
  local d; d=$(mkfixture "$1"); mkdir -p "$d/scripts" "$d/pins/staging"
  cat > "$d/Cargo.toml" <<'EOF'
[workspace]

[workspace.dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "0.11.0-rc.1" }

[workspace.metadata.mero-apps]
min-runtime-version = "0.11.0-rc.1"
merod-image = "ghcr.io/calimero-network/merod:0.11.0-rc.1"
EOF
  cat > "$d/scripts/pins.py" <<'EOF'
import json
from pathlib import Path
LOCKFILES = ["Cargo.lock"]
def read(root):
    return json.loads((Path(root) / "pinned.json").read_text())
def write(root, values):
    cur = read(root)
    unknown = set(values) - set(cur)
    if unknown:
        raise KeyError(f"unknown pin key(s): {sorted(unknown)}")
    cur.update(values)
    (Path(root) / "pinned.json").write_text(json.dumps(cur))
def lockfiles(base):
    return [p for p in LOCKFILES if (Path(base) / p).exists()]
def pin_files(root):
    return ["pinned.json"]
EOF
  cat > "$d/scripts/apply-pins.py" <<'EOF'
import json, shutil, sys, tomllib
from pathlib import Path
root = Path(sys.argv[sys.argv.index("--root") + 1])
stage = root / "pins/staging"
if "--check" in sys.argv:
    # Stands in for the real check: the lockfile must say what pinned.json says.
    want = "# " + json.loads((root / "pinned.json").read_text()).get("Cargo.toml:workspace.dependencies.calimero-sdk", "")
    good = want in (root / "Cargo.lock").read_text()
    print("ok: stub check" if good else "error: stub check")
    sys.exit(0 if good else 1)
(root / "pinned.json").write_text(json.dumps(tomllib.loads((stage / "pins.toml").read_text())))
shutil.copy2(stage / "Cargo.lock", root / "Cargo.lock")
EOF
  printf '{}\n' > "$d/pinned.json"
  printf '# staged\n' > "$d/Cargo.lock"; printf '# staged\n' > "$d/pins/staging/Cargo.lock"
  cat > "$d/pins/staging/pins.toml" <<'EOF'
# Candidate pins (staging).
"Cargo.toml:workspace.dependencies.calimero-sdk" = "0.11.0-rc.1"
"Cargo.toml:mero-apps.merod-image" = "ghcr.io/calimero-network/merod:0.11.0-rc.1"
"Cargo.toml:mero-apps.component-core-ahead.fast" = "0.11.0-rc.3"
"pnpm-workspace.yaml:catalog.@calimero-network/mero-js" = "26.11.0"
"pnpm-workspace.yaml:catalog.@calimero-network/mero-design" = "^0.11.0-rc.1"
"pnpm-workspace.yaml:catalog.@calimero-network/mero-icons" = "0.11.0-rc.1"
"pnpm-workspace.yaml:catalogs.component.@calimero-network/mero-js" = "0.11.0-rc.1"
EOF
  printf '%s\n' "$d"
}

D=$(mkreleaseline release-cut); commit "$D"
expect_exit 0 "cut writes the staging set" env CHANGED_FILES_OUT="$ROOT/rl-changed" UNCLAIMED_OUT="$ROOT/rl-unclaimed" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
S="$D/pins/staging/pins.toml"
expect_file "$S" '"Cargo.toml:workspace.dependencies.calimero-sdk" = "0.11.0-rc.2"' "  the staging core tag moved"
expect_file "$S" '"Cargo.toml:mero-apps.merod-image" = "ghcr.io/calimero-network/merod:0.11.0-rc.2"' "  the staging image moved"
expect_file "$S" '"Cargo.toml:mero-apps.component-core-ahead.fast" = "0.11.0-rc.3"' "  a pin running ahead stays"
expect_file "$S" '"pnpm-workspace.yaml:catalogs.component.@calimero-network/mero-js" = "0.11.0-rc.1"' "  the cargo surface leaves the npm catalog"
expect_file "$S" '# Candidate pins (staging).' "  the header comment stays"
expect_file "$D/Cargo.toml" 'tag = "0.11.0-rc.1"' "  main's committed pin did not move"
expect_file "$ROOT/rl-changed" 'pins/staging/pins.toml' "  the caller stages pins/staging/pins.toml"
expect_file "$ROOT/rl-unclaimed" 'component-core-ahead.fast = 0.11.0-rc.3' "  the pin left alone is reported"
if [ "$(cd "$D" && git status --porcelain)" = " M pins/staging/pins.toml" ]; then ok "  only pins/staging/ changed"
else bad "  only pins/staging/ changed" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi
commit "$D"
expect_exit 4 "a second cut finds the staging set already there" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock

# sylence: one standalone component crate, no [workspace.dependencies], so the
# core tag in pins.toml is mero-apps.component-core-tag.
mkcomponentline() {
  local d; d=$(mkreleaseline "$1")
  cat > "$d/pins/staging/pins.toml" <<'EOF'
"Cargo.toml:mero-apps.component-core-tag" = "0.11.0-rc.1"
"Cargo.toml:mero-apps.component-min-runtime-version" = "0.11.0-rc.1"
"apps/one/logic/Cargo.toml:dependencies.calimero-sdk" = "0.11.0-rc.1"
"scripts/install-meroctl.sh:TAG" = "0.11.0-rc.1"
"pnpm-workspace.yaml:catalogs.component.@calimero-network/mero-js" = "0.11.0-rc.1"
EOF
  printf '%s\n' "$d"
}
D=$(mkcomponentline release-cut-component); commit "$D"
expect_exit 0 "cut finds the core tag in component-core-tag (no [workspace.dependencies])" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
S="$D/pins/staging/pins.toml"
expect_file "$S" '"Cargo.toml:mero-apps.component-core-tag" = "0.11.0-rc.2"' "  the staging core tag moved"
expect_file "$S" '"apps/one/logic/Cargo.toml:dependencies.calimero-sdk" = "0.11.0-rc.2"' "  the contract's SDK pin moved"
expect_file "$S" '"scripts/install-meroctl.sh:TAG" = "0.11.0-rc.2"' "  the generator pin moved"
expect_file "$S" '"pnpm-workspace.yaml:catalogs.component.@calimero-network/mero-js" = "0.11.0-rc.1"' "  the cargo surface leaves the npm catalog"
commit "$D"
bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$D" --no-lock --pkg @calimero-network/mero-js=0.11.0-rc.2 >/dev/null 2>&1
python3 -c 'import json,sys,tomllib; print(json.dumps({k: "0.11.0-rc.1" for k in tomllib.load(open(sys.argv[1],"rb"))}))' "$S" > "$D/pinned.json"
commit "$D"
expect_exit 0 "promotion reads production's core tag from component-core-tag" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D"
expect_file "$D/pinned.json" '"Cargo.toml:mero-apps.component-core-tag": "0.11.0-rc.2"' "  the committed core tag is the staged one"

# The npm packages core publishes, as fleet-bump.yml passes them (one version).
RL_NPM="--pkg @calimero-network/mero-js=0.11.0-rc.2 --pkg @calimero-network/mero-react=0.11.0-rc.2 --pkg @calimero-network/mero-design=0.11.0-rc.2 --pkg @calimero-network/mero-icons=0.11.0-rc.2"
D=$(mkreleaseline release-cut-npm); commit "$D"
expect_exit 0 "an npm cut writes the staging catalog" env UNCLAIMED_OUT="$ROOT/rl-npm-unclaimed" \
  bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$D" --no-lock $RL_NPM
S="$D/pins/staging/pins.toml"
expect_file "$S" '"pnpm-workspace.yaml:catalogs.component.@calimero-network/mero-js" = "0.11.0-rc.2"' "  the component mero-js moved"
expect_file "$S" '"pnpm-workspace.yaml:catalog.@calimero-network/mero-design" = "0.11.0-rc.2"' "  mero-design moved with the SDKs, its caret range made exact"
expect_file "$S" '"pnpm-workspace.yaml:catalog.@calimero-network/mero-icons" = "0.11.0-rc.2"' "  mero-icons moved with it (mero-design depends on it at its own version)"
expect_file "$S" '"pnpm-workspace.yaml:catalog.@calimero-network/mero-js" = "26.11.0"' "  the v1 line stays"
expect_file "$S" '"Cargo.toml:workspace.dependencies.calimero-sdk" = "0.11.0-rc.1"' "  the npm surface leaves the core tag"
expect_file "$ROOT/rl-npm-unclaimed" 'catalog.@calimero-network/mero-js = 26.11.0' "  the other line is reported as left alone"

D=$(mkreleaseline release-cut-npm-hold)
printf 'catalog:\n  "@calimero-network/mero-design": ^0.11.0-rc.1\n  "@calimero-network/mero-icons": 0.11.0-rc.1 # fleet-bump: hold\n' > "$D/pnpm-workspace.yaml"
commit "$D"
expect_exit 0 "an npm cut leaves a held catalog entry" \
  bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$D" --no-lock $RL_NPM
S="$D/pins/staging/pins.toml"
expect_file "$S" '"pnpm-workspace.yaml:catalog.@calimero-network/mero-icons" = "0.11.0-rc.1"' "  mero-icons is held (# fleet-bump: hold)"
expect_file "$S" '"pnpm-workspace.yaml:catalog.@calimero-network/mero-design" = "0.11.0-rc.2"' "  ...and mero-design still moves"

D=$(mkreleaseline release-cut-npm-newer)
sed -i.bak 's#mero-design" = "^0.11.0-rc.1"#mero-design" = "0.11.0-rc.3"#' "$D/pins/staging/pins.toml"; rm -f "$D/pins/staging/pins.toml.bak"
commit "$D"
expect_exit 0 "an npm cut leaves a pin already newer than the release" \
  bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$D" --no-lock $RL_NPM
expect_file "$D/pins/staging/pins.toml" '"pnpm-workspace.yaml:catalog.@calimero-network/mero-design" = "0.11.0-rc.3"' "  mero-design 0.11.0-rc.3 stays"

# Promotion ships exactly the set staging tested: pins and lockfiles copied,
# nothing re-resolved, and only when the staged set is the promoted version.
D=$(mkreleaseline release-promotion)
python3 -c 'import json,sys,tomllib; print(json.dumps(tomllib.load(open(sys.argv[1],"rb"))))' "$D/pins/staging/pins.toml" > "$D/pinned.json"
printf '# 0.11.0-rc.1\n' > "$D/Cargo.lock"; printf '# 0.11.0-rc.1\n' > "$D/pins/staging/Cargo.lock"
commit "$D"
bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock >/dev/null 2>&1
bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$D" --no-lock $RL_NPM >/dev/null 2>&1
printf '# 0.11.0-rc.2 resolved in staging\n' > "$D/pins/staging/Cargo.lock"
commit "$D"
expect_exit 1 "promoting a version staging does not hold is refused" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.3 --dir "$D"
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...with nothing written"
else bad "  ...with nothing written" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi
expect_exit 0 "promotion copies the staged set onto the committed pins" env CHANGED_FILES_OUT="$ROOT/rl-promoted" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D"
if python3 -c 'import json,sys,tomllib; sys.exit(json.load(open(sys.argv[1])) != tomllib.load(open(sys.argv[2],"rb")))' "$D/pinned.json" "$D/pins/staging/pins.toml"; then
  ok "  the committed pins are the staged pins"
else bad "  the committed pins are the staged pins" "$(cat "$D/pinned.json")"; fi
if cmp -s "$D/Cargo.lock" "$D/pins/staging/Cargo.lock"; then ok "  the committed lockfile is the staged one, byte for byte"
else bad "  the committed lockfile is the staged one, byte for byte" "$(cat "$D/Cargo.lock")"; fi
expect_file "$D/pins/staging/pins.toml" '"Cargo.toml:mero-apps.component-core-ahead.fast" = "0.11.0-rc.3"' "  pins/staging/ is untouched"
if (cd "$D" && git diff --quiet -- pins/staging); then ok "  ...and has no diff"
else bad "  ...and has no diff" "$(cd "$D" && git diff --stat -- pins/staging)"; fi
expect_file "$ROOT/rl-promoted" 'Cargo.lock' "  the caller stages the lockfile"
commit "$D"
expect_exit 4 "a second promotion finds main already on the staged set" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D"
expect_exit 3 "the npm leg of a promotion has nothing to do (the cargo leg copies the set)" \
  bash "$BUMP" --mode promotion --surface npm --version 0.11.0-rc.2 --dir "$D" \
    --pkg @calimero-network/mero-js=0.11.0-rc.2

D=$(mkreleaseline release-promotion-design-behind)
python3 -c 'import json,sys,tomllib; print(json.dumps(tomllib.load(open(sys.argv[1],"rb"))))' "$D/pins/staging/pins.toml" > "$D/pinned.json"
printf '# 0.11.0-rc.2 resolved in staging\n' > "$D/Cargo.lock"; printf '# 0.11.0-rc.2 resolved in staging\n' > "$D/pins/staging/Cargo.lock"
commit "$D"
bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock >/dev/null 2>&1
bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$D" --no-lock --pkg @calimero-network/mero-js=0.11.0-rc.2 >/dev/null 2>&1
commit "$D"
out=$(bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D" 2>&1); code=$?
case "$code:$out" in
  "1:"*"mero-design = ^0.11.0-rc.1 (want 0.11.0-rc.2)"*) ok "promotion refuses a staged mero-design behind the SDKs" ;;
  *) bad "promotion refuses a staged mero-design behind the SDKs" "exit $code: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-300)" ;;
esac
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...with nothing written"
else bad "  ...with nothing written" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi

expect_exit 1 "promoting a version older than production is refused (a rollback is a revert)" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.1 --dir "$D"
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...with nothing written"
else bad "  ...with nothing written" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi

# A promotion regenerates what is generated from the pins, as a bump does:
# the committed ABIs, then the web and mobile clients, with the promoted
# release's meroctl, against the copied lockfiles.
mkpromotable() {
  local d; d=$(mkreleaseline "$1")
  mkworld "$d"
  python3 -c 'import json,sys,tomllib; print(json.dumps(tomllib.load(open(sys.argv[1],"rb"))))' "$d/pins/staging/pins.toml" > "$d/pinned.json"
  printf '# 0.11.0-rc.1\n' > "$d/Cargo.lock"; printf '# 0.11.0-rc.1\n' > "$d/pins/staging/Cargo.lock"
  commit "$d" >/dev/null
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$d" --no-lock >/dev/null 2>&1
  bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$d" --no-lock $RL_NPM >/dev/null 2>&1
  printf '# 0.11.0-rc.2 resolved in staging\n' > "$d/pins/staging/Cargo.lock"
  ( cd "$d" && git add -A && git -c user.email=t@t -c user.name=t commit -qm staged )
  printf '%s\n' "$d"
}
D=$(mkpromotable release-promotion-regen)
CH="$ROOT/changed-promotion-regen.txt"
expect_exit 0 "a promotion regenerates the ABIs and clients with the promoted meroctl" \
  env PATH="$STUBS/pnpm-world:$PATH" MERO_APP_BUILD_BIN="$STUBS/meroctl-world/meroctl" CHANGED_FILES_OUT="$CH" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D"
expect_file "$D/apps/kv/logic/res/abi.json" '"world":"calimero:app@0.5.8"' "  the committed ABI is the promoted release's"
expect_file "$D/apps/kv/app/src/generated/client.ts" '// from calimero:app@0.5.8' "  ...the web client"
expect_file "$D/apps/kv/mobile/android/generated/KvClient.kt" '// from calimero:app@0.5.8' "  ...and the mobile client"
expect_file "$CH" 'apps/kv/logic/res/abi.json' "  the ABI is staged with the promotion"
expect_file "$CH" 'pinned.json' "  ...beside the copied pins"
if cmp -s "$D/Cargo.lock" "$D/pins/staging/Cargo.lock"; then ok "  the lockfile is still the staged one"
else bad "  the lockfile is still the staged one" "$(cat "$D/Cargo.lock")"; fi

D=$(mkpromotable release-promotion-regen-fails)
expect_exit 1 "a promotion whose ABIs cannot be rebuilt is refused" \
  env PATH="$STUBS/pnpm-world:$PATH" MERO_APP_BUILD_BIN="$STUBS/meroctl-nobuild/meroctl" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D"
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...and every file it wrote is put back"
else bad "  ...and every file it wrote is put back" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi

D=$(mkpromotable release-promotion-dirty); echo x >> "$D/Cargo.toml"
expect_exit 1 "a promotion refuses a tree with uncommitted changes" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D"

D=$(mkpromotable release-promotion-dry)
out=$(bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D" --dry-run 2>&1); code=$?
case "$code:$out" in
  "0:"*"ok: stub check"*) ok "a dry-run promotion runs the production check (exit 0)" ;;
  *) bad "a dry-run promotion runs the production check" "exit $code: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-200)" ;;
esac
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...and writes nothing"
else bad "  ...and writes nothing" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi
printf '# not what the pins say\n' > "$D/pins/staging/Cargo.lock"; commit "$D" >/dev/null
expect_exit 1 "a dry-run promotion whose check fails says so" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D" --dry-run

# A staged lockfile that does not agree with its pins fails the check, and the
# promotion puts back everything it wrote.
D=$(mkreleaseline release-promotion-bad)
python3 -c 'import json,sys,tomllib; print(json.dumps(tomllib.load(open(sys.argv[1],"rb"))))' "$D/pins/staging/pins.toml" > "$D/pinned.json"
commit "$D"
bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock >/dev/null 2>&1
bash "$BUMP" --surface npm --version 0.11.0-rc.2 --dir "$D" --no-lock $RL_NPM >/dev/null 2>&1
commit "$D"
expect_exit 1 "a promoted tree that fails the production check is refused" \
  bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D"
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...and restored"
else bad "  ...and restored" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi

# The apps repository's own rule decides which values move, when it has one:
# this stub's staging_bump moves the core tag only, so the image stays.
D=$(mkreleaseline release-cut-rule)
cat >> "$D/scripts/pins.py" <<'EOF2'
STAGING_PINS = "pins/staging/pins.toml"
def staging_bump(root, old, new):
    p = Path(root) / STAGING_PINS
    key = "Cargo.toml:workspace.dependencies.calimero-sdk"
    p.write_text(p.read_text().replace(f'"{key}" = "{old}"', f'"{key}" = "{new}"'))
    return [key]
EOF2
commit "$D"
expect_exit 0 "a cut asks apps' staging_bump which values move" \
  bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock
expect_file "$D/pins/staging/pins.toml" '"Cargo.toml:workspace.dependencies.calimero-sdk" = "0.11.0-rc.2"' "  the key it names moved"
expect_file "$D/pins/staging/pins.toml" '"Cargo.toml:mero-apps.merod-image" = "ghcr.io/calimero-network/merod:0.11.0-rc.1"' "  the key it does not name stayed"

expect_exit 1 "an unknown mode is refused" \
  bash "$BUMP" --mode release --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock

# Before the release line lands on apps' main: a cut still runs, on the
# committed pins as before, and says so.
D=$(mkreleaseline release-gap); rm -rf "$D/pins"; commit "$D"
out=$(bash "$BUMP" --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock 2>&1); code=$?
if [ "$code" -eq 0 ]; then ok "a cut without pins/staging/ falls back (exit 0)"
else bad "a cut without pins/staging/ falls back" "exit $code: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-160)"; fi
case "$out" in
  *"::warning::--mode cut: this apps checkout has no pins/staging/pins.toml"*) ok "  ...with a warning" ;;
  *) bad "  ...with a warning" "no warning in: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-160)" ;;
esac
expect_file "$D/Cargo.toml" 'tag = "0.11.0-rc.2"' "  ...onto the committed pins"
D=$(mkreleaseline release-gap-promotion); rm -rf "$D/pins"; commit "$D"
out=$(bash "$BUMP" --mode promotion --surface cargo --version 0.11.0-rc.2 --dir "$D" --no-lock 2>&1); code=$?
case "$code:$out" in
  "0:"*"::warning::--mode promotion: this apps checkout has no pins/staging/pins.toml"*) ok "a promotion without pins/staging/ rewrites as before, with a warning" ;;
  *) bad "a promotion without pins/staging/ rewrites as before, with a warning" "exit $code: $(printf '%s' "$out" | tr '\n' ' ' | cut -c1-160)" ;;
esac
expect_file "$D/Cargo.toml" 'tag = "0.11.0-rc.2"' "  ...onto the committed pins"

# ─────────────────────────────────────────────────────────────────────────────
echo "--mode: the apps release line's mobile set (pins/staging/mobile.toml)"
# ─────────────────────────────────────────────────────────────────────────────
# apps' pins.toml leaves the native files out, so a cut stages the mobile SDK
# version in pins/staging/mobile.toml and the native pins stay at production's;
# a promotion moves them to that version, and to no other.
mkmobileline() {
  local d; d=$(mkfixture "$1"); mkdir -p "$d/pins/staging" "$d/apps/chat/mobile/ios" "$d/apps/chat/mobile/android/gradle"
  printf '"Cargo.toml:workspace.dependencies.calimero-sdk" = "1.0.0-rc.35"\n' > "$d/pins/staging/pins.toml"
  cat > "$d/apps/chat/mobile/ios/project.yml" <<'YAML'
packages:
  MeroSwift:
    url: https://github.com/calimero-network/core
    exactVersion: 1.0.0-rc.35
YAML
  cat > "$d/apps/chat/mobile/android/gradle/libs.versions.toml" <<'TOML'
[versions]
meroSdk = "1.0.0-rc.35"

[libraries]
mero-kotlin = { module = "network.calimero:mero-kotlin", version.ref = "meroSdk" }
TOML
  printf '%s\n' "$d"
}

D=$(mkmobileline mobile-line-cut); commit "$D"
CH="$ROOT/mobile-line-cut.changed"
expect_exit 0 "a mobile cut stages the release" env CHANGED_FILES_OUT="$CH" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"
expect_file "$D/pins/staging/mobile.toml" 'version = "1.0.0-rc.36"' "  pins/staging/mobile.toml names it"
expect_file "$D/apps/chat/mobile/ios/project.yml" 'exactVersion: 1.0.0-rc.35' "  the native pins stay at production's"
expect_file "$D/apps/chat/mobile/android/gradle/libs.versions.toml" 'meroSdk = "1.0.0-rc.35"' "  ...the Kotlin one too"
if [ "$(cat "$CH")" = "pins/staging/mobile.toml" ]; then ok "  the caller stages pins/staging/mobile.toml only"
else bad "  the caller stages pins/staging/mobile.toml only" "$(tr '\n' ' ' < "$CH")"; fi
commit "$D"
expect_exit 4 "a second cut finds the release already staged" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"
expect_exit 0 "the next cut moves the staged version" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.37 --dir "$D"
expect_file "$D/pins/staging/mobile.toml" 'version = "1.0.0-rc.37"' "  ...to the new candidate"
expect_file "$D/pins/staging/mobile.toml" '# The core release the native apps' "  ...and keeps the header"
commit "$D"

expect_exit 1 "promoting a version staging does not hold is refused" \
  bash "$BUMP" --mode promotion --surface mobile --version 1.0.0-rc.36 --dir "$D"
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...with nothing written"
else bad "  ...with nothing written" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi
CH="$ROOT/mobile-line-promotion.changed"
expect_exit 0 "a mobile promotion moves the native pins to the staged version" env CHANGED_FILES_OUT="$CH" \
  bash "$BUMP" --mode promotion --surface mobile --version 1.0.0-rc.37 --dir "$D"
expect_file "$D/apps/chat/mobile/ios/project.yml" 'exactVersion: 1.0.0-rc.37' "  project.yml takes it"
expect_file "$D/apps/chat/mobile/android/gradle/libs.versions.toml" 'meroSdk = "1.0.0-rc.37"' "  libs.versions.toml takes it"
expect_absent "$CH" 'pins/staging/mobile.toml' "  pins/staging/mobile.toml is not touched"
commit "$D"
expect_exit 4 "a second promotion finds main already on it" \
  bash "$BUMP" --mode promotion --surface mobile --version 1.0.0-rc.37 --dir "$D"

D=$(mkmobileline mobile-line-older)
sed -i.bak 's/1.0.0-rc.35/1.0.0-rc.38/' "$D/apps/chat/mobile/ios/project.yml" && rm "$D/apps/chat/mobile/ios/project.yml.bak"
printf 'version = "1.0.0-rc.37"\n' > "$D/pins/staging/mobile.toml"; commit "$D"
expect_exit 1 "a mobile promotion older than a native pin is refused (a rollback is a revert)" \
  bash "$BUMP" --mode promotion --surface mobile --version 1.0.0-rc.37 --dir "$D"
if [ -z "$(cd "$D" && git status --porcelain)" ]; then ok "  ...with nothing written"
else bad "  ...with nothing written" "$(cd "$D" && git status --porcelain | tr '\n' ' ')"; fi

D=$(mkmobileline mobile-line-unstaged); commit "$D"
expect_exit 1 "a mobile promotion with nothing staged is refused" \
  bash "$BUMP" --mode promotion --surface mobile --version 1.0.0-rc.36 --dir "$D"

D=$(mkmobileline mobile-line-dry); commit "$D"
expect_exit 0 "a dry-run mobile cut" bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D" --dry-run
if [ -z "$(cd "$D" && git status --porcelain --untracked-files=all)" ]; then ok "  ...writes nothing"
else bad "  ...writes nothing" "$(cd "$D" && git status --porcelain --untracked-files=all | tr '\n' ' ')"; fi

D=$(mkfixture mobile-line-none); mkdir -p "$D/pins/staging"
printf '"Cargo.toml:workspace.dependencies.calimero-sdk" = "1.0.0-rc.35"\n' > "$D/pins/staging/pins.toml"; commit "$D"
expect_exit 3 "a mobile cut on a release line with no native app does not apply" \
  bash "$BUMP" --surface mobile --version 1.0.0-rc.36 --dir "$D"

# ─────────────────────────────────────────────────────────────────────────────
echo "a major is crossed, and written to MAJORS_OUT for the breaking flag"
# ─────────────────────────────────────────────────────────────────────────────
D=$(mkfixture major-cargo); mkdir -p "$D/logic"
cat > "$D/logic/Cargo.toml" <<'EOF'
[dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "1.4.0" }

[package.metadata.calimero]
min-runtime-version = "1.4.0"
EOF
commit "$D"
expect_exit 0 "a cargo pin moves across a major" \
  env MAJORS_OUT="$ROOT/majors-cargo" bash "$BUMP" --surface cargo --version 2.0.0-rc.60 --dir "$D" --no-lock
expect_file "$D/logic/Cargo.toml" 'tag = "2.0.0-rc.60"' "  the pin moved, not skipped"
expect_file "$ROOT/majors-cargo" 'logic/Cargo.toml (calimero-network/core): 1.4.0 -> 2.0.0-rc.60' "  the crossing is recorded"

D=$(mkfixture major-same); mkdir -p "$D/logic"
cat > "$D/logic/Cargo.toml" <<'EOF'
[dependencies]
calimero-sdk = { git = "https://github.com/calimero-network/core", tag = "1.0.0-rc.44" }

[package.metadata.calimero]
min-runtime-version = "1.0.0-rc.44"
EOF
commit "$D"
expect_exit 0 "a bump within a major" \
  env MAJORS_OUT="$ROOT/majors-same" bash "$BUMP" --surface cargo --version 1.0.0 --dir "$D" --no-lock
if [ -f "$ROOT/majors-same" ] && [ ! -s "$ROOT/majors-same" ]; then ok "  records no crossing"
else bad "  records no crossing" "MAJORS_OUT: $(cat "$ROOT/majors-same" 2>/dev/null || echo missing)"; fi

D=$(mkfixture major-tee); mkversions "$D" 2.3.56 1.9.0
expect_exit 0 "the tee merod moves across a major" \
  env MAJORS_OUT="$ROOT/majors-tee" bash "$BUMP" --surface tee --version 2.0.0-rc.61 --dir "$D"
expect_file "$ROOT/majors-tee" 'mero-tee/versions.json merodVersion: 1.9.0 -> 2.0.0-rc.61' "  the crossing is recorded"

echo
echo "$PASS passed, $FAIL failed"
[ "$FAIL" -eq 0 ]
