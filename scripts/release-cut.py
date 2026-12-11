#!/usr/bin/env python3
"""Names a release cut, and stamps that name into a checkout.

A cut is the push of a commit titled `chore(release): cut X.Y.Z` (its pull
request's title) to master. The commit carries the release
`X.Y.Z` in `[workspace.metadata.workspaces]` of the root Cargo.toml (an older
candidate's suffix, `X.Y.Z-rc.N`, is ignored); the cut takes the next number of
one counter shared by every release and never reset, the highest `-rc.N` among
the repository's tags from 1.0.0 on plus one: `X.Y.Z-rc.N` (the 0.x lines kept
counters of their own; 0.11.0 reached rc.90). release.yml runs this
under a lock, so two cuts never take the same number.

    release-cut.py plan --version V --ref REF --subject S --tags FILE --here FILE
        Prints `cut=`, `name=` and `reused=` lines for $GITHUB_OUTPUT.
        --tags lists every tag of the repository, one per line; --here the tags
        that point at the commit being cut. A cut whose commit already carries a
        candidate tag of its release reuses that name (a re-run), never a new one.
        Exit 2 when the push is a cut that cannot be named (the title names
        another release, or the branch is not master).

    release-cut.py promotion --ref REF --tags FILE --here FILE
        Prints `candidate=`, `final=`, `latest=` and `npm_tag=` lines for
        $GITHUB_OUTPUT: a promotion runs from the candidate tag X.Y.Z-rc.N (REF),
        whose commit must carry it (--here), and makes the final X.Y.Z; `latest`
        is whether X.Y.Z is the highest final of all (--tags), so a hotfix of an
        older line never takes `latest`. `npm_tag` is the dist-tag the final's
        JavaScript SDKs publish under: `latest`, or `latest-X.Y` for an older
        line (npm refuses a tag that is a semver range, such as `X.Y`). Exit 2
        when REF is not a candidate tag on its commit. The caller checks that
        the commit is on master.

    release-cut.py check-compat [--subject S] [--tags FILE] [--body FILE]
        What a cut changes for the clusters on the release before it, printed
        plainly: the name this cut would take, the previous published release
        (the highest candidate or final tag from 1.0.0 on below it), the
        `hard-cutover` breaks of compat.yaml with `since` in (previous, cut], and
        whether `upgrade_from` lists the previous release. Either one is a flag
        day: every cluster on the previous release is recreated, not rolled. A
        flag day fails unless the pull request body (--body, else $PR_BODY)
        carries `Flag day accepted: <reason>` and `Data: none carried` or
        `Data: <the migration that carries it>`; once compat.yaml names a
        `baseline`, `Data: none carried` fails outright. --subject is the pull
        request title (a title that is not a cut passes; none checks the tree's
        release as a cut). --tags lists the repository's tags, one per line;
        without it they are read with `git ls-remote --tags origin`. Exit 1 on a
        problem, 2 when the title cannot be a cut of this tree. CI runs it on
        every pull request (release-cut-compat.yml).

    release-cut.py stamp NAME
        Writes NAME into the root Cargo.toml's release version and, through
        scripts/sdks.py version-sync, into VERSION and every SDK, in a throwaway
        checkout that is about to build or publish the cut.

See RELEASING.md, "How a release is cut".
"""

from __future__ import annotations

import argparse
import os
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CARGO_TOML = ROOT / "Cargo.toml"

CORE_RE = re.compile(r"^(\d+)\.(\d+)\.(\d+)(?:-[0-9A-Za-z.-]+)?$")
CANDIDATE_TAG_RE = re.compile(r"^(\d+\.\d+\.\d+)-rc\.(\d+)$")
CUT_SUBJECT_RE = re.compile(r"^chore\(release\): cut (\d+\.\d+\.\d+)(?:-rc\.\d+)?(?:\s|$)")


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


def check_branch(ref: str) -> None:
    """A cut runs from master only."""
    if ref != "refs/heads/master":
        raise CutError(f"{ref} is not master; a cut runs only from master")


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
    check_branch(ref)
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
    npm_tag = "latest" if latest else "latest-{}.{}".format(*key[:2])
    return {"candidate": candidate, "final": final, "latest": "true" if latest else "false", "npm_tag": npm_tag}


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


# A cut's flag-day acknowledgement, in the pull request body: the two lines
# RELEASING.md ("Cutting a flag day") names. Leading markup (`- `, `**`) is allowed.
ACK_RE = re.compile(r"^\W*flag day accepted\W*:\W*(\w.*?)\s*$", re.IGNORECASE)
DATA_RE = re.compile(r"^\W*data\W*:\W*(\w.*?)[\s*_]*$", re.IGNORECASE)
NO_DATA_RE = re.compile(r"^none\b", re.IGNORECASE)
CUT_PREFIX = "chore(release): cut "


def _load_sibling(name: str, path: Path):
    """A sibling script as a module (compat.py needs PyYAML, which `stamp` does not)."""
    import importlib.util

    sys.dont_write_bytecode = True  # leave no __pycache__ in the tree
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


def previous_release(tags: list[str], name: str, key) -> str | None:
    """The highest candidate or final tag from 1.0.0 on that orders before the cut `name`."""
    released = [
        t.strip()
        for t in tags
        if (m := CANDIDATE_TAG_RE.match(t.strip()) or FINAL_TAG_RE.match(t.strip()))
        and int(m.group(1).split(".")[0]) >= FIRST_COUNTED_MAJOR
    ]
    before = [t for t in released if key(t) < key(name)]
    return max(before, key=key, default=None)


