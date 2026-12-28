#!/usr/bin/env python3
"""The platform pins in releases/staging.yaml and releases/production.yaml, and the pin job.

    pins.py check
        Both files are well formed.
    pins.py get FILE KEY
        Prints one value (`platform.mero_tee`, `frozen`, ...).
    pins.py stage --mero-tee N --merod A.B.C-rc.K --ref REF
        Writes staging's candidate set. Exit 0 changed, 2 already staged, 3 skipped
        (staging is frozen on another branch than REF), 1 error. mero-tee calls this when
        it publishes a candidate.
    pins.py promote --mero-tee N
        Copies staging's set into production, with core's clean X.Y.Z. Refused unless
        staging runs N. Exit 0 changed, 2 no change. mero-tee's promote.yaml calls this.
    pins.py check-pr --base REF
        The `Release records` check on a PR that changes production's set (below).
    pins.py apply ENV [--dry-run]
        The pin job: calls ENV's manager pin API once per (version, ring), with a GitHub
        OIDC token whose audience is the manager's URL.
    pins.py drift
        The drift check: staging's production-line and services rings, and production's
        live pin and catalog row, against releases/production.yaml.

`check-pr`, for a change to production's `platform:`:
  - production runs only what staging ran: staging carried that mero-tee release with that
    core build for at least the soak time (72 hours, 24 for a hotfix X.Y.Z with Z > 0,
    SOAK_HOURS_SEV1 with the `release:expedited-sev1` label), read from master's history;
  - no pre-release: core's tag is a clean X.Y.Z, not a pre-release, on the same commit as
    its candidate tag; mero-tee-vN and mero-kms-vN are not pre-releases (PRERELEASE_EXCEPTIONS
    lists the one-time, dated exceptions, which may also waive the soak and the backup);
  - the last drift check on master passed;
  - a flag day (compat.yaml declares a hard cutover between the two builds) needs two
    approvals from people other than the author, and a backup in the last 24 hours.

No third-party modules, so mero-tee's runners can call `stage` and `promote` on a bare
checkout. See RELEASING.md, "Pins".
"""

from __future__ import annotations

import argparse
import datetime
import importlib.util
import json
import os
import re
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path
from typing import Callable

ROOT = Path(__file__).resolve().parent.parent.parent
STAGING = ROOT / "releases" / "staging.yaml"
PRODUCTION = ROOT / "releases" / "production.yaml"
FILES = {"staging": STAGING, "production": PRODUCTION}

CLEAN_RE = re.compile(r"^\d+\.\d+\.\d+$")
CANDIDATE_RE = re.compile(r"^(\d+\.\d+\.\d+)-(rc\.\d+)$")
BUILD_RE = re.compile(r"^rc\.\d+$")
FROZEN_RE = re.compile(r"^release/\d+\.\d+$")
PLATFORM_KEYS = ("core", "build", "mero_tee")
STAGING_RINGS = ("candidate", "production-line", "services")
RING_SOURCES = ("platform", "production")
SEV1_LABEL = "release:expedited-sev1"
GITHUB_API = os.environ.get("GITHUB_API_URL", "https://api.github.com")

# One-time exceptions to "production runs no pre-release". Each names one exact platform
# set, why, and the last day (UTC) it applies; after that the set gets every check again.
# The pre-release refusal is waived; `waives` may also name "soak" (staging ran it, read from
# master's history) and "backup" (a flag day's fresh backup), each with its own reason.
# Everything else still applies: the tags exist as published (non-draft) releases on their
# candidate's commit, the last drift check passed, and a flag day has two approvers other
# than the author. Remove an entry once it has expired.
PRERELEASE_EXCEPTIONS = (
    {
        "platform": {"core": "1.0.0-rc.47", "build": "rc.47", "mero_tee": "2.3.174"},
        "reason": "one-time production RC to test apps before breaking API changes; decided 2026-12-22",
        "expires": "2027-01-15",
        "waives": {
            "soak": "staging has run this exact set live since 2026-12-21T09:51Z (hand-pinned in the staging "
            "manager, pins_from_git=false), so git history does not show it; #6161 records it in git",
            "backup": "existing production clusters stay on rc.44; the set goes onto a new rc.47 cluster, "
            "so no production data is migrated",
        },
    },
)
WAIVABLE = ("soak", "backup")


