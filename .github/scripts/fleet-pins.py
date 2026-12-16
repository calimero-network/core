#!/usr/bin/env python3
"""A core release on the apps release line: cut into the candidate set, or promoted from it.

The apps repository's `main` carries production's pins; `pins/staging/` holds
the candidate set (`pins.toml`, keyed as the repository's `scripts/pins.py`
names them, plus a copy of every lockfile). A cut moves the candidate set only;
a promotion copies it onto `main`.

Promotion (`--mode promotion`, cargo surface; the npm leg exits 3) ships exactly
what staging tested. It refuses, writing nothing, unless every core-version pin
in pins/staging/pins.toml is the promoted version: the core-version pins are
those the committed tree carries at production's core tag, picked by apps'
`staging_bump` rule, and each must be what that rule makes of it at --version.
Then it writes the staged values with apps' `pins.write`, copies every lockfile
from pins/staging/ unchanged (nothing re-resolved), and runs
`scripts/apply-pins.py --check production`; on any failure it puts back every
file it wrote. A version older than production's core pin (semver order) is
refused: a rollback is a revert pull request on apps' main. With --dry-run the
copy and the check run in a scratch copy and the tree is not touched.
bump-fleet.sh then regenerates the ABIs and clients (regenerate_clients).
pins/staging/ is not touched.

  fleet-pins.py --surface cargo --version 1.0.0-rc.45 --dir ../apps
  fleet-pins.py --surface npm --version 1.0.0-rc.45 --dir ../apps \\
      --pkg @calimero-network/mero-js=1.0.0-rc.45 ...
  fleet-pins.py --mode promotion --surface cargo --version 1.0.0-rc.45 --dir ../apps

bump-fleet.sh runs this for the cargo and npm surfaces when the checkout has
`pins/staging/pins.toml`. A cut, in a scratch copy of the checkout:

  1. applies the staging set (the apps repository's `scripts/apply-pins.py staging`);
  2. moves every pin of the surface whose staging value is the old version, with
     the apps repository's own `pins.write`, so key names stay owned there;
  3. regenerates the lockfiles that depend on what moved: `cargo update -p` for
     the core git dependencies of each app workspace, `pnpm install
     --lockfile-only` when a pnpm catalog entry moved;
  4. copies every lockfile that changed into `pins/staging/`, then the moved
     values into `pins/staging/pins.toml`.

A cut writes nothing outside `pins/staging/`.

Which pins move. Two rules, each owned where it belongs:

  - the VALUE rule is the apps repository's: `pins.staging_bump(root, old, new)`
    moves every staging value that is exactly OLD, plus the merod image's
    `:OLD` tag. It runs on a throwaway copy of pins.toml; its answer is only the
    set of keys. On an apps checkout whose pins.py predates it, the same rule is
    applied here (`same_rule`).
  - the npm surface adds the RELEASE-LINE rule (`on_line`): a catalog pin of a
    `--pkg` package (the six core publishes, all at one version) moves to
    exactly the release whenever its value, exact or a `^`/`~` range, is a
    version on core's line (the major of OLD or of the release) older than the
    release. mero-design and mero-icons sit in the default catalog, not on OLD
    (mero-design depends on mero-icons at its own exact version, so the two must
    move together, or an app gets two copies of the icons); this is what moves
    them with mero-js and mero-react. A pin marked `# fleet-bump: hold` in
    pnpm-workspace.yaml (the conformance rig's mero-js 26 / mero-react 10)
    never moves, by either rule.
  - the SURFACE rule is this script's, so one surface never moves another's
    pins (a cargo cut must not move npm catalog entries whose packages are not
    published yet): `cargo` is every key outside pnpm-workspace.yaml, `npm` the
    catalog entries of the `--pkg` packages.

OLD is the staging core tag (the first `Cargo.toml:workspace.dependencies.*`
key, else `Cargo.toml:mero-apps.component-core-tag`) for `cargo`, and the staging `catalogs.component` mero-js (the JS SDK on
core's release line) for `npm`. Every other pin of the surface stays (held
catalog entries, another line, a per-app pin running ahead) and is listed in
UNCLAIMED_OUT.

A promotion holds the npm pins to the same rule: every core npm pin production
carries on core's line (CORE_NPM, not held) must be the promoted version in
pins/staging/, as the core tag must, so main never takes a mero-design or
mero-icons from another candidate than its SDKs.

Exit status and the CHANGED_FILES_OUT / UNCLAIMED_OUT files are bump-fleet.sh's
contract: 0 changed, 3 nothing of this surface, 4 already at the version, 1
error.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import tomllib
from pathlib import Path

# Loading the apps repository's pins.py must not leave a __pycache__ in its tree.
sys.dont_write_bytecode = True

STAGING = Path("pins/staging")
WORKSPACE_PREFIX = "pnpm-workspace.yaml:"
CARGO_ANCHOR_PREFIX = "Cargo.toml:workspace.dependencies."
# A checkout with no [workspace.dependencies] (sylence: one standalone component
# crate) names its core tag only here.
COMPONENT_ANCHOR = "Cargo.toml:mero-apps.component-core-tag"
NPM_ANCHOR = "pnpm-workspace.yaml:catalogs.component.@calimero-network/mero-js"
IMAGE_KEY = "mero-apps.merod-image"
# The npm packages core publishes, all at the release's version (fleet-bump.yml's list).
CORE_NPM = ("mero-js", "mero-react", "mero-design", "mero-icons", "mero-tokens", "mero-charts")
EXACT = re.compile(r"^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$")
HOLD = re.compile(r"#\s*fleet-bump:\s*hold\b")
PIN_LINE = re.compile(r'^(?P<head>.*=\s*)"(?P<val>[^"\\]*)"(?P<tail>\s*(#.*)?)$')


def err(msg: str) -> None:
    print(f"::error::{msg}", file=sys.stderr)


def note(msg: str) -> None:
    print(f"  {msg}", file=sys.stderr)


def load(path: Path, name: str):
    spec = importlib.util.spec_from_file_location(name, path)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def same_rule(key: str, value: str, old: str, new: str) -> str | None:
    """pins.staging_bump's rule, for an apps pins.py without it: the moved value, or None."""
    if value == old:
        return new
    if key.endswith(IMAGE_KEY) and value.endswith(":" + old):
        return value[: -len(old)] + new
    return None


