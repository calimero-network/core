#!/usr/bin/env python3
"""Reads compat.yaml: the upgrade-from range, the declared breaks, which part moves.

    compat.py check
        Fails unless compat.yaml is well formed and agrees with the tree: `version` is
        the workspace's X.Y.Z, .github/upgrade-from names a build in `upgrade_from` (or
        declares a cutover, and then `upgrade_from` is empty and the newest break is a
        hard cutover), no build in `upgrade_from` is older than a declared hard cutover
        (it cannot roll in place across it), and a break after `baseline` moves the major
        exactly once.

    compat.py upgrade-from [--json]
        The builds CI runs the upgrade path from, one per line (or a JSON list).

    compat.py part
        Which part of the version this line moves from `baseline`: major, or `minor
        or patch` (the branch decides: a freeze moves the minor, a hotfix the patch).

    compat.py cutover-pin [--newest TAG] [--published-fatal]
        Exit 1 when a `hard-cutover:` pin in .github/upgrade-from is refused: `baseline`
        is set and this line does not move the major. When TAG (the newest published
        version) is the cut that carries the newest hard-cutover break or later, the pin
        is due to move to a version: a warning, and exit 1 with --published-fatal (the
        release-cut PR), so every PR is not red between a cut's tag and its pin PR.

    compat.py cutovers FROM TO
        The hard-cutover breaks a move from build FROM to build TO crosses, one per
        line. Exit 4 when there is at least one (a flag day), 0 when there is none.

    compat.py baseline [--newest TAG] [--fatal]
        Warn when TAG (the newest published version) is a final release from 1.0.0 on and
        `baseline` is still null: promoting 1.0.0 does not set it, so the major-only rules
        would stay off. With --fatal (the release-cut PR) it exits 1.

    compat.py notes FROM TO
        The breaks of every kind in (FROM, TO], as Markdown for a promotion PR.

Versions order on the clean version, then the build counter (`1.0.0-rc.41` and
`1.0.0+rc.41` are one build; a clean `1.0.0` with no counter is after every
`1.0.0-rc.N`). See RELEASING.md, "compat.yaml".
"""

from __future__ import annotations

import argparse
import json
import re
import sys
from pathlib import Path

import yaml

ROOT = Path(__file__).resolve().parent.parent.parent
COMPAT = ROOT / "compat.yaml"
UPGRADE_FROM = ROOT / ".github" / "upgrade-from"
CARGO_TOML = ROOT / "Cargo.toml"

KINDS = ("hard-cutover", "client-visible", "deprecation")
MAJOR_KINDS = ("hard-cutover", "client-visible")
KEYS = {"schema", "version", "baseline", "support_window_days", "upgrade_from", "downgrade_to", "breaks"}
BREAK_KEYS = {"since", "kind", "ref", "why"}
VERSION_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:[-+]rc\.(\d+))?$")
CLEAN_RE = re.compile(r"^\d+\.\d+\.\d+$")


class CompatError(Exception):
    pass


def key(version: str) -> tuple:
    """Order: the clean version, then the build counter; a clean version with no counter last."""
    m = VERSION_RE.match(str(version).strip())
    if not m:
        raise CompatError(f"{version!r} is not a version like 1.0.0, 1.0.0-rc.41 or 1.0.0+rc.41")
    build = int(m.group(4)) if m.group(4) is not None else float("inf")
    return (int(m.group(1)), int(m.group(2)), int(m.group(3)), build)


def clean(version: str) -> str:
    key(version)
    return re.split(r"[-+]", str(version).strip(), maxsplit=1)[0]