class PinError(Exception):
    pass


# ----------------------------------------------------------------------- the files


def _scalar(raw: str):
    raw = raw.strip()
    if raw in ("", "null", "~"):
        return None
    if len(raw) >= 2 and raw[0] == raw[-1] and raw[0] in "\"'":
        return raw[1:-1]
    return raw


def parse(text: str) -> dict:
    """The releases files' shape: top-level keys, one level of two-space nesting, scalars."""
    out: dict = {}
    section = None
    for n, line in enumerate(text.splitlines(), 1):
        stripped = line.split(" #", 1)[0].rstrip() if not line.lstrip().startswith("#") else ""
        if not stripped.strip():
            continue
        m = re.match(r"^( *)([A-Za-z0-9_-]+):(.*)$", stripped)
        if not m or len(m.group(1)) not in (0, 2):
            raise PinError(f"line {n}: not `key: value` at indent 0 or 2: {line!r}")
        indent, key, rest = len(m.group(1)), m.group(2), m.group(3)
        if indent == 0:
            if rest.strip():
                out[key] = _scalar(rest)
                section = None
            else:
                out[key] = {}
                section = out[key]
        else:
            if section is None:
                raise PinError(f"line {n}: nested key {key!r} outside a section")
            section[key] = _scalar(rest)
    return out


def load(env: str, path: Path | None = None) -> dict:
    data = parse((path or FILES[env]).read_text())
    validate(env, data)
    return data


def validate(env: str, d: dict) -> None:
    where = f"releases/{env}.yaml"
    expected = {"environment", "manager", "platform"} | ({"frozen", "rings"} if env == "staging" else set())
    if set(d) != expected:
        raise PinError(f"{where}: keys {sorted(d)}, expected {sorted(expected)}")
    if d["environment"] != env:
        raise PinError(f"{where}: environment is {d['environment']!r}, not {env}")
    if not isinstance(d["manager"], str) or not d["manager"].startswith("https://") or d["manager"].endswith("/"):
        raise PinError(f"{where}: manager must be an https:// URL without a trailing slash")
    p = d["platform"]
    if not isinstance(p, dict) or set(p) != set(PLATFORM_KEYS):
        raise PinError(f"{where}: platform has exactly {PLATFORM_KEYS}")
    if not BUILD_RE.match(p["build"] or ""):
        raise PinError(f"{where}: build {p['build']!r} is not rc.N")
    m = CANDIDATE_RE.match(p["core"] or "")
    if not (CLEAN_RE.match(p["core"] or "") or (m and m.group(2) == p["build"])):
        raise PinError(f"{where}: core {p['core']!r} is neither X.Y.Z nor X.Y.Z-{p['build']}")
    if not CLEAN_RE.match(p["mero_tee"] or ""):
        raise PinError(f"{where}: mero_tee {p['mero_tee']!r} is not X.Y.Z")
    if env == "staging":
        if d["frozen"] is not None and not FROZEN_RE.match(d["frozen"]):
            raise PinError(f"{where}: frozen {d['frozen']!r} is neither null nor release/X.Y")
        rings = d["rings"]
        if not isinstance(rings, dict) or set(rings) != set(STAGING_RINGS):
            raise PinError(f"{where}: rings are exactly {STAGING_RINGS}")
        for ring, source in rings.items():
            if source not in RING_SOURCES:
                raise PinError(f"{where}: ring {ring} runs {source!r}, not one of {RING_SOURCES}")


def build_of(platform: dict) -> str:
    """The build a platform set runs, as compat.yaml orders it: X.Y.Z-rc.N."""
    m = CANDIDATE_RE.match(platform["core"])
    return platform["core"] if m else f"{platform['core']}-{platform['build']}"


