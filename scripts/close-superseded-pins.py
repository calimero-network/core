#!/usr/bin/env python3
"""Close the pin pull requests an earlier core cut left open, once a later one is open.

Also core's own upgrade path pin (`--kind upgrade-from`, upgrade-from-pin.yml), the same way.

`fleet-bump.yml` opens one pull request per consumer and surface for every core version
(`chore(pins): stage the Calimero SDK 1.0.0-rc.46 as the candidate pins`). Nothing closed
the previous version's when the next arrived, so they piled up. After the workflow opens
or refreshes the pull request `--keep` for `--version` of `--kind`, this closes every other
OPEN pull request in `--repo` that

  - was opened by `--bot` (a GitHub App: its user type is `Bot`), never a person's,
  - has a title of the same kind (KINDS below; each kind lists the titles fleet-bump has
    written for it, the legacy `chore(deps): pin ...` form included), and
  - names an earlier version than `--version`. A later one is left open: re-running the
    bump of an old version must not close the newer cut's pull request.

Each is commented on (`Superseded by #<keep>: <version>.`) and closed, and its branch is
deleted when fleet-bump made it: the branch lives in the same repository, is named as
fleet-bump names that kind's branch for that version, its head commit is the bot's, and no
other open pull request uses it. Anything else keeps its branch.

The token is GH_TOKEN or GITHUB_TOKEN, else `gh auth token`. `--dry-run` reads only, and
prints what it would do:

    python3 -I scripts/close-superseded-pins.py --repo calimero-network/apps \\
        --kind cargo --version 1.0.0-rc.46 --dry-run
"""

from __future__ import annotations

import argparse
import json
import os
import re
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

API = "https://api.github.com"
DEFAULT_BOT = "gh-actions-calimero[bot]"
VERSION = r"(?P<v>\d+\.\d+\.\d+(?:-[0-9A-Za-z.-]+)?)"
VERSION_RE = re.compile(rf"^{VERSION}$")


def title(prefix: str, rest: str) -> re.Pattern:
    """A fleet-bump title: `prefix: rest`, with `!` before the colon when it crosses a major."""
    return re.compile(rf"^{re.escape(prefix)}!?: {rest}$")


# kind -> (the titles fleet-bump writes for it, the branches it pushes them on). The kind is
# the surface, `-promotion` appended for a promotion of the apps repository's staged pins:
# a cut never supersedes a promotion, nor a promotion a cut.
KINDS: dict[str, tuple[list[re.Pattern], list[str]]] = {
    "cargo": (
        [
            title("chore(deps)", rf"pin the Calimero SDK to {VERSION}"),
            title("chore(pins)", rf"stage the Calimero SDK {VERSION} as the candidate pins"),
        ],
        ["chore/core-{v}", "chore/core-staging-{v}"],
    ),
    "npm": (
        [
            title("chore(deps)", rf"pin the Calimero JavaScript SDKs and components to {VERSION}"),
            title("chore(pins)", rf"stage the Calimero JavaScript SDKs {VERSION} as the candidate pins"),
        ],
        ["chore/core-sdks-{v}", "chore/core-staging-sdks-{v}"],
    ),
    "mobile": (
        [
            title("chore(deps)", rf"pin the Calimero mobile SDKs to {VERSION}"),
            title("chore(pins)", rf"stage the Calimero mobile SDKs {VERSION} as the candidate pins"),
        ],
        ["chore/core-mobile-{v}", "chore/core-staging-mobile-{v}"],
    ),
    "tee": (
        [title("chore(image)", rf"bundle merod {VERSION} and cut a new image version")],
        ["chore/core-{v}"],
    ),
    "cargo-promotion": (
        [title("chore(pins)", rf"promote core {VERSION}: main takes the staged pins and lockfiles")],
        ["chore/core-{v}"],
    ),
    "mobile-promotion": (
        [title("chore(pins)", rf"promote core {VERSION}: the mobile apps take the staged SDK pins")],
        ["chore/core-mobile-{v}"],
    ),
    # Not a consumer's pin: core's own `.github/upgrade-from`, which upgrade-from-pin.yml
    # points at each published cut (scripts/release/upgrade-from-pin.py writes the title).
    "upgrade-from": (
        [title("chore(release)", rf"upgrade path from {VERSION}")],
        ["chore/upgrade-from-{v}"],
    ),
}


def fail(message: str) -> None:
    print(f"close-superseded-pins: {message}", file=sys.stderr)
    sys.exit(1)


def version_key(version: str) -> tuple:
    """SemVer precedence: a release sorts after its pre-releases, numeric identifiers numerically."""
    core, _, pre = version.partition("-")
    major, minor, patch = (int(x) for x in core.split("."))
    if not pre:
        return (major, minor, patch, 1, ())
    ids = tuple((0, int(i), "") if i.isdigit() else (1, 0, i) for i in pre.split("."))
    return (major, minor, patch, 0, ids)