def load(path: Path = COMPAT) -> dict:
    data = yaml.safe_load(path.read_text())
    if not isinstance(data, dict):
        raise CompatError(f"{path.name} is not a mapping")
    extra, missing = set(data) - KEYS, KEYS - set(data)
    if extra or missing:
        raise CompatError(f"{path.name}: unknown keys {sorted(extra)}, missing keys {sorted(missing)}")
    if data["schema"] != 1:
        raise CompatError(f"{path.name}: schema {data['schema']!r} is not 1")
    if not isinstance(data["version"], str) or not CLEAN_RE.match(data["version"]):
        raise CompatError(f"{path.name}: version {data['version']!r} is not X.Y.Z")
    if data["baseline"] is not None and (not isinstance(data["baseline"], str) or not CLEAN_RE.match(data["baseline"])):
        raise CompatError(f"{path.name}: baseline {data['baseline']!r} is not X.Y.Z or null")
    if not isinstance(data["support_window_days"], int) or data["support_window_days"] <= 0:
        raise CompatError(f"{path.name}: support_window_days must be a positive number of days")
    if not isinstance(data["upgrade_from"], list):
        raise CompatError(f"{path.name}: upgrade_from must be a list (empty across a cutover)")
    for v in data["upgrade_from"]:
        if not isinstance(v, str):
            raise CompatError(f"{path.name}: upgrade_from entry {v!r} must be a quoted version")
        key(v)
    if len(set(map(key, data["upgrade_from"]))) != len(data["upgrade_from"]):
        raise CompatError(f"{path.name}: upgrade_from lists a build twice")
    if data["downgrade_to"] is not None:
        key(data["downgrade_to"])
    if not isinstance(data["breaks"], list):
        raise CompatError(f"{path.name}: breaks must be a list")
    previous = None
    for b in data["breaks"]:
        if not isinstance(b, dict) or set(b) != BREAK_KEYS:
            raise CompatError(f"{path.name}: each break has exactly {sorted(BREAK_KEYS)}: {b!r}")
        if b["kind"] not in KINDS:
            raise CompatError(f"{path.name}: break kind {b['kind']!r} is not one of {KINDS}")
        if not isinstance(b["why"], str) or not b["why"].strip():
            raise CompatError(f"{path.name}: the break since {b['since']} says no why")
        k = key(b["since"])
        if previous is not None and k < previous:
            raise CompatError(f"{path.name}: breaks are oldest first; {b['since']} comes after a newer one")
        previous = k
    return data


def pinned_upgrade_from(path: Path = UPGRADE_FROM) -> str:
    for line in path.read_text().splitlines():
        line = line.strip()
        if line and not line.startswith("#"):
            return line
    raise CompatError(f"{path} names no release")


def workspace_version(path: Path = CARGO_TOML) -> str:
    text = path.read_text()
    section = re.search(r"^\[workspace\.metadata\.workspaces\]\s*$(.*?)(?=^\[|\Z)", text, re.M | re.S)
    m = section and re.search(r'^version\s*=\s*"([^"]+)"', section.group(1), re.M)
    if not m:
        raise CompatError("Cargo.toml has no [workspace.metadata.workspaces] version")
    return m.group(1)


def part(data: dict) -> str:
    base = data["baseline"]
    if base is None:
        return "minor or patch"
    after = [b for b in data["breaks"] if b["kind"] in MAJOR_KINDS and key(b["since"]) > key(base)]
    return "major" if after else "minor or patch"


def baseline_pin_problems(data: dict) -> list[str]:
    """Why a `hard-cutover:` pin is refused: a baseline and no major move."""
    if data["baseline"] is not None and part(data) != "major":
        return [
            f"a hard-cutover pin is refused after baseline {data['baseline']} unless the line moves the major: "
            "roll in place from a release, or declare the break and move the major"
        ]
    return []


def published_pin_problems(data: dict, newest: str) -> list[str]:
    """Why a `hard-cutover:` pin is due to move: the cut that carries the break is already published."""
    cuts = [b["since"] for b in data["breaks"] if b["kind"] == "hard-cutover"]
    if newest and cuts and key(newest) >= key(latest := max(cuts, key=key)):
        return [f"{newest} is published and carries the cutover since {latest}: pin a version (RELEASING.md, \"The upgrade path pin\")"]
    return []


def cutover_pin_problems(data: dict, newest: str) -> list[str]:
    """Every reason a `hard-cutover:` pin is refused or due to move."""
    return baseline_pin_problems(data) + published_pin_problems(data, newest)


def check(data: dict, upgrade_from: str, workspace: str) -> list[str]:
    problems = []
    if clean(workspace) != data["version"]:
        problems.append(f"compat.yaml's version {data['version']} is not the workspace's {clean(workspace)} (Cargo.toml)")
    if upgrade_from.startswith("hard-cutover:"):
        if data["upgrade_from"]:
            problems.append(".github/upgrade-from declares a hard cutover, so compat.yaml's upgrade_from must be empty")
        if not data["breaks"] or data["breaks"][-1]["kind"] != "hard-cutover":
            problems.append(".github/upgrade-from declares a hard cutover that compat.yaml's breaks do not end with")
    elif not any(key(upgrade_from) == key(v) for v in data["upgrade_from"]):
        problems.append(f".github/upgrade-from pins {upgrade_from}, which compat.yaml's upgrade_from does not list")
    cutovers = [b["since"] for b in data["breaks"] if b["kind"] == "hard-cutover"]
    for v in data["upgrade_from"]:
        if key(v) >= key(data["version"]):
            problems.append(f"upgrade_from lists {v}, which is not before {data['version']}")
        newer = [since for since in cutovers if key(since) > key(v)]
        if newer:
            problems.append(
                f"upgrade_from lists {v}, but the hard cutover since {newer[-1]} is newer: "
                f"{v} cannot roll in place onto this release"
            )
    base = data["baseline"]
    if base is not None:
        major, base_major = key(data["version"])[0], key(base)[0]
        if part(data) == "major" and major != base_major + 1:
            problems.append(
                f"a break after {base} moves the major once: version must be {base_major + 1}.0.0, not {data['version']}"
            )
        if part(data) != "major" and major != base_major:
            problems.append(f"{data['version']} moves the major from {base}, but no break after {base} is declared")
    return problems