def clean_of(core: str) -> str:
    m = CANDIDATE_RE.match(core)
    return m.group(1) if m else core


def rewrite(text: str, top: dict | None = None, platform: dict | None = None) -> str:
    """Set top-level scalars and `platform:` values in place, keeping comments and order."""
    lines, section, seen = text.splitlines(keepends=True), None, set()
    for i, line in enumerate(lines):
        m = re.match(r"^( *)([A-Za-z0-9_-]+):(.*?)(\r?\n)?$", line)
        if not m or line.lstrip().startswith("#"):
            continue
        indent, key, nl = len(m.group(1)), m.group(2), m.group(4) or ""
        if indent == 0:
            section = key if not m.group(3).strip() else None
            if top and key in top:
                value = "null" if top[key] is None else f'"{top[key]}"'
                lines[i] = f"{key}: {value}{nl}"
                seen.add(key)
        elif section == "platform" and platform and key in platform:
            lines[i] = f'  {key}: "{platform[key]}"{nl}'
            seen.add(f"platform.{key}")
    wanted = set(top or {}) | {f"platform.{k}" for k in platform or {}}
    if wanted - seen:
        raise PinError(f"could not find {sorted(wanted - seen)} to rewrite")
    return "".join(lines)


def get(data: dict, dotted: str):
    value = data
    for part in dotted.split("."):
        if not isinstance(value, dict) or part not in value:
            raise PinError(f"no {dotted}")
        value = value[part]
    return value


# ------------------------------------------------------------------- proposals


def stage(mero_tee: str, merod: str, ref: str, path: Path = STAGING) -> int:
    m = CANDIDATE_RE.match(merod.strip().replace("+", "-", 1))
    if not m or not CLEAN_RE.match(mero_tee):
        raise PinError(f"stage needs mero-tee X.Y.Z and merod X.Y.Z-rc.N, got {mero_tee!r} and {merod!r}")
    data = load("staging", path)
    frozen = data["frozen"]
    if frozen and ref != f"refs/heads/{frozen}":
        print(f"::notice::staging is frozen on {frozen}; {mero_tee} from {ref} enters once that set is promoted or dropped")
        return 3
    new = {"core": f"{m.group(1)}-{m.group(2)}", "build": m.group(2), "mero_tee": mero_tee}
    if data["platform"] == new:
        print(f"staging already runs {mero_tee} with core {new['core']}")
        return 2
    path.write_text(rewrite(path.read_text(), platform=new))
    load("staging", path)
    print(f"staging: {data['platform']} -> {new}")
    return 0


def promote(mero_tee: str, staging_path: Path = STAGING, production_path: Path = PRODUCTION) -> int:
    staging = load("staging", staging_path)
    production = load("production", production_path)
    s = staging["platform"]
    if s["mero_tee"] != mero_tee:
        raise PinError(f"staging runs mero-tee {s['mero_tee']}, not {mero_tee}: production runs only what staging ran")
    new = {"core": clean_of(s["core"]), "build": s["build"], "mero_tee": mero_tee}
    if production["platform"] == new:
        print(f"production already runs {mero_tee} with core {new['core']}")
        return 2
    production_path.write_text(rewrite(production_path.read_text(), platform=new))
    load("production", production_path)
    print(f"production: {production['platform']} -> {new}")
    return 0


# ------------------------------------------------------------------- GitHub


def http_json(url: str, *, token: str | None = None, method: str = "GET", body: dict | None = None, auth: str = "Bearer"):
    """(status, parsed body); network errors raise."""
    data = json.dumps(body).encode() if body is not None else None
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("Accept", "application/json")
    if data is not None:
        req.add_header("Content-Type", "application/json")
    if token:
        req.add_header("Authorization", f"{auth} {token}")
    try:
        with urllib.request.urlopen(req, timeout=60) as r:
            raw = r.read()
            return r.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            return e.code, json.loads(raw) if raw else None
        except ValueError:
            return e.code, raw.decode(errors="replace")