def value_rule(pins, staging: dict[str, str], text: str, old: str, new: str) -> dict[str, str]:
    """Every staging key the apps repository's rule moves from OLD to NEW, with its new value."""
    if not hasattr(pins, "staging_bump"):
        note("this apps checkout's pins.py has no staging_bump: applying the same rule here")
        out = {}
        for k, v in staging.items():
            moved = same_rule(k, v, old, new)
            if moved is not None:
                out[k] = moved
        return out
    with tempfile.TemporaryDirectory(prefix="fleet-pins-rule-") as tmp:
        (Path(tmp) / STAGING).mkdir(parents=True)
        (Path(tmp) / STAGING / "pins.toml").write_text(text)
        keys = pins.staging_bump(Path(tmp), old, new)
        after = tomllib.loads((Path(tmp) / STAGING / "pins.toml").read_text())
    return {k: after[k] for k in keys}


def surface_keys(staging: dict[str, str], surface: str, pkgs: dict[str, str]) -> dict[str, str]:
    """Each key of the surface, mapped to the version it would move to."""
    if surface == "cargo":
        return {k: pkgs[""] for k in staging if not k.startswith(WORKSPACE_PREFIX)}
    out = {}
    for k in staging:
        if not k.startswith(WORKSPACE_PREFIX):
            continue
        pkg = "@" + k.rsplit("@", 1)[1]
        if pkg in pkgs:
            out[k] = pkgs[pkg]
    return out


def old_version(staging: dict[str, str], surface: str) -> str | None:
    if surface == "npm" and NPM_ANCHOR in staging:
        return staging[NPM_ANCHOR]
    for k, v in staging.items():
        if k.startswith(CARGO_ANCHOR_PREFIX):
            return v
    return staging.get(COMPONENT_ANCHOR)


def on_line(value: str, old: str, new: str) -> bool:
    """VALUE (an exact version or a ^/~ range of one) is on core's line and older than NEW."""
    base = value[1:] if value[:1] in "^~" else value
    if not EXACT.match(base) or not EXACT.match(new):
        return False
    majors = {v.split(".", 1)[0] for v in (old, new) if v}
    return base.split(".", 1)[0] in majors and semver_key(base) < semver_key(new)


