#!/usr/bin/env python3
"""Decide which CI jobs a change can affect.

A job is scoped by what it builds: the workspace packages it compiles, followed
through scripts/path-dep-closure.py (normal and build dependencies, plus the
roots' own dev-dependencies for a job that runs their tests), and the files it
reads beyond them. A change runs the job when it touches any of those, or a file
every job depends on (the lockfile, the root manifest, the toolchain, this
script, the workflow itself).

Documentation is inert: a Markdown file that no code reads changes no build,
test or bundle, so it runs nothing. Markdown that IS read counts as code:
anything named by include_str!/include_bytes! in a Rust source, and every
`guide`/`readme` a Cargo manifest names (a bundle embeds its guide).

A workflow that must report a required check on every PR (ci-checks.yml's `Rust`)
runs on every PR and asks this for a whole-workflow verdict instead of using a
`paths:` filter, which would need a stub workflow to report the check whenever it
skipped: `rust` is true when any non-documentation file matches what that
workflow used to filter on.

Reads changed paths on stdin, one per line. Prints `<job>=true|false` for every
job of the workflow, and the reasons on stderr. Fails closed: no input, an
error, or a path it cannot place runs every job.

For ci-checks it also prints `test_filter=<nextest filterset>`: the tests `Rust tests`
runs, which are those of the changed workspace crates and of every crate depending
on them (nextest's `rdeps`, dev-dependencies included). It is empty, running every
test, whenever a change reaches beyond that graph: a file outside a workspace
crate (apps, fixtures, scripts, the OpenAPI document), an input of every job, or a
crate the test guests compile from (they build against it outside cargo's graph of
the workspace). Master's push runs every test whatever the filter says.

Usage: ci-scope.py [--workflow ci-checks] < changed-paths
"""

from __future__ import annotations

import fnmatch
import importlib.util
import re
import subprocess
import sys
import tomllib
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree

_spec = importlib.util.spec_from_file_location("path_dep_closure", ROOT / "scripts" / "path-dep-closure.py")
path_dep_closure = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(path_dep_closure)

DOC_SUFFIXES = (".md", ".mdx")

# Inputs of every scoped job.
EVERY_JOB = (
    "Cargo.lock",
    "Cargo.toml",
    "rust-toolchain.toml",
    ".cargo/*",
    ".github/workflows/ci-checks.yml",
    ".github/actions/setup-rust-ci/*",
    ".github/actions/rust-toolchain/*",
    "scripts/ci-scope.py",
    "scripts/path-dep-closure.py",
)



# workflow -> (its whole-workflow job, the inputs that run it)
WORKFLOWS = {
    "ci-checks": (
        "rust",
        (
            *EVERY_JOB,
            "crates/*",
            "apps/*",
            "sdks/plugins/*",
            "*.md",  # meroctl's doc-commands test parses every one
            "*.mdx",
            # Every script ci-checks.yml runs (ci-scope-test.py keeps this complete),
            # and what those scripts read.
            "scripts/check-like-ci.py",
            "scripts/check-naming.sh",
            "scripts/check-publishable-crates.py",
            "scripts/check-command-clock.py",
            "scripts/check-command-clock.allow",
            "scripts/tests/check-command-clock-test.py",
            "scripts/check-no-user-data-at-info.py",
            "scripts/check-no-user-data-at-info.allow",
            "scripts/tests/check-no-user-data-at-info-test.py",
            "scripts/check-rust-cache-groups.py",
            "scripts/check-scenario-discovery.py",
            "scripts/tests/check-like-ci.test.sh",
            "scripts/tests/generate-openapi-retry.test.sh",
            "scripts/tests/upgrade-path-cache-marker.test.sh",
            "scripts/tests/upgrade-path-pin.test.sh",
            "scripts/is-release-cut.sh",
            "scripts/tests/is-release-cut.test.sh",
            "sdks/clients/mero-swift/scripts/generate-openapi.sh",
            "scripts/tests/ci-scope-test.py",
            "scripts/tests/ci-paths-test.py",
            "scripts/tests/path-dep-closure-test.py",
            "scripts/test-sqlite-guest.sh",
            "scripts/install.sh",
            "scripts/tests/install-test.sh",
            "scripts/wit-cutover.py",
            "scripts/tests/wit-cutover-test.py",
            # calimero-node's openapi test compares it with what the registry builds.
            "docs/public/openapi.json",
            "compat.yaml",  # the baseline the compatibility check reads
            "scripts/check-api-compat.py",
            "scripts/tests/check-api-compat-test.py",
            "scripts/check-compat-door.py",
            "scripts/check-trust-boundary.py",
            "scripts/check-storage-cost.py",
            "scripts/tests/check-compat-door-test.py",
            "scripts/check-app-lockfiles.py",
            "scripts/tests/check-app-lockfiles-test.py",
            "scripts/check-replay-fixture.py",
            "scripts/tests/check-replay-fixture-test.py",
            "scripts/fetch-release-app.py",
            "scripts/tests/fetch-release-app-test.py",
            "scripts/release-cut.py",
            "scripts/tests/release-cut-test.py",
            "scripts/release-diff.py",
            "scripts/tests/release-diff-test.py",
            "scripts/close-superseded-pins.py",
            "scripts/tests/close-superseded-pins-test.py",
            "scripts/pin-pull-request.py",
            "scripts/tests/pin-pull-request-test.py",
            ".github/workflows/fleet-bump.yml",
            ".github/workflows/upgrade-from-pin.yml",
            ".github/upgrade-from",
            "scripts/fetch-release.sh",
            "scripts/build-release-fixtures.sh",
            "scripts/build-upgrade-deep-fixtures.sh",
            "scripts/upgrade-dev-bundle.py",
            "scripts/upgrade-path.sh",
        ),
    ),
}