def github(path: str):
    status, body = http_json(f"{GITHUB_API}/{path}", token=os.environ.get("GITHUB_TOKEN") or os.environ.get("GH_TOKEN"))
    if status in (404, 422):  # 422: a ref that names no commit
        return None
    if status != 200:
        raise PinError(f"GitHub {path}: {status} {body}")
    return body


def prerelease_exception(platform: dict, today: datetime.date | None = None) -> dict | None:
    """The PRERELEASE_EXCEPTIONS entry for exactly this set, if it has not expired."""
    today = today or datetime.datetime.now(datetime.timezone.utc).date()
    for exc in PRERELEASE_EXCEPTIONS:
        if exc["platform"] == {k: platform.get(k) for k in PLATFORM_KEYS} and today <= datetime.date.fromisoformat(exc["expires"]):
            return exc
    return None


def release_problems(
    platform: dict, core_repo: str, tee_repo: str, check_core: bool = True, today: datetime.date | None = None
) -> list[str]:
    """Why production may not run this set: a pre-release, or a tag that is not the candidate's.
    `check_core` False skips core (the grandfathered candidate tag production ran before 1.0.0).
    A set in PRERELEASE_EXCEPTIONS, until its expiry, may be pre-releases; everything else is checked."""
    problems = []
    core = platform["core"]
    exc = prerelease_exception(platform, today)
    if exc:
        print(f"::warning::pre-release exception for {platform} until {exc['expires']}: {exc['reason']}")
    if not check_core:
        pass
    elif exc:
        rel = github(f"repos/{core_repo}/releases/tags/{core}")
        if rel is None or rel.get("draft"):
            problems.append(f"core {core} is not a published release (it is missing or a draft)")
        tagged = github(f"repos/{core_repo}/commits/{core}")
        cand = github(f"repos/{core_repo}/commits/{clean_of(core)}-{platform['build']}")
        if not tagged or not cand or tagged.get("sha") != cand.get("sha"):
            problems.append(f"core {core} is not on the commit of its candidate {clean_of(core)}-{platform['build']}")
    elif not CLEAN_RE.match(core):
        problems.append(f"core {core} is a candidate tag: production runs a promoted X.Y.Z")
    else:
        rel = github(f"repos/{core_repo}/releases/tags/{core}")
        if rel is None or rel.get("prerelease") or rel.get("draft"):
            problems.append(f"core {core} is not a published release (it is missing, a draft or a pre-release)")
        final = github(f"repos/{core_repo}/commits/{core}")
        cand = github(f"repos/{core_repo}/commits/{core}-{platform['build']}")
        if not final or not cand or final.get("sha") != cand.get("sha"):
            problems.append(f"core {core} is not on the commit of its candidate {core}-{platform['build']}")
    for tag in (f"mero-tee-v{platform['mero_tee']}", f"mero-kms-v{platform['mero_tee']}"):
        rel = github(f"repos/{tee_repo}/releases/tags/{tag}")
        if rel is None or rel.get("draft") or (rel.get("prerelease") and not exc):
            problems.append(f"{tag} is not a published release (it is missing, a draft or a pre-release)")
    return problems


# ------------------------------------------------------------------- the PR check


def staged_runs(base: str, cwd: Path = ROOT) -> list[dict]:
    """Every stretch of master's history during which staging ran one set, oldest first:
    {platform, start, end} (end None: it still does)."""
    log = subprocess.run(
        ["git", "log", "--reverse", "--format=%H %ct", base, "--", "releases/staging.yaml"],
        cwd=cwd, check=True, capture_output=True, text=True,
    ).stdout.split("\n")
    runs: list[dict] = []
    for line in filter(None, log):
        sha, at = line.split()
        shown = subprocess.run(["git", "show", f"{sha}:releases/staging.yaml"], cwd=cwd, capture_output=True, text=True)
        platform = parse(shown.stdout).get("platform") if shown.returncode == 0 else None
        if runs and runs[-1]["end"] is None and runs[-1]["platform"] != platform:
            runs[-1]["end"] = int(at)
        if platform and (not runs or runs[-1]["end"] is not None):
            runs.append({"platform": platform, "start": int(at), "end": None})
    return runs


