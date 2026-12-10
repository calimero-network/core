#!/usr/bin/env python3
"""Names a release cut, and stamps that name into a checkout.

A cut is the push of a commit titled `chore(release): cut X.Y.Z` (its pull
request's title) to master or to `release/X.Y`. The commit carries the release
`X.Y.Z` in `[workspace.metadata.workspaces]` of the root Cargo.toml (an older
candidate's suffix, `X.Y.Z-rc.N`, is ignored); the cut takes the next number of
one counter shared by every branch and never reset, the highest `-rc.N` among
the repository's tags from 1.0.0 on plus one: `X.Y.Z-rc.N` (the 0.x lines kept
counters of their own; 0.11.0 reached rc.90). release.yml runs this
under a lock, so two cuts never take the same number.

    release-cut.py plan --version V --ref REF --subject S --tags FILE --here FILE
        Prints `cut=`, `name=` and `reused=` lines for $GITHUB_OUTPUT.
        --tags lists every tag of the repository, one per line; --here the tags
        that point at the commit being cut. A cut whose commit already carries a
        candidate tag of its release reuses that name (a re-run), never a new one.
        Exit 2 when the push is a cut that cannot be named (the title names
        another release, or the branch is not that release's).

    release-cut.py promotion --ref REF --tags FILE --here FILE
        Prints `candidate=`, `final=` and `latest=` lines for $GITHUB_OUTPUT: a
        promotion runs from the candidate tag X.Y.Z-rc.N (REF), whose commit must
        carry it (--here), and makes the final X.Y.Z; `latest` is whether X.Y.Z
        is the highest final of all (--tags), so a hotfix of an older line never
        takes `latest`. Exit 2 when REF is not a candidate tag on its commit.
        The caller checks that the commit is on master or a release/X.Y branch.

    release-cut.py stamp NAME
        Writes NAME into the root Cargo.toml's release version and, through
        scripts/sdks.py version-sync, into VERSION and every SDK, in a throwaway
        checkout that is about to build or publish the cut.

See RELEASING.md, "How a release is cut".
"""

from __future__ import annotations

import argparse
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"

CORE_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z.-]+)?$")
CANDIDATE_TAG_RE = re.compile(r"^(\d+\.\d+\.\d+)-rc\.(\d+)$")
CUT_SUBJECT_RE = re.compile(r"^chore\(release\): cut (\d+\.\d+\.\d+)(?:-rc\.\d+)?(?:\s|$)")
RELEASE_BRANCH_RE = re.compile(r"^refs/heads/release/(\d+)\.(\d+)$")


class CutError(Exception):
    """A push that is a cut but cannot be named."""


def release_of(version: str) -> str:
    """`X.Y.Z` of a workspace version, `1.0.0-rc.44` or `1.0.0`."""
    m = CORE_RE.match(version.strip())
    if not m:
        raise CutError(f"{version!r} is not a release version like 1.0.0 or 1.0.0-rc.44")
    return ".".join(m.group(1, 2, 3))


def cut_release(subject: str) -> str | None:
    """The `X.Y.Z` a commit subject cuts, or None when it is not a cut."""
    m = CUT_SUBJECT_RE.match(subject)
    return m.group(1) if m else None


def check_branch(release: str, ref: str) -> None:
    """A cut runs from master, or from `release/X.Y` for an `X.Y.*` release."""
    if ref == "refs/heads/master":
        return
    m = RELEASE_BRANCH_RE.match(ref)
    if not m:
        raise CutError(f"{ref} is neither master nor a release/X.Y branch; a cut runs only from those")
    if release.split(".")[:2] != [m.group(1), m.group(2)]:
        raise CutError(f"{ref} cuts {m.group(1)}.{m.group(2)}.* releases; this commit carries {release}")


# The counter starts with 1.0.0: the 0.x lines numbered their own candidates
# (0.11.0 reached rc.90), and 1.0.0's began again at rc.1.
FIRST_COUNTED_MAJOR = 1


def next_counter(tags: list[str]) -> int:
    """One more than the highest `-rc.N` of any release from 1.0.0 on, 1 when there is none."""
    counters = [
        int(m.group(2))
        for t in tags
        if (m := CANDIDATE_TAG_RE.match(t.strip())) and int(m.group(1).split(".")[0]) >= FIRST_COUNTED_MAJOR
    ]
    return max(counters, default=0) + 1