def title_version(kind: str, pr_title: str) -> str | None:
    """The version a title of `kind` names, or None when the title is not that kind's."""
    for pattern in KINDS[kind][0]:
        match = pattern.match(pr_title)
        if match:
            return match.group("v")
    return None


def token() -> str:
    found = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if found:
        return found
    try:
        return subprocess.run(["gh", "auth", "token"], check=True, capture_output=True, text=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        fail("no token: set GH_TOKEN, or log in with `gh auth login`")
    return ""  # unreachable: fail exits


def api(method: str, path: str, body: dict | None = None):
    """One GitHub REST call; the parsed JSON response, or None for an empty one."""
    request = urllib.request.Request(
        f"{API}{path}",
        method=method,
        data=None if body is None else json.dumps(body).encode(),
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token()}",
            "User-Agent": "close-superseded-pins",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            raw = response.read()
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"{method} {path}: HTTP {error.code} {error.read()[:300]!r}") from None
    return json.loads(raw) if raw else None


def open_pulls(repo: str) -> list[dict]:
    pulls, page = [], 1
    while True:
        batch = api("GET", f"/repos/{repo}/pulls?state=open&per_page=100&page={page}")
        pulls += batch
        if len(batch) < 100:
            return pulls
        page += 1


def superseded(pulls: list[dict], kind: str, version: str, bot: str, keep: int | None) -> list[tuple[dict, str]]:
    """(pull request, its version) for each one this run closes."""
    newest = version_key(version)
    picked = []
    for pr in pulls:
        if pr["number"] == keep or pr.get("state") != "open":
            continue
        user = pr.get("user") or {}
        if user.get("login") != bot or user.get("type") != "Bot":
            continue
        found = title_version(kind, pr["title"])
        if found is None or version_key(found) >= newest:
            continue
        picked.append((pr, found))
    return picked


def branch_to_delete(repo: str, pr: dict, kind: str, found: str, bot: str, pulls: list[dict]) -> str | None:
    """The pull request's branch, when fleet-bump made it and nothing else uses it."""
    head = pr.get("head") or {}
    ref = head.get("ref")
    if (head.get("repo") or {}).get("full_name") != repo:
        return None
    if ref not in [name.format(v=found) for name in KINDS[kind][1]]:
        return None
    if any(o["number"] != pr["number"] and (o.get("head") or {}).get("ref") == ref for o in pulls):
        return None
    commit = api("GET", f"/repos/{repo}/commits/{urllib.parse.quote(head['sha'])}")
    if ((commit or {}).get("author") or {}).get("login") != bot:
        return None
    return ref


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--repo", required=True, help="owner/name of the consumer repository")
    parser.add_argument("--kind", required=True, choices=sorted(KINDS))
    parser.add_argument("--version", required=True, help="the core version just pinned")
    parser.add_argument("--keep", type=int, help="the pull request just opened or refreshed")
    parser.add_argument("--bot", default=DEFAULT_BOT, help=f"the App's login (default {DEFAULT_BOT})")
    parser.add_argument("--dry-run", action="store_true", help="read only; print what would be done")
    args = parser.parse_args()

    if not VERSION_RE.match(args.version):
        fail(f"--version {args.version!r} is not a version")
    if args.keep is None and not args.dry_run:
        fail("--keep is required unless --dry-run")
    keep = f"#{args.keep}" if args.keep is not None else "#<new>"
    say = "would " if args.dry_run else ""

    pulls = open_pulls(args.repo)
    picked = superseded(pulls, args.kind, args.version, args.bot, args.keep)
    print(f"{args.repo}: {len(pulls)} open pull requests; {len(picked)} {args.kind} pin pull request(s) before {args.version} by {args.bot}")
    errors = 0
    for pr, found in picked:
        number = pr["number"]
        try:
            ref = branch_to_delete(args.repo, pr, args.kind, found, args.bot, pulls)
            print(f"  {say}close #{number} ({found}): {pr['title']}")
            print(f"    {say}comment: Superseded by {keep}: {args.version}.")
            print(f"    {say}delete branch {ref}" if ref else f"    keep branch {pr['head'].get('ref')}")
            if args.dry_run:
                continue
            api("POST", f"/repos/{args.repo}/issues/{number}/comments", {"body": f"Superseded by {keep}: {args.version}."})
            api("PATCH", f"/repos/{args.repo}/pulls/{number}", {"state": "closed"})
            if ref:
                api("DELETE", f"/repos/{args.repo}/git/refs/heads/{urllib.parse.quote(ref)}")
        except RuntimeError as error:
            errors += 1
            print(f"::warning::could not close #{number} in {args.repo}: {error}", file=sys.stderr)
    return 1 if errors else 0


if __name__ == "__main__":
    sys.exit(main())