def baseline_unset_problems(data: dict, newest: str | None) -> list[str]:
    """`newest` is the newest final release (None: the lookup failed). Promoting sets no baseline
    by itself, and a baseline left behind a later major turns the major-only rules off or stale."""
    if newest is None:
        return ["the newest-release lookup failed, so the baseline cannot be checked"]
    if not (newest and CLEAN_RE.match(newest) and key(newest) >= key("1.0.0")):
        return []
    if data["baseline"] is None:
        return [f"{newest} is published and compat.yaml has no baseline: set `baseline` to it (RELEASING.md, \"The compatibility promise\")"]
    if key(newest)[0] > key(data["baseline"])[0]:
        return [f"{newest} is published and compat.yaml's baseline {data['baseline']} is from an earlier major: move `baseline` forward (RELEASING.md, \"The compatibility promise\")"]
    return []


def crossed(data: dict, start: str, end: str, kinds=("hard-cutover",)) -> list[dict]:
    lo, hi = key(start), key(end)
    return [b for b in data["breaks"] if b["kind"] in kinds and lo < key(b["since"]) <= hi]


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("check")
    up = sub.add_parser("upgrade-from")
    up.add_argument("--json", action="store_true")
    sub.add_parser("part")
    base = sub.add_parser("baseline")
    base.add_argument("--newest", default=None, help="the newest final release tag, empty when none; omitted when the lookup failed")
    base.add_argument("--fatal", action="store_true", help="an error, not a warning (the release-cut PR)")
    pin = sub.add_parser("cutover-pin")
    pin.add_argument("--newest", default="", help="the newest published version tag")
    pin.add_argument(
        "--published-fatal",
        action="store_true",
        help="a pin whose cut is published is an error, not a warning (the release-cut PR)",
    )
    for name in ("cutovers", "notes"):
        p = sub.add_parser(name)
        p.add_argument("start")
        p.add_argument("end")
    ap.add_argument("--compat", type=Path, default=COMPAT)
    ap.add_argument("--upgrade-from-file", type=Path, default=UPGRADE_FROM)
    ap.add_argument("--cargo-toml", type=Path, default=CARGO_TOML)
    args = ap.parse_args(argv)
    try:
        data = load(args.compat)
        if args.cmd == "check":
            problems = check(data, pinned_upgrade_from(args.upgrade_from_file), workspace_version(args.cargo_toml))
            for p in problems:
                print(f"::error file=compat.yaml::{p}")
            if not problems:
                print(f"compat.yaml: {data['version']}, upgrade from {data['upgrade_from'] or 'nothing (cutover)'}")
            return 1 if problems else 0
        if args.cmd == "upgrade-from":
            print(json.dumps(data["upgrade_from"]) if args.json else "\n".join(data["upgrade_from"]))
            return 0
        if args.cmd == "baseline":
            problems = baseline_unset_problems(data, args.newest)
            for p in problems:
                print(f"::{'error' if args.fatal else 'warning'} file=compat.yaml::{p}")
            return 1 if problems and args.fatal else 0
        if args.cmd == "part":
            print(part(data))
            return 0
        if args.cmd == "cutover-pin":
            problems = baseline_pin_problems(data)
            due = published_pin_problems(data, args.newest)
            if args.published_fatal:
                problems += due
            else:
                for p in due:
                    print(f"::warning file=.github/upgrade-from::{p}")
            for p in problems:
                print(f"::error file=.github/upgrade-from::{p}")
            return 1 if problems else 0
        if args.cmd == "cutovers":
            found = crossed(data, args.start, args.end)
            for b in found:
                print(f"{b['since']} {b['ref']}: {b['why']}".replace("  ", " "))
            return 4 if found else 0
        found = crossed(data, args.start, args.end, KINDS)
        if not found:
            print(f"No break is declared between {args.start} and {args.end}.")
        for b in found:
            print(f"- **{b['kind']}** since {b['since']} {('(' + b['ref'] + ')') if b['ref'] else ''}: {b['why']}")
        return 0
    except (CompatError, OSError, yaml.YAMLError) as e:
        print(f"::error file=compat.yaml::{e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
