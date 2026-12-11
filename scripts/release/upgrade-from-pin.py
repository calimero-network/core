#!/usr/bin/env python3
"""Point the upgrade path at a candidate a cut just published.

    upgrade-from-pin.py VERSION --release RELEASE.json [--write] [--body FILE] [--github-output FILE]

After `release.yml` publishes the candidate VERSION (`X.Y.Z-rc.N`), its
`upgrade-from-pin.yml` job runs this on master's tree and opens the pull request
`chore(release): upgrade path from VERSION` with what it writes:

  - `.github/upgrade-from` names VERSION (the `Upgrade path` job of every PR then rolls a
    cluster on VERSION onto the PR's merod), and
  - compat.yaml's `upgrade_from` lists VERSION, so the next cut is an in-place upgrade from
    it (`Release cut compatibility` reads that list, and mdma offers only the jumps it lists).
    Any build a declared hard cutover is newer than is dropped from the list: it cannot
    roll in place onto anything that carries the cutover.

RELEASE.json is `gh release view VERSION --json tagName,isDraft,assets`: VERSION must be a
published release (not a draft) whose every asset the upgrade path downloads
(scripts/fetch-release.sh, on the job's linux x86_64 runner and the other Linux triple) is
uploaded. Anything else fails (exit 1): the release is not published yet.

It writes nothing, and says why (`action=skip`), when

  - the pin already names VERSION, or a later release (a re-run of an older cut's run);
  - compat.yaml declares a hard cutover newer than VERSION: master no longer reads what
    VERSION writes, so VERSION cannot be listed in `upgrade_from` (mdma would roll clusters
    across the cutover in place), and a pin outside `upgrade_from` fails `compat.py check`.
    `.github/upgrade-from` keeps its `hard-cutover:` line, and the next cut is a flag day
    for clusters on VERSION, which `Release cut compatibility` makes its PR acknowledge.

Otherwise (`action=open`) the edited tree must pass `compat.py check`, or it fails.
`--write` writes the two files; `--body` writes the pull request's body; `--github-output`
appends `action`, `title`, `branch` and `reason` for the workflow. See RELEASING.md,
"The upgrade path pin".
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import re
import sys
import tempfile
from dataclasses import dataclass, field
from pathlib import Path

import yaml

HERE = Path(__file__).resolve().parent
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
_spec = importlib.util.spec_from_file_location("compat", HERE / "compat.py")
compat = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(compat)

TITLE = "chore(release): upgrade path from {v}"
BRANCH = "chore/upgrade-from-{v}"
# What scripts/fetch-release.sh downloads for the Linux runners the upgrade path runs on.
TRIPLES = ("x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu")
REQUIRED_ASSETS = ("SHA256SUMS", "kv-store-test-fixture.mpk") + tuple(
    f"{binary}_{triple}.tar.gz" for binary in ("merod", "meroctl") for triple in TRIPLES
)
UPGRADE_FROM_LINE = re.compile(r"^upgrade_from:.*$", re.M)


class PinError(Exception):
    pass


@dataclass
class Plan:
    action: str  # "open" or "skip"
    reason: str
    pin_text: str = ""
    compat_text: str = ""
    upgrade_from: list[str] = field(default_factory=list)
    dropped: list[str] = field(default_factory=list)


def release_problems(version: str, release: dict) -> list[str]:
    """Why `release` (gh release view --json tagName,isDraft,assets) is not VERSION published."""
    if release.get("tagName") != version:
        return [f"the release read is {release.get('tagName')!r}, not {version}"]
    if release.get("isDraft"):
        return [f"release {version} is a draft"]
    uploaded = {a.get("name") for a in release.get("assets") or [] if a.get("state", "uploaded") == "uploaded"}
    missing = [name for name in REQUIRED_ASSETS if name not in uploaded]
    return [f"release {version} has no uploaded {name}" for name in missing]


def pin_lines(text: str) -> tuple[int, str]:
    """The index and text of .github/upgrade-from's pin: its first line that is no comment."""
    for i, line in enumerate(text.splitlines()):
        if line.strip() and not line.strip().startswith("#"):
            return i, line.strip()
    raise PinError(".github/upgrade-from names no release")