def held_keys(root: Path) -> set[str]:
    """pnpm-workspace.yaml catalog keys (as pins.py names them) whose line says `# fleet-bump: hold`."""
    path = root / "pnpm-workspace.yaml"
    if not path.exists():
        return set()
    out: set[str] = set()
    section = name = ""
    for line in path.read_text().split("\n"):
        top = re.match(r"^(\w+):\s*(#.*)?$", line)
        if top:
            section, name = top.group(1), ""
            continue
        if section == "catalogs":
            sub = re.match(r"^  ([^\s#:][^:]*):\s*(#.*)?$", line)
            if sub:
                name = sub.group(1).strip("\"'")
                continue
        pkg = re.match(r"^\s+[\"']?(@calimero-network/[^\"':\s]+)", line)
        if pkg and section in ("catalog", "catalogs") and HOLD.search(line):
            prefix = "catalog" if section == "catalog" else f"catalogs.{name}"
            out.add(f"{WORKSPACE_PREFIX}{prefix}.{pkg.group(1)}")
    return out


def core_npm_pin(key: str) -> bool:
    return key.startswith(WORKSPACE_PREFIX) and "@calimero-network/" in key and key.rsplit("/", 1)[-1] in CORE_NPM


def run(cmd: list[str], cwd: Path) -> None:
    note(f"{cwd.name}: {' '.join(cmd)}")
    r = subprocess.run(cmd, cwd=cwd, capture_output=True, text=True)
    if r.returncode != 0:
        sys.stderr.write((r.stdout + r.stderr)[-4000:])
        raise RuntimeError(f"`{' '.join(cmd)}` failed in {cwd}")


def has_members(root: Path) -> bool:
    r = subprocess.run(["cargo", "metadata", "--no-deps", "--format-version", "1"], cwd=root, capture_output=True, text=True)
    return r.returncode == 0 and bool(json.loads(r.stdout)["packages"])


def refresh_locks(scratch: Path, moved: dict[str, str]) -> None:
    """Re-resolve what the moved pins feed, in the scratch copy."""
    deps: dict[str, set[str]] = {}
    for key in moved:
        path, name = key.split(":", 1)
        if not path.endswith("Cargo.toml"):
            continue
        if name.startswith("workspace.dependencies.") or ("dependencies" in name.rsplit(".", 1)[0]):
            deps.setdefault(str(Path(path).parent), set()).add(name.rsplit(".", 1)[1])
    for d, names in sorted(deps.items()):
        root = scratch / d
        if not (root / "Cargo.lock").exists():
            continue
        if d == "." and not has_members(root):
            continue  # a virtual manifest with no members resolves nothing (bump-fleet.sh does the same)
        cmd = ["cargo", "update", "--quiet"]
        for n in sorted(names):
            cmd += ["-p", n]
        run(cmd, root)
    if any(k.startswith(WORKSPACE_PREFIX) for k in moved):
        run(["pnpm", "install", "--lockfile-only", "--ignore-scripts"], scratch)


def rewrite_toml(text: str, values: dict[str, str]) -> str:
    """pins.toml with the moved values replaced, every other byte as it was."""
    out = []
    for line in text.split("\n"):
        m = PIN_LINE.match(line)
        if m:
            try:
                (key,) = tomllib.loads(line).keys()
            except (tomllib.TOMLDecodeError, ValueError):
                key = None
            if key in values:
                line = m.group("head") + json.dumps(values[key]) + m.group("tail")
        out.append(line)
    return "\n".join(out)