def soak_hours(new: dict, labels: list[str]) -> float:
    if SEV1_LABEL in labels:
        value = os.environ.get("SOAK_HOURS_SEV1", "")
        if not value:
            raise PinError(f"{SEV1_LABEL}: set the repository variable SOAK_HOURS_SEV1 (the spec says a few hours)")
        return float(value)
    patch = int(clean_of(new["core"]).split(".")[2])
    return float(os.environ.get("SOAK_HOURS_HOTFIX" if patch > 0 else "SOAK_HOURS_CANDIDATE") or (24 if patch > 0 else 72))


def soak_problem(new: dict, runs: list[dict], hours: float, now: float) -> str | None:
    want = {"core": None, "build": new["build"], "mero_tee": new["mero_tee"]}
    best = 0.0
    for r in runs:
        p = r["platform"]
        if p.get("mero_tee") == want["mero_tee"] and p.get("build") == want["build"] and clean_of(p.get("core") or "") == clean_of(new["core"]):
            best = max(best, ((r["end"] or now) - r["start"]) / 3600)
    if best == 0:
        return f"staging never ran mero-tee {new['mero_tee']} with core {clean_of(new['core'])}-{new['build']}: production runs only what staging ran"
    if best < hours:
        return f"staging ran this set for {best:.1f} hours; the soak is {hours:g}"
    return None


def approvers(reviews: list[dict], author: str) -> set[str]:
    latest: dict[str, str] = {}
    for r in reviews:
        user = (r.get("user") or {}).get("login")
        if user and r.get("state") in ("APPROVED", "CHANGES_REQUESTED", "DISMISSED"):
            latest[user] = r["state"]
    return {u for u, s in latest.items() if s == "APPROVED" and u != author}


def _compat():
    spec = importlib.util.spec_from_file_location("compat", ROOT / "scripts" / "release" / "compat.py")
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod


def promotion_problems(
    new: dict,
    *,
    soak: Callable[[], str | None],
    releases: list[str],
    drift_ok: bool,
    cut: list,
    approved: Callable[[], set[str]],
    backup: Callable[[], str | None],
    today: datetime.date | None = None,
) -> list[str]:
    """Why a PR may not move production to `new`. The callables are only called for the
    checks that apply, so a waived check reads nothing."""
    exc = prerelease_exception(new, today)
    waives = (exc or {}).get("waives") or {}
    problems: list[str] = []
    if "soak" in waives:
        print(f"::warning::soak waived for {new} until {exc['expires']}: {waives['soak']}")
    else:
        try:
            p = soak()
        except PinError as e:
            p = str(e)
        if p:
            problems.append(p)
    problems += releases
    if not drift_ok:
        problems.append("the last drift check on master did not pass (release-drift.yml): resolve the drift first")
    if cut:
        ok = approved()
        if len(ok) < 2:
            problems.append(f"a flag day needs two approvers other than the author; approved by {sorted(ok) or 'nobody'}")
        if "backup" in waives:
            print(f"::warning::flag-day backup waived for {new} until {exc['expires']}: {waives['backup']}")
        else:
            p = backup()
            if p:
                problems.append(p)
    return problems


def backup_problem() -> str | None:
    if not os.environ.get("BACKUP_STATUS_URL"):
        return "a flag day needs a backup in the last 24 hours, and no backup status source is configured (BACKUP_STATUS_URL)"
    status, body = http_json(os.environ["BACKUP_STATUS_URL"])
    at = (body or {}).get("last_success_epoch") if isinstance(body, dict) else None
    if status != 200 or not isinstance(at, (int, float)) or time.time() - at > 24 * 3600:
        return "no production backup succeeded in the last 24 hours"
    return None