def write_pin(text: str, version: str) -> str:
    i, _ = pin_lines(text)
    lines = text.splitlines()
    lines[i] = version
    return "\n".join(lines) + "\n"


def write_upgrade_from(text: str, versions: list[str]) -> str:
    """compat.yaml with its `upgrade_from` replaced, every comment and other key as it was."""
    lines = text.splitlines()
    starts = [i for i, line in enumerate(lines) if UPGRADE_FROM_LINE.match(line)]
    if len(starts) != 1:
        raise PinError("compat.yaml has no single top-level `upgrade_from:` line")
    start = end = starts[0]
    if lines[start].split(":", 1)[1].strip() == "":
        # A block list: its `- ...` items (and blank lines among them) follow.
        while end + 1 < len(lines) and (lines[end + 1].startswith((" ", "-")) or not lines[end + 1].strip()):
            end += 1
        while end > start and not lines[end].strip():
            end -= 1
    if versions:
        block = ["upgrade_from:"] + [f'  - "{v}"' for v in versions]
    else:
        block = ["upgrade_from: []"]
    return "\n".join(lines[:start] + block + lines[end + 1 :]) + "\n"


def plan(version: str, release: dict, pin_text: str, compat_text: str, workspace: str) -> Plan:
    key = compat.key
    if not compat.VERSION_RE.match(version):
        raise PinError(f"{version!r} is not a version like 1.0.0-rc.47")
    problems = release_problems(version, release)
    if problems:
        raise PinError("; ".join(problems))

    data = _validated(compat_text)
    _, pinned = pin_lines(pin_text)
    title = TITLE.format(v=version)

    if not pinned.startswith("hard-cutover:"):
        if key(pinned) == key(version) and any(key(v) == key(version) for v in data["upgrade_from"]):
            return Plan("skip", f".github/upgrade-from already pins {version} and compat.yaml lists it")
        if key(pinned) > key(version):
            return Plan("skip", f".github/upgrade-from already pins {pinned}, a later release than {version}")

    newer = [b for b in data["breaks"] if b["kind"] == "hard-cutover" and key(b["since"]) > key(version)]
    if newer:
        named = "; ".join(f"since {b['since']} {b['ref'] or '(no ref)'}" for b in newer)
        return Plan(
            "skip",
            f"compat.yaml declares a hard cutover newer than {version} ({named}): master does not read what "
            f"{version} wrote, so {version} is not listed in upgrade_from (mdma would roll clusters across the "
            "cutover in place) and .github/upgrade-from keeps its hard-cutover line. The next cut is a flag day "
            f"for clusters on {version}; its PR acknowledges it (RELEASING.md, \"Cutting a flag day\").",
        )

    cutovers = [key(b["since"]) for b in data["breaks"] if b["kind"] == "hard-cutover"]
    kept = [v for v in data["upgrade_from"] if not any(c > key(v) for c in cutovers) and key(v) != key(version)]
    dropped = [v for v in data["upgrade_from"] if v not in kept and key(v) != key(version)]
    upgrade_from = sorted(kept + [version], key=key)

    new_pin = write_pin(pin_text, version)
    new_compat = write_upgrade_from(compat_text, upgrade_from)
    new_data = _validated(new_compat)
    if [key(v) for v in new_data["upgrade_from"]] != [key(v) for v in upgrade_from]:
        raise PinError("compat.yaml's upgrade_from did not read back as written")
    problems = compat.check(new_data, pin_lines(new_pin)[1], workspace)
    if problems:
        raise PinError("after the edit, compat.py check fails: " + "; ".join(problems))
    was = "hard-cutover" if pinned.startswith("hard-cutover:") else pinned
    reason = f"{title}: .github/upgrade-from {was} -> {version}; upgrade_from {upgrade_from}"
    return Plan("open", reason, new_pin, new_compat, upgrade_from, dropped)


def _validated(text: str) -> dict:
    """compat.yaml's text, checked as compat.py loads the file."""
    with tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=True) as f:
        f.write(text)
        f.flush()
        return compat.load(Path(f.name))


