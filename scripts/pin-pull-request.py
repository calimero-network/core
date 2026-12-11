#!/usr/bin/env python3
"""Which pull request a pin workflow refreshes, or opens, for the branch it just pushed.

`fleet-bump.yml` and `upgrade-from-pin.yml` push a branch named after the version
(`chore/core-staging-1.0.0-rc.46`, `chore/upgrade-from-1.0.0-rc.47`) and then refresh the
pull request on it, or open one. Only an OPEN pull request can be refreshed. One that was
closed (or merged) earlier stays that way: GitHub will not reopen a pull request whose
branch was force-pushed after it closed, so refreshing it would leave the pushed branch
with no open pull request and the run green. Instead a new one is opened, and its body
says which one it replaces.

    plan          the action for the branch: `refresh` the open pull request `number`, or
                  `open` a new one; `replaces` and `note` name the closed or merged one it
                  replaces, when there is one
    require-open  the open pull request's number on stdout; exits 1 with an `::error::`
                  when the branch has none (the end of every run that pushed it)

Both take `--repo owner/name --branch B`; `--github-output FILE` appends the plan's
`key=value` lines there as well as printing them. The token is GH_TOKEN or GITHUB_TOKEN,
else `gh auth token`. Both only read:

    python3 -I scripts/pin-pull-request.py plan --repo calimero-network/apps \\
        --branch chore/core-staging-1.0.0-rc.46
"""

from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import urllib.error
import urllib.parse
import urllib.request

API = "https://api.github.com"


def fail(message: str) -> None:
    print(f"pin-pull-request: {message}", file=sys.stderr)
    sys.exit(1)


def token() -> str:
    found = os.environ.get("GH_TOKEN") or os.environ.get("GITHUB_TOKEN")
    if found:
        return found
    try:
        return subprocess.run(["gh", "auth", "token"], check=True, capture_output=True, text=True).stdout.strip()
    except (OSError, subprocess.CalledProcessError):
        fail("no token: set GH_TOKEN, or log in with `gh auth login`")
    return ""  # unreachable: fail exits


def api(method: str, path: str):
    """One GitHub REST call; the parsed JSON response."""
    request = urllib.request.Request(
        f"{API}{path}",
        method=method,
        headers={
            "Accept": "application/vnd.github+json",
            "Authorization": f"Bearer {token()}",
            "User-Agent": "pin-pull-request",
            "X-GitHub-Api-Version": "2022-11-28",
        },
    )
    try:
        with urllib.request.urlopen(request, timeout=60) as response:
            raw = response.read()
    except urllib.error.HTTPError as error:
        raise RuntimeError(f"{method} {path}: HTTP {error.code} {error.read()[:300]!r}") from None
    return json.loads(raw) if raw else []


def branch_pulls(repo: str, branch: str) -> list[dict]:
    """Every pull request, in any state, whose head is `branch` in `repo` itself (not a fork's)."""
    owner = repo.split("/", 1)[0]
    head = urllib.parse.quote(f"{owner}:{branch}", safe="")
    pulls, page = [], 1
    while True:
        batch = api("GET", f"/repos/{repo}/pulls?state=all&head={head}&per_page=100&page={page}")
        pulls += batch
        if len(batch) < 100:
            break
        page += 1
    return [
        pr
        for pr in pulls
        if (pr.get("head") or {}).get("ref") == branch
        and ((pr.get("head") or {}).get("repo") or {}).get("full_name") == repo
    ]


def state(pr: dict) -> str:
    """open, closed or merged (the REST API says `closed` for a merged one)."""
    return "merged" if pr.get("merged_at") else str(pr.get("state"))


def open_number(pulls: list[dict]) -> int | None:
    """The open pull request on the branch (the newest, should there be more than one)."""
    numbers = [pr["number"] for pr in pulls if pr.get("state") == "open"]
    return max(numbers) if numbers else None


def plan(pulls: list[dict]) -> dict[str, str]:
    """`refresh` the open pull request, else `open` a new one, naming the one it replaces."""
    number = open_number(pulls)
    if number is not None:
        return {"action": "refresh", "number": str(number), "replaces": "", "note": ""}
    closed = [pr for pr in pulls if pr.get("state") == "closed"]
    if not closed:
        return {"action": "open", "number": "", "replaces": "", "note": ""}
    last = max(closed, key=lambda pr: pr["number"])
    note = (
        f"Replaces #{last['number']}, {state(last)} before this branch was pushed again: "
        "GitHub does not reopen a pull request whose branch was force-pushed after it closed."
    )
    return {"action": "open", "number": "", "replaces": str(last["number"]), "note": note}


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=["plan", "require-open"])
    parser.add_argument("--repo", required=True, help="owner/name of the repository the branch is in")
    parser.add_argument("--branch", required=True, help="the branch the workflow pushed")
    parser.add_argument("--github-output", help="also append the plan's key=value lines to this file")
    args = parser.parse_args()

    try:
        pulls = branch_pulls(args.repo, args.branch)
    except RuntimeError as error:
        fail(f"could not list the pull requests of {args.branch} in {args.repo}: {error}")

    if args.command == "require-open":
        number = open_number(pulls)
        if number is None:
            states = ", ".join(f"#{pr['number']} {state(pr)}" for pr in pulls) or "none at all"
            print(
                f"::error::{args.repo}: the branch {args.branch} was pushed but has no open pull request "
                f"(its pull requests: {states}). Open one by hand, or re-run this workflow.",
                file=sys.stderr,
            )
            return 1
        print(number)
        return 0

    lines = [f"{key}={value}" for key, value in plan(pulls).items()]
    print("\n".join(lines))
    if args.github_output:
        with open(args.github_output, "a", encoding="utf-8") as out:
            out.write("".join(f"{line}\n" for line in lines))
    return 0


if __name__ == "__main__":
    sys.exit(main())