def check_pr(base: str) -> int:
    load("staging")
    head = load("production")
    shown = subprocess.run(["git", "show", f"{base}:releases/production.yaml"], cwd=ROOT, capture_output=True, text=True)
    if shown.returncode != 0:
        print(f"::notice::{base} has no releases/production.yaml: this PR seeds it, so only its shape is checked")
        return 0
    old = parse(shown.stdout)["platform"]
    new = head["platform"]
    if old == new:
        print("production's platform set is unchanged")
        return 0
    repo = os.environ["GITHUB_REPOSITORY"]
    labels = json.loads(os.environ.get("PR_LABELS") or "[]")
    runs = github(f"repos/{repo}/actions/workflows/release-drift.yml/runs?branch=master&status=completed&per_page=1")
    last = (runs or {}).get("workflow_runs") or []
    compat = _compat()
    cut = compat.crossed(compat.load(), build_of(old), build_of(new))
    if cut:
        print("Flag day: " + "; ".join(f"{b['since']} {b['ref']}" for b in cut))
    problems = promotion_problems(
        new,
        soak=lambda: soak_problem(new, staged_runs(base), soak_hours(new, labels), time.time()),
        releases=release_problems(new, repo, os.environ.get("TEE_REPOSITORY", "calimero-network/mero-tee")),
        drift_ok=bool(last) and last[0].get("conclusion") == "success",
        cut=cut,
        approved=lambda: approvers(
            github(f"repos/{repo}/pulls/{os.environ['PR_NUMBER']}/reviews?per_page=100") or [], os.environ.get("PR_AUTHOR", "")
        ),
        backup=backup_problem,
    )
    print(f"Breaks between {build_of(old)} and {build_of(new)}:")
    compat.main(["notes", build_of(old), build_of(new)])
    for p in problems:
        print(f"::error file=releases/production.yaml::{p}")
    if not problems:
        print(f"production: {old} -> {new}: ok")
    return 1 if problems else 0


# ------------------------------------------------------------------- the pin job


def plan(env: str) -> list[dict]:
    staging, production = load("staging"), load("production")
    if env == "production":
        p = production["platform"]
        return [{"version": p["mero_tee"], "ring": None, "core": p["core"], "build": p["build"]}]
    calls = []
    for ring in STAGING_RINGS:
        p = staging["platform"] if staging["rings"][ring] == "platform" else production["platform"]
        calls.append({"version": p["mero_tee"], "ring": ring, "core": p["core"], "build": p["build"]})
    return calls


def oidc_token(audience: str) -> str:
    url, bearer = os.environ.get("ACTIONS_ID_TOKEN_REQUEST_URL"), os.environ.get("ACTIONS_ID_TOKEN_REQUEST_TOKEN")
    if not url or not bearer:
        raise PinError("no GitHub OIDC token: the job needs `permissions: id-token: write`")
    status, body = http_json(f"{url}&audience={urllib.parse.quote(audience, safe='')}", token=bearer, auth="bearer")
    if status != 200 or not isinstance(body, dict) or not body.get("value"):
        raise PinError(f"the OIDC token request failed: {status}")
    return body["value"]


def apply(env: str, dry_run: bool = False) -> int:
    data = load(env)
    calls = plan(env)
    source = os.environ.get("GITHUB_SHA", "")
    if env == "production" and not dry_run:
        problems = release_problems(
            data["platform"],
            os.environ["GITHUB_REPOSITORY"],
            os.environ.get("TEE_REPOSITORY", "calimero-network/mero-tee"),
            check_core=bool(CLEAN_RE.match(data["platform"]["core"])) or prerelease_exception(data["platform"]) is not None,
        )
        if problems:
            for p in problems:
                print(f"::error::{p}")
            return 1
    for call in calls:
        print(f"{env}: pin {call['version']}" + (f" as ring {call['ring']}'s default" if call["ring"] else ""))
    if dry_run:
        return 0
    token = oidc_token(data["manager"])
    failed = False
    for call in calls:
        status, body = http_json(f"{data['manager']}/api/machine/releases/pin", token=token, method="POST", body=dict(call, source=source))
        if status == 200:
            print(f"  {'changed' if body.get('changed') else 'unchanged'}: {call['version']} {call['ring'] or ''}")
        else:
            failed = True
            print(f"::error::{env} manager refused {call['version']} ({call['ring'] or 'active pin'}): {status} {body}")
    return 1 if failed else 0