def cut(a, root: Path, stage: Path, pins, pkgs: dict[str, str]) -> int:
    text = (stage / "pins.toml").read_text()
    staging = tomllib.loads(text)
    keys = surface_keys(staging, a.surface, pkgs)
    old = old_version(staging, a.surface)
    if not keys or old is None:
        note(f"pins/staging/pins.toml has no {a.surface} pin")
        return 3

    moved: dict[str, str] = {}
    for new in sorted(set(keys.values())):
        if new == old:
            continue
        for k, v in value_rule(pins, staging, text, old, new).items():
            if keys.get(k) == new:
                moved[k] = v
    if a.surface == "npm":
        held = held_keys(root)
        for k, new in keys.items():
            if k not in moved and on_line(staging[k], old, new):
                moved[k] = new
        moved = {k: v for k, v in moved.items() if k not in held}
    unclaimed: list[str] = []
    already = 0
    for k, new in keys.items():
        cur = staging[k]
        if k in moved:
            continue
        if same_rule(k, cur, new, new) is not None:
            already += 1
        else:
            unclaimed.append(f"  {k} = {cur}")
    head = f"{a.surface} (pins/staging): {old} -> {', '.join(sorted(set(keys.values())))}"
    print(head, file=sys.stderr)
    if unclaimed and os.environ.get("UNCLAIMED_OUT"):
        Path(os.environ["UNCLAIMED_OUT"]).write_text(
            f"Not moved by this cut from {old} (held, on another line, or ahead of the release):\n" + "\n".join(unclaimed) + "\n"
        )
    if not moved:
        note("the staging set is already at the requested version" if already else "no staging pin is on the old version")
        return 4
    note(f"{len(moved)} staging pin(s) move, {len(unclaimed)} left alone")

    with tempfile.TemporaryDirectory(prefix="fleet-pins-") as tmp:
        scratch = Path(tmp) / root.name
        shutil.copytree(root, scratch, symlinks=True, ignore=shutil.ignore_patterns("node_modules", "target", ".git"))
        run([sys.executable, "scripts/apply-pins.py", "staging", "--root", str(scratch)], scratch)
        before = pins.read(scratch)
        if before != staging:
            err("the scratch tree does not read back as the staging set after apply-pins.py staging")
            return 1
        pins.write(scratch, moved)
        after = pins.read(scratch)
        want = {**staging, **moved}
        if after != want:
            bad = sorted(k for k in want if after.get(k) != want[k])
            err("pins.write did not land every value: " + ", ".join(bad[:5]))
            return 1
        if not a.no_lock:
            refresh_locks(scratch, moved)

        new_text = rewrite_toml(text, moved)
        if tomllib.loads(new_text) != want:
            err("rewriting pins/staging/pins.toml did not produce the moved set")
            return 1
        # Lockfiles first, pins.toml last: a failure part way leaves the pins
        # where they were, never moved pins over stale locks.
        changed: list[str] = []
        for lock in pins.lockfiles(scratch):
            src, dst = scratch / lock, stage / lock
            if dst.exists() and dst.read_bytes() == src.read_bytes():
                continue
            changed.append(str(STAGING / lock))
            if not a.dry_run:
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dst)
            note(f"{STAGING / lock} refreshed")
        if a.dry_run:
            for k, v in moved.items():
                print(f"  {k}: {staging[k]} -> {v}")
        else:
            (stage / "pins.toml").write_text(new_text)
        changed.insert(0, str(STAGING / "pins.toml"))

    if os.environ.get("CHANGED_FILES_OUT"):
        Path(os.environ["CHANGED_FILES_OUT"]).write_text("".join(c + "\n" for c in changed))
    return 0



def semver_key(v: str) -> tuple:
    """Semver precedence (1.0.0-rc.9 < 1.0.0-rc.18 < 1.0.0), as bump-fleet.sh's version_after."""
    core, _, pre = v.partition("-")
    nums = tuple(int(x) if x.isdigit() else 0 for x in (core.split(".") + ["0", "0", "0"])[:3])
    if not pre:
        return (nums, 1, ())
    ids = tuple((0, int(x), "") if x.isdigit() else (1, 0, x) for x in pre.split("."))
    return (nums, 0, ids)


def copy_staged(root: Path, stage: Path, pins, staging: dict[str, str], locks: list[str]) -> None:
    """Write the staged values and copy the staged lockfiles over root, then require --check production."""
    pins.write(root, staging)
    for lock in locks:
        shutil.copy2(stage / lock, root / lock)
    if pins.read(root) != staging:
        raise RuntimeError("the tree does not read back as the staging set after pins.write")
    r = subprocess.run([sys.executable, "scripts/apply-pins.py", "--check", "production", "--root", str(root)], cwd=root, capture_output=True, text=True)
    sys.stderr.write(r.stdout + r.stderr)
    if r.returncode != 0:
        raise RuntimeError("`scripts/apply-pins.py --check production` failed on the promoted tree")


