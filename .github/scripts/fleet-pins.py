#!/usr/bin/env python3
"""A core release cut, written into the apps repository's candidate pin set.

The apps repository's `main` carries production's pins; `pins/staging/` holds
the candidate set (`pins.toml`, keyed as the repository's `scripts/pins.py`
names them, plus a copy of every lockfile). A cut moves the candidate set only;
promotion moves `main`'s committed files (bump-fleet.sh's ordinary rewrite).

  fleet-pins.py --surface cargo --version 1.0.0-rc.45 --dir ../apps
  fleet-pins.py --surface npm --version 1.0.0-rc.45 --dir ../apps \\
      --pkg @calimero-network/mero-js=1.0.0-rc.45 ...

bump-fleet.sh runs this for `--mode cut` when the checkout has
`pins/staging/pins.toml`. In a scratch copy of the checkout it:

  1. applies the staging set (the apps repository's `scripts/apply-pins.py staging`);
  2. moves every pin of the surface whose staging value is the old version, with
     the apps repository's own `pins.write`, so key names stay owned there;
  3. regenerates the lockfiles that depend on what moved: `cargo update -p` for
     the core git dependencies of each app workspace, `pnpm install
     --lockfile-only` when a pnpm catalog entry moved;
  4. copies the moved values into `pins/staging/pins.toml` and every lockfile
     that changed into `pins/staging/`.

Nothing outside `pins/staging/` is written.

Which pins move. Two rules, each owned where it belongs:

  - the VALUE rule is the apps repository's: `pins.staging_bump(root, old, new)`
    moves every staging value that is exactly OLD, plus the merod image's
    `:OLD` tag. A caret range (`^1.0.0-rc.43`) or any other value stays. It runs
    on a throwaway copy of pins.toml; its answer is only the set of keys. On an
    apps checkout whose pins.py predates it, the same rule is applied here
    (`same_rule`).
  - the SURFACE rule is this script's, so one surface never moves another's
    pins (a cargo cut must not move npm catalog entries whose packages are not
    published yet): `cargo` is every key outside pnpm-workspace.yaml, `npm` the
    catalog entries of the `--pkg` packages.

OLD is the staging core tag (the first `Cargo.toml:workspace.dependencies.*`
key) for `cargo`, and the staging `catalogs.component` mero-js (the JS SDK on
core's release line) for `npm`. Every other pin of the surface stays (held
catalog entries, caret ranges, a per-app pin running ahead) and is listed in
UNCLAIMED_OUT.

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
NPM_ANCHOR = "pnpm-workspace.yaml:catalogs.component.@calimero-network/mero-js"
IMAGE_KEY = "mero-apps.merod-image"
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
    return None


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


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--surface", required=True, choices=["cargo", "npm"])
    ap.add_argument("--version", default="")
    ap.add_argument("--dir", required=True, type=Path)
    ap.add_argument("--pkg", action="append", default=[])
    ap.add_argument("--no-lock", action="store_true")
    ap.add_argument("--dry-run", action="store_true")
    a = ap.parse_args(argv[1:])

    root = a.dir.resolve()
    stage = root / STAGING
    for need in (stage / "pins.toml", root / "scripts/pins.py", root / "scripts/apply-pins.py"):
        if not need.exists():
            err(f"{need.relative_to(root)} is missing: not the apps release line")
            return 1
    pins = load(root / "scripts/pins.py", "apps_pins")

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
            f"Not exactly the staging set's old version {old} (held, a range, or on another line), so this cut left them alone:\n" + "\n".join(unclaimed) + "\n"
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
        changed: list[str] = []
        if a.dry_run:
            for k, v in moved.items():
                print(f"  {k}: {staging[k]} -> {v}")
        else:
            (stage / "pins.toml").write_text(new_text)
        changed.append(str(STAGING / "pins.toml"))
        for lock in pins.lockfiles(scratch):
            src, dst = scratch / lock, stage / lock
            if dst.exists() and dst.read_bytes() == src.read_bytes():
                continue
            changed.append(str(STAGING / lock))
            if not a.dry_run:
                dst.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(src, dst)
            note(f"{STAGING / lock} refreshed")

    if os.environ.get("CHANGED_FILES_OUT"):
        Path(os.environ["CHANGED_FILES_OUT"]).write_text("".join(c + "\n" for c in changed))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main(sys.argv))
    except Exception as e:  # noqa: BLE001
        err(str(e))
        sys.exit(1)