# ci-checks.yml job -> (package dirs it builds, whether their dev-dependencies count, extra
# globs). A job that builds only part of the workspace goes here, scoped by what it compiles.
JOBS: dict = {
    # Rust standalone apps: every app under apps/ that depends on the component SDK, built,
    # tested and linted against this tree's SDK. The apps reach the workspace only through
    # these crates (path dependencies); the apps themselves are the rest.
    "standalone_apps": (
        lambda: [
            "crates/sdk",
            "crates/sdk-macros",
            "crates/app-wit",
            "crates/app-build",
            "crates/app-engine-wasmtime",
            "crates/app-host",
        ],
        False,
        ("apps/*",),
    ),
    # The upgrade path: a cluster on the pinned release rolled onto this tree's merod.
    # merod's closure is every crate a node runs (node, storage, the log, the runtime,
    # sealed, attestation); the test and the scripts it runs are the rest. The old
    # release's fixtures come from its tag, so this tree's copies of them do not count.
    "upgrade_path": (
        # apps/fixture-kv: this tree's kv, the release the app upgrades to.
        lambda: ["crates/merod", "crates/meroctl", "crates/meroctl/sign", "crates/app-build", "apps/fixture-kv"],
        False,
        (
            ".github/upgrade-from",
            "compat.yaml",
            "crates/node/tests/fault/*",
            "scripts/fetch-release.sh",
            "scripts/is-release-cut.sh",
            "scripts/build-release-fixtures.sh",
            "scripts/build-upgrade-deep-fixtures.sh",
            "scripts/upgrade-dev-bundle.py",
            "scripts/upgrade-path.sh",
        ),
    ),
}


def tracked(pattern):
    out = subprocess.run(["git", "ls-files", "--", pattern], cwd=ROOT, check=True, capture_output=True, text=True)
    return out.stdout.split()


def code_read_docs():
    """Markdown some build, test or bundle reads, as repo-relative paths."""
    found = set()
    include = re.compile(r'include_(?:str|bytes)!\s*\(\s*"([^"]+)"')
    for source in tracked("*.rs"):
        text = (ROOT / source).read_text(encoding="utf-8", errors="replace")
        for target in include.findall(text):
            found.add((ROOT / source).parent / target)
    for manifest_path in tracked("*Cargo.toml"):
        with (ROOT / manifest_path).open("rb") as fh:
            meta = tomllib.load(fh)
        base = (ROOT / manifest_path).parent
        for table in (meta.get("package", {}), meta.get("workspace", {}).get("package", {})):
            if isinstance(table.get("readme"), str):
                found.add(base / table["readme"])
        for owner in (meta.get("package", {}), meta.get("workspace", {})):
            guide = owner.get("metadata", {}).get("calimero", {}).get("guide")
            if isinstance(guide, str):
                found.add(base / guide)
    docs = set()
    for path in found:
        resolved = path.resolve()
        if resolved.suffix in DOC_SUFFIXES and resolved.is_relative_to(ROOT):
            docs.add(resolved.relative_to(ROOT).as_posix())
    return docs


def is_doc_checked(path):
    """Markdown meroctl's doc-commands test parses (every tracked file but a changelog)."""
    return path.endswith(DOC_SUFFIXES) and not path.endswith("CHANGELOG.md")


def is_inert(path, read_docs):
    return path.endswith(DOC_SUFFIXES) and path not in read_docs and not is_doc_checked(path)


def package_dirs():
    """Every directory holding a Cargo.toml, nested ones included (an app's own crates)."""
    return {Path(m).parent.as_posix() for m in tracked("*Cargo.toml")}