def promote(a, root: Path, stage: Path, pins) -> int:
    """Ship exactly the staged set: check it is the promoted version, copy it, verify."""
    text = (stage / "pins.toml").read_text()
    staging = tomllib.loads(text)
    committed = pins.read(root)
    if set(committed) != set(staging):
        err("pins/staging/pins.toml and the committed pins have different keys; run `scripts/apply-pins.py staging` to see which")
        return 1
    prod = old_version(committed, "cargo")
    if prod is None:
        err("the committed pins carry no core tag (Cargo.toml:workspace.dependencies.* or mero-apps.component-core-tag)")
        return 1
    print(f"promotion: production {prod} -> {a.version}, copied from pins/staging/", file=sys.stderr)
    if semver_key(a.version) < semver_key(prod):
        err(f"{a.version} is older than production's {prod}: a promotion only moves forward; nothing written. A rollback is a revert pull request on apps' main")
        return 1

    # The core-version pins are those production carries at its core version,
    # chosen by apps' own rule (staging_bump) on the committed values. Each must
    # already be, in staging, what that rule makes of it at the promoted version.
    if prod != a.version:
        rule = value_rule(pins, committed, rewrite_toml(text, committed), prod, a.version)
    else:
        rule = {k: v for k, v in committed.items() if same_rule(k, v, prod, prod) is not None}
    # The npm packages core publishes move as one set with the core tag: every one
    # production carries on core's line (mero-design and mero-icons included,
    # whatever their range) must be staged at exactly the promoted version.
    held = held_keys(root)
    for k, v in committed.items():
        if core_npm_pin(k) and k not in held and k not in rule and (on_line(v, prod, a.version) or v == a.version):
            rule[k] = a.version
    off = sorted(f"  {k} = {staging[k]} (want {v})" for k, v in rule.items() if staging[k] != v)
    if not rule or off:
        err(f"pins/staging/ is not the {a.version} candidate, so it cannot be promoted; nothing written")
        for line in off:
            print(line, file=sys.stderr)
        return 1

    files = pins.pin_files(root)
    locks = pins.lockfiles(stage)
    if sorted(locks) != sorted(pins.lockfiles(root)):
        err("pins/staging/ and the tree have different lockfiles; run `scripts/apply-pins.py staging` to see which")
        return 1
    backup = {rel: (root / rel).read_bytes() for rel in files + locks}
    if all(committed[k] == staging[k] for k in staging) and all((stage / lock).read_bytes() == backup[lock] for lock in locks):
        note(f"main already carries the staged {a.version} set")
        return 4
    if a.dry_run:
        # The same copy and check, in a scratch copy: the tree is not touched.
        with tempfile.TemporaryDirectory(prefix="fleet-pins-dry-") as tmp:
            scratch = Path(tmp) / root.name
            shutil.copytree(root, scratch, symlinks=True, ignore=shutil.ignore_patterns("node_modules", "target", ".git"))
            copy_staged(scratch, scratch / STAGING, pins, staging, locks)
        for k in sorted(k for k in staging if committed[k] != staging[k]):
            print(f"  {k}: {committed[k]} -> {staging[k]}")
        for lock in locks:
            if (stage / lock).read_bytes() != backup[lock]:
                print(f"  {lock}: copied from {STAGING / lock}")
        return 0

    try:
        copy_staged(root, stage, pins, staging, locks)
    except Exception:
        for rel, data in backup.items():
            (root / rel).write_bytes(data)
        raise

    changed = [rel for rel in files + locks if (root / rel).read_bytes() != backup[rel]]
    for rel in changed:
        note(f"{rel} now carries the staged set")
    if os.environ.get("CHANGED_FILES_OUT"):
        Path(os.environ["CHANGED_FILES_OUT"]).write_text("".join(c + "\n" for c in changed))
    return 0


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--surface", required=True, choices=["cargo", "npm"])
    ap.add_argument("--version", default="")
    ap.add_argument("--dir", required=True, type=Path)
    ap.add_argument("--pkg", action="append", default=[])
    ap.add_argument("--no-lock", action="store_true")
    ap.add_argument("--dry-run", action="store_true")
    ap.add_argument("--mode", default="cut", choices=["cut", "promotion"])
    a = ap.parse_args(argv[1:])

    root = a.dir.resolve()
    stage = root / STAGING
    for need in (stage / "pins.toml", root / "scripts/pins.py", root / "scripts/apply-pins.py"):
        if not need.exists():
            err(f"{need.relative_to(root)} is missing: not the apps release line")
            return 1
    pins = load(root / "scripts/pins.py", "apps_pins")

    if a.mode == "promotion":
        if a.surface != "cargo":
            note("a promotion copies the whole staging set on the cargo surface; nothing for npm here")
            return 3
        if not a.version:
            err("--mode promotion needs --version")
            return 1
        return promote(a, root, stage, pins)

    pkgs: dict[str, str] = {}
    if a.surface == "cargo":
        if not a.version:
            err("--surface cargo needs --version")
            return 1
        pkgs[""] = a.version
    else:
        for spec in a.pkg:
            name, _, ver = spec.rpartition("=")
            if not name or not ver:
                err(f"--pkg expects name=version, got '{spec}'")
                return 1
            pkgs[name] = ver
        if not pkgs:
            err("--surface npm needs at least one --pkg name=version")
            return 1

    return cut(a, root, stage, pins, pkgs)


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except Exception as e:  # noqa: BLE001
        err(str(e))
        sys.exit(1)