def drift() -> int:
    staging, production = load("staging"), load("production")
    want = production["platform"]["mero_tee"]
    states = {}
    for env, data in (("staging", staging), ("production", production)):
        status, body = http_json(f"{data['manager']}/api/machine/releases/state", token=oidc_token(data["manager"]))
        if status != 200 or not isinstance(body, dict):
            print(f"::error::{env} manager state: {status} {body}")
            return 1
        states[env] = body
    s, p = states["staging"], states["production"]
    problems, notes = [], []
    if p.get("active_pin") != want:
        problems.append(f"production's active pin is {p.get('active_pin')}, production.yaml says {want}")
    rings = s.get("ring_defaults") or {}
    for ring in ("production-line", "services"):
        if rings.get(ring) != want:
            problems.append(f"staging ring {ring} defaults to {rings.get(ring)}, production runs {want}")
        for c in s.get("clusters") or []:
            if c.get("ring") == ring and c.get("release_version") != want:
                problems.append(f"staging cluster {c.get('name')} ({ring}) runs {c.get('release_version')}, production runs {want}")
    if rings.get("candidate") != staging["platform"]["mero_tee"]:
        notes.append(f"staging ring candidate defaults to {rings.get('candidate')}, staging.yaml says {staging['platform']['mero_tee']}")
    rows = {env: {r["version"]: r for r in states[env].get("pins") or []} for env in states}
    a, b = rows["production"].get(want), rows["staging"].get(want)
    if not a or not b:
        problems.append(f"{want} is not pinned in {'production' if not a else 'staging'}: the catalog rows cannot be compared")
    else:
        for field in ("kms_release_tag", "kms_policy_sha256", "merod_release_tag", "merod_policy_sha256"):
            if a.get(field) != b.get(field):
                problems.append(f"{want}'s catalog row differs in {field}: production {a.get(field)}, staging {b.get(field)}")
    for n in notes:
        print(f"::warning::{n}")
    for p_ in problems:
        print(f"::error::{p_}")
    if not problems:
        print(f"no drift: production and staging's production-line and services rings run {want}")
    return 1 if problems else 0


# ------------------------------------------------------------------- main


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    sub = ap.add_subparsers(dest="cmd", required=True)
    sub.add_parser("check")
    g = sub.add_parser("get")
    g.add_argument("env", choices=FILES)
    g.add_argument("key")
    s = sub.add_parser("stage")
    s.add_argument("--mero-tee", required=True)
    s.add_argument("--merod", required=True)
    s.add_argument("--ref", required=True)
    p = sub.add_parser("promote")
    p.add_argument("--mero-tee", required=True)
    c = sub.add_parser("check-pr")
    c.add_argument("--base", required=True)
    a = sub.add_parser("apply")
    a.add_argument("env", choices=FILES)
    a.add_argument("--dry-run", action="store_true")
    sub.add_parser("drift")
    args = ap.parse_args(argv)
    try:
        if args.cmd == "check":
            for env in FILES:
                load(env)
            print("releases/staging.yaml and releases/production.yaml: ok")
            return 0
        if args.cmd == "get":
            value = get(load(args.env), args.key)
            print("" if value is None else value)
            return 0
        if args.cmd == "stage":
            return stage(args.mero_tee, args.merod, args.ref)
        if args.cmd == "promote":
            return promote(args.mero_tee)
        if args.cmd == "check-pr":
            return check_pr(args.base)
        if args.cmd == "apply":
            return apply(args.env, args.dry_run)
        return drift()
    except (PinError, OSError, subprocess.CalledProcessError) as e:
        print(f"::error::{e}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