def owner(path, packages):
    """The deepest package directory holding `path`, so a nested package owns its own files."""
    best = None
    for d in packages:
        if (d == "." or path.startswith(d + "/")) and (best is None or len(d) > len(best)):
            best = d
    return best


def matches(path, globs):
    # fnmatch's `*` crosses `/`, so `apps/*` covers everything under apps/.
    return any(fnmatch.fnmatchcase(path, g) for g in globs)


def decide(paths, workflow):
    """{job: (runs, reason)} for the given changed paths."""
    whole, inputs = WORKFLOWS[workflow]
    jobs = [whole, *(JOBS if workflow == "ci-checks" else ())]
    read_docs = code_read_docs()
    code = [p for p in paths if not is_inert(p, read_docs)]
    if not code:
        return {job: (False, f"only documentation changed ({len(paths)} files)") for job in jobs}
    verdicts = {}
    hit = next((p for p in code if matches(p, inputs)), None)
    verdicts[whole] = (True, f"{hit} is an input") if hit else (False, "none of its inputs changed")
    if workflow != "ci-checks":
        return verdicts
    every = [p for p in code if matches(p, EVERY_JOB)]
    packages = package_dirs()
    owners = {p: owner(p, packages) for p in code}
    for job, (roots, dev, extra) in JOBS.items():
        if every:
            verdicts[job] = (True, f"{every[0]} is an input of every job")
            continue
        directories = set(path_dep_closure.closure(roots(), dev))
        hit = next((p for p in code if owners[p] in directories or matches(p, extra)), None)
        verdicts[job] = (True, f"{hit} is an input") if hit else (False, "none of its inputs changed")
    return verdicts


def workspace_members():
    """{directory: package name} of the root workspace's members."""
    members = manifest_toml(ROOT / "Cargo.toml").get("workspace", {}).get("members", [])
    found = {}
    for member in members:
        directory = Path(member).as_posix().removeprefix("./")
        found[directory] = manifest_toml(ROOT / directory / "Cargo.toml")["package"]["name"]
    return found


def manifest_toml(path):
    with path.open("rb") as fh:
        return tomllib.load(fh)


def test_filter(paths):
    """(nextest filterset or "" for every test, reason) for `Rust tests`."""
    read_docs = code_read_docs()
    code = [p for p in paths if not is_inert(p, read_docs)]
    if not code:
        return "", "only documentation changed"
    every = next((p for p in code if matches(p, EVERY_JOB)), None)
    if every:
        return "", f"{every} is an input of every job"
    members = workspace_members()
    guest_crates = set(path_dep_closure.closure(JOBS["standalone_apps"][0](), False))
    packages = package_dirs()
    names = set()
    for path in code:
        if is_doc_checked(path):
            names.add("meroctl")
            continue
        directory = owner(path, packages)
        if directory in guest_crates:
            return "", f"{path} is in a crate the test guests compile from"
        if directory not in members:
            return "", f"{path} is outside the workspace's crates"
        names.add(members[directory])
    # No spaces: the workflow and its test read `key=value` words.
    return "|".join(f"rdeps(={name})" for name in sorted(names)), f"tests of {', '.join(sorted(names))} and their dependents"


def main():
    args = sys.argv[1:]
    workflow = args[args.index("--workflow") + 1] if "--workflow" in args else "ci-checks"
    if workflow not in WORKFLOWS:
        print(f"unknown workflow {workflow!r}; known: {', '.join(WORKFLOWS)}", file=sys.stderr)
        return 2
    whole = WORKFLOWS[workflow][0]
    jobs = [whole, *(JOBS if workflow == "ci-checks" else ())]
    paths = [line.strip() for line in sys.stdin if line.strip()]
    try:
        if not paths:
            raise ValueError("no changed paths given")
        verdicts = decide(paths, workflow)
    except Exception as e:  # every failure runs every job: skipping is the silent direction
        print(f"failing closed: {e}", file=sys.stderr)
        verdicts = {job: (True, "failing closed") for job in jobs}
    for job, (runs, reason) in verdicts.items():
        print(f"{job}: {'runs' if runs else 'skips'} - {reason}", file=sys.stderr)
        print(f"{job}={'true' if runs else 'false'}")
    if workflow == "ci-checks":
        try:
            if not paths:
                raise ValueError("no changed paths given")
            selected, reason = test_filter(paths)
        except Exception as e:  # every test, as above
            selected, reason = "", f"failing closed: {e}"
        print(f"test_filter: {selected or 'every test'} - {reason}", file=sys.stderr)
        print(f"test_filter={selected}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