def plan(version: str, ref: str, subject: str, tags: list[str], here: list[str]) -> dict[str, str]:
    cuts = cut_release(subject)
    if cuts is None:
        return {"cut": "false", "name": "", "reused": "false"}
    release = release_of(version)
    if cuts != release:
        raise CutError(f"the title cuts {cuts}, but the commit carries {release} in Cargo.toml")
    check_branch(release, ref)
    own = sorted(
        (int(m.group(2)), t.strip())
        for t in here
        if (m := CANDIDATE_TAG_RE.match(t.strip())) and m.group(1) == release
    )
    if own:
        return {"cut": "true", "name": own[-1][1], "reused": "true"}
    return {"cut": "true", "name": f"{release}-rc.{next_counter(tags)}", "reused": "false"}


FINAL_TAG_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)$")


def promotion(ref: str, tags: list[str], here: list[str]) -> dict[str, str]:
    """What a promotion run from `ref` makes: the final of the candidate it names."""
    candidate = ref[len("refs/tags/") :] if ref.startswith("refs/tags/") else ""
    m = CANDIDATE_TAG_RE.match(candidate)
    if not m:
        raise CutError(f"a promotion runs from a candidate tag like refs/tags/1.0.0-rc.45, not {ref}")
    if candidate not in {t.strip() for t in here}:
        raise CutError(f"the commit this run checked out does not carry the candidate tag {candidate}")
    final = m.group(1)
    key = tuple(int(x) for x in final.split("."))
    finals = [tuple(int(x) for x in f.groups()) for t in tags if (f := FINAL_TAG_RE.match(t.strip()))]
    latest = all(key >= f for f in finals if f[0] >= FIRST_COUNTED_MAJOR)
    return {"candidate": candidate, "final": final, "latest": "true" if latest else "false"}


def stamp_cargo(text: str, name: str) -> str:
    """Cargo.toml's text with `version` under [workspace.metadata.workspaces] set to `name`."""
    section = re.search(r"^\[workspace\.metadata\.workspaces\][^\n]*\n", text, re.M)
    if not section:
        raise CutError("the root Cargo.toml has no [workspace.metadata.workspaces]")
    start = section.end()
    end_m = re.search(r"^\[", text[start:], re.M)
    end = start + end_m.start() if end_m else len(text)
    body, n = re.subn(r'^(version\s*=\s*")[^"]*(")', rf"\g<1>{name}\g<2>", text[start:end], count=1, flags=re.M)
    if n != 1:
        raise CutError("[workspace.metadata.workspaces] in the root Cargo.toml has no version")
    return text[:start] + body + text[end:]


def workspace_version(text: str) -> str:
    """`version` under [workspace.metadata.workspaces] in Cargo.toml's text."""
    section = re.search(r"^\[workspace\.metadata\.workspaces\][^\n]*\n", text, re.M)
    body = text[section.end() :] if section else ""
    end = re.search(r"^\[", body, re.M)
    m = re.search(r'^version\s*=\s*"([^"]*)"', body[: end.start()] if end else body, re.M)
    if not m:
        raise CutError("[workspace.metadata.workspaces] in the root Cargo.toml has no version")
    return m.group(1)


def stamp(name: str) -> None:
    if not CANDIDATE_TAG_RE.match(name) and not re.match(r"^\d+\.\d+\.\d+$", name):
        raise CutError(f"{name!r} is not a release name like 1.0.0-rc.45")
    current = CARGO_TOML.read_text()
    carried = workspace_version(current)
    if release_of(name) != release_of(carried):
        raise CutError(f"{name} is not a cut of the commit's release {carried}")
    # newline="\n": a Windows runner would otherwise rewrite every line ending.
    with open(CARGO_TOML, "w", newline="\n") as f:
        f.write(stamp_cargo(current, name))
    subprocess.run([sys.executable, str(ROOT / "scripts" / "sdks.py"), "version-sync", name], check=True)


def _lines(path: str) -> list[str]:
    return [line for line in Path(path).read_text().splitlines() if line.strip()]


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    sub = ap.add_subparsers(dest="command", required=True)
    p = sub.add_parser("plan")
    p.add_argument("--version", required=True)
    p.add_argument("--ref", required=True)
    p.add_argument("--subject", required=True)
    p.add_argument("--tags", required=True)
    p.add_argument("--here", required=True)
    pr = sub.add_parser("promotion")
    pr.add_argument("--ref", required=True)
    pr.add_argument("--tags", required=True)
    pr.add_argument("--here", required=True)
    s = sub.add_parser("stamp")
    s.add_argument("name")
    args = ap.parse_args(argv)
    try:
        if args.command in ("plan", "promotion"):
            if args.command == "plan":
                out = plan(args.version, args.ref, args.subject, _lines(args.tags), _lines(args.here))
            else:
                out = promotion(args.ref, _lines(args.tags), _lines(args.here))
            for key, value in out.items():
                print(f"{key}={value}")
        else:
            stamp(args.name)
            print(f"stamped {args.name}")
    except CutError as e:
        print(f"::error::{e}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