def body(version: str, previous_pin: str, p: Plan) -> str:
    was = "a `hard-cutover:` line" if previous_pin.startswith("hard-cutover:") else f"`{previous_pin}`"
    lines = [
        f"The cut {version} is published: its release carries every asset the upgrade path downloads "
        f"({', '.join(f'`{a}`' for a in REQUIRED_ASSETS)}), and `scripts/fetch-release.sh {version}` "
        "fetched and checked them against its `SHA256SUMS`.",
        "",
        f"- `.github/upgrade-from`: {was} -> `{version}`. From here, every PR's `Upgrade path` job rolls a cluster "
        f"on {version} onto the PR's `merod`; this PR's own run is the first.",
        f"- `compat.yaml` `upgrade_from`: {', '.join(f'`{v}`' for v in p.upgrade_from)}. The next cut is tested as "
        f"an in-place upgrade from {version} (`Upgrade range` on its PR), `Release cut compatibility` finds "
        f"{version} listed, and mdma offers clusters on it the jump in place.",
        f"- `crates/node/tests/fixtures/upgrade/{version}`: {version}'s replay fixture, recorded by the workflow "
        f"with {version}'s own binaries (`crates/node/tests/fault/upgrade_fixture.py`). `upgrade_replay` replays "
        "it on this tree, and `scripts/check-replay-fixture.py` requires it of the pin.",
    ]
    if p.dropped:
        lines.append(
            f"- Dropped from `upgrade_from`: {', '.join(f'`{v}`' for v in p.dropped)}: a declared hard cutover "
            "is newer than each, so none rolls in place onto this tree."
        )
    lines += [
        "",
        "`python3 scripts/release/compat.py check` passes on this tree.",
        "",
        "Opened by `.github/workflows/upgrade-from-pin.yml` (called by `release.yml` once the cut's binaries and "
        f"kv fixture are uploaded) on the branch `{BRANCH.format(v=version)}`, which a re-run rebuilds from "
        "master: push fixes to a branch of your own. A later cut's pull request closes this one "
        "(`scripts/close-superseded-pins.py --kind upgrade-from`). See RELEASING.md, \"The upgrade path pin\".",
    ]
    return "\n".join(lines) + "\n"


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("version")
    ap.add_argument("--release", type=Path, required=True, help="gh release view VERSION --json tagName,isDraft,assets")
    ap.add_argument("--write", action="store_true", help="write .github/upgrade-from and compat.yaml")
    ap.add_argument("--body", type=Path, help="write the pull request body here")
    ap.add_argument("--github-output", type=Path, help="append action, title, branch and reason here")
    ap.add_argument("--compat", type=Path, default=compat.COMPAT)
    ap.add_argument("--upgrade-from-file", type=Path, default=compat.UPGRADE_FROM)
    ap.add_argument("--cargo-toml", type=Path, default=compat.CARGO_TOML)
    args = ap.parse_args(argv)
    try:
        release = json.loads(args.release.read_text())
        pin_text = args.upgrade_from_file.read_text()
        p = plan(args.version, release, pin_text, args.compat.read_text(), compat.workspace_version(args.cargo_toml))
    except (PinError, compat.CompatError, OSError, ValueError, yaml.YAMLError) as e:
        print(f"::error::upgrade-from-pin: {e}", file=sys.stderr)
        return 1

    print(f"action={p.action}")
    print(f"{'::notice::' if p.action == 'skip' else ''}{p.reason}")
    if p.action == "open":
        if args.write:
            args.upgrade_from_file.write_text(p.pin_text)
            args.compat.write_text(p.compat_text)
        if args.body:
            args.body.write_text(body(args.version, pin_lines(pin_text)[1], p))
    if args.github_output:
        with args.github_output.open("a") as out:
            out.write(f"action={p.action}\n")
            out.write(f"title={TITLE.format(v=args.version)}\n")
            out.write(f"branch={BRANCH.format(v=args.version)}\n")
            out.write(f"reason={p.reason}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