def body_lines(body: str) -> list[str]:
    """The body's lines as rendered: HTML comments and fenced code do not count."""
    tb = _load_sibling("check_trust_boundary", ROOT / "scripts" / "check-trust-boundary.py")
    return list(tb.visible_lines(body))


def cut_compat(data: dict, release: str, tags: list[str], body: str, compat) -> tuple[list[str], list[str]]:
    """What a cut of `release` does to the clusters on the release before it: (report, problems)."""
    key = compat.key
    name = f"{release}-rc.{next_counter(tags)}"
    previous = previous_release(tags, name, key)
    report = [f"This cut of {release} is named {name}; the previous published release is {previous or 'none'}."]
    problems: list[str] = []
    if previous is None:
        report.append("No earlier release from 1.0.0 on: no cluster rolls onto this cut.")
        return report, problems

    new = compat.crossed(data, previous, name)
    if new:
        report.append(f"Hard cutovers this cut introduces (compat.yaml breaks, since in ({previous}, {name}]):")
        report += [f"  - since {b['since']} {b['ref'] or '(no ref)'}: {b['why']}" for b in new]
    else:
        report.append(f"Hard cutovers this cut introduces: none (no compat.yaml break since in ({previous}, {name}]).")
    others = compat.crossed(data, previous, name, tuple(k for k in compat.KINDS if k != "hard-cutover"))
    for b in others:
        report.append(f"Also new, {b['kind']}: since {b['since']} {b['ref'] or '(no ref)'}: {b['why']}")
    ahead = [b for b in data["breaks"] if b["kind"] == "hard-cutover" and key(b["since"]) > key(name)]
    for b in ahead:
        problems.append(
            f"compat.yaml declares a hard cutover since {b['since']}, after this cut ({name}) that carries it: "
            f"set its `since` to {name}"
        )

    covered = any(key(v) == key(previous) for v in data["upgrade_from"])
    listed = ", ".join(data["upgrade_from"]) or "empty"
    if covered:
        report.append(
            f"compat.yaml upgrade_from lists {previous} ({listed}): clusters on it roll onto this cut in place."
        )
    else:
        report.append(
            f"compat.yaml upgrade_from does not list {previous} ({listed}): "
            f"mdma offers no in-place jump from it onto this cut."
        )

    if not new and covered:
        return report, problems

    report.append(
        f"FLAG DAY: every cluster on {previous} is recreated on {name}, not rolled; "
        "with no data carried, every app on it starts empty."
    )
    lines = body_lines(body)
    acks = [m[1] for line in lines if (m := ACK_RE.match(line))]
    datas = [m[1] for line in lines if (m := DATA_RE.match(line))]
    if not acks:
        problems.append(
            f"this cut is a flag day for clusters on {previous}: the PR body needs a line "
            "`Flag day accepted: <why this release recreates clusters>` and a line "
            '`Data: none carried` or `Data: <the migration that carries the data>` (RELEASING.md, "Cutting a flag day")'
        )
        return report, problems
    report.append(f"Flag day accepted: {acks[0]}")
    if not datas:
        problems.append("`Flag day accepted:` needs a `Data:` line: `Data: none carried` or `Data: <the migration>`")
        return report, problems
    report.append(f"Data: {datas[0]}")
    if NO_DATA_RE.match(datas[0]) and data["baseline"] is not None:
        problems.append(
            f"compat.yaml names the baseline {data['baseline']}: a flag day after a promoted release carries its data "
            "(`Data: <the migration>`); `Data: none carried` is refused, as mdma refuses a release naming a "
            "baseline with data_handoff none"
        )
    return report, problems


def check_compat(subject: str | None, tags: list[str], body: str) -> tuple[list[str], list[str]]:
    """The cut a pull request titled `subject` makes, checked against compat.yaml (CutError when it cannot be one)."""
    release = release_of(workspace_version(CARGO_TOML.read_text()))
    if subject is not None:
        cuts = cut_release(subject)
        if cuts is None:
            if subject.startswith(CUT_PREFIX):
                raise CutError(f"{subject!r} starts like a cut but names no release X.Y.Z")
            return [f"Not a release cut ({subject!r}): nothing to check."], []
        if cuts != release:
            raise CutError(f"the title cuts {cuts}, but the commit carries {release} in Cargo.toml")
    compat = _load_sibling("compat", ROOT / "scripts" / "release" / "compat.py")
    return cut_compat(compat.load(), release, tags, body, compat)


def _remote_tags() -> list[str]:
    out = subprocess.run(
        ["git", "ls-remote", "--tags", "--refs", "origin"], cwd=ROOT, check=True, capture_output=True, text=True
    ).stdout
    return [line.rsplit("refs/tags/", 1)[-1] for line in out.splitlines() if "refs/tags/" in line]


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
    cc = sub.add_parser("check-compat")
    cc.add_argument("--subject")
    cc.add_argument("--tags")
    cc.add_argument("--body")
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
        elif args.command == "check-compat":
            tags = _lines(args.tags) if args.tags else _remote_tags()
            body = Path(args.body).read_text() if args.body else os.environ.get("PR_BODY", "")
            report, problems = check_compat(args.subject, tags, body)
            print("\n".join(report))
            for p in problems:
                print(f"::error::{p}")
            return 1 if problems else 0
        else:
            stamp(args.name)
            print(f"stamped {args.name}")
    except CutError as e:
        print(f"::error::{e}", file=sys.stderr)
        return 2
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
