#!/usr/bin/env python3
"""Tests for close-superseded-pins.py: which pin pull requests a later cut closes, and how.

It closes pull requests in another repository, so each rule that keeps it off one it must
not touch (a person's, another kind's, a later version's, the one just opened) is a case.

    python3 scripts/tests/close-superseded-pins-test.py
"""

import contextlib
import importlib.util
import io
import re
import sys
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "close-superseded-pins.py"
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("close_superseded_pins", SCRIPT)
c = importlib.util.module_from_spec(spec)
spec.loader.exec_module(c)

REPO = "calimero-network/apps"
BOT = c.DEFAULT_BOT
BOT_USER = {"login": BOT, "type": "Bot"}


def pr(number, title, branch, user=BOT_USER, repo=REPO, sha=None):
    return {
        "number": number,
        "state": "open",
        "title": title,
        "user": user,
        "head": {"ref": branch, "sha": sha or f"sha{number}", "repo": {"full_name": repo}},
    }


STAGE = "chore(pins): stage the Calimero SDK {} as the candidate pins"
STAGE_NPM = "chore(pins): stage the Calimero JavaScript SDKs {} as the candidate pins"
STAGE_MOBILE = "chore(pins): stage the Calimero mobile SDKs {} as the candidate pins"
LEGACY_MOBILE = "chore(deps): pin the Calimero mobile SDKs to {}"


class FakeApi:
    """Answers GETs from `pulls` and `commit_authors`; records every write."""

    def __init__(self, pulls, commit_authors=None):
        self.pulls, self.authors, self.writes = pulls, commit_authors or {}, []

    def __call__(self, method, path, body=None):
        if method == "GET" and "/pulls?" in path:
            return self.pulls if "page=1" in path else []
        if method == "GET" and "/commits/" in path:
            return {"author": {"login": self.authors.get(path.rsplit("/", 1)[-1], BOT)}}
        if method == "GET":
            raise AssertionError(f"unexpected GET {path}")
        self.writes.append((method, path, body))
        return None


def run(fake, *argv):
    """main() against a fake API: (exit code, stdout, the writes it made)."""
    c.api = fake
    sys.argv = ["close-superseded-pins.py", "--repo", REPO, *argv]
    out, code = io.StringIO(), 0
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(io.StringIO()):
        try:
            code = c.main()
        except SystemExit as exit_:
            code = exit_.code
    return code, out.getvalue(), fake.writes


def numbers(pulls, kind, version, keep=None):
    return sorted(p["number"] for p, _ in c.superseded(pulls, kind, version, BOT, keep))


def closes_earlier_cut_of_the_same_kind():
    pulls = [pr(1, STAGE.format("1.0.0-rc.45"), "chore/core-staging-1.0.0-rc.45")]
    return numbers(pulls, "cargo", "1.0.0-rc.46") == [1]


def closes_the_legacy_title_of_the_same_kind():
    pulls = [pr(1, LEGACY_MOBILE.format("1.0.0-rc.45"), "chore/core-mobile-1.0.0-rc.45")]
    return numbers(pulls, "mobile", "1.0.0-rc.46") == [1]


def closes_a_breaking_title():
    pulls = [pr(1, "chore(deps)!: pin the Calimero SDK to 0.12.0", "chore/core-0.12.0")]
    return numbers(pulls, "cargo", "1.0.0-rc.46") == [1]


def leaves_other_kinds():
    pulls = [
        pr(1, STAGE_NPM.format("1.0.0-rc.45"), "chore/core-staging-sdks-1.0.0-rc.45"),
        pr(2, STAGE_MOBILE.format("1.0.0-rc.45"), "chore/core-staging-mobile-1.0.0-rc.45"),
        pr(3, "chore(pins): promote core 1.0.0-rc.44: main takes the staged pins and lockfiles", "chore/core-1.0.0-rc.44"),
    ]
    return numbers(pulls, "cargo", "1.0.0-rc.46") == [] and numbers(pulls, "npm", "1.0.0-rc.46") == [1]


def a_cut_leaves_a_promotion_and_back():
    promo = pr(1, "chore(pins): promote core 1.0.0-rc.44: main takes the staged pins and lockfiles", "chore/core-1.0.0-rc.44")
    cut = pr(2, STAGE.format("1.0.0-rc.45"), "chore/core-staging-1.0.0-rc.45")
    return numbers([promo, cut], "cargo-promotion", "1.0.0") == [1] and numbers([promo, cut], "cargo", "1.0.0-rc.46") == [2]


def never_a_persons_pull_request():
    pulls = [
        pr(1, STAGE.format("1.0.0-rc.45"), "chore/core-staging-1.0.0-rc.45", user={"login": "someone", "type": "User"}),
        # A person whose login merely looks like the App's is still not the App.
        pr(2, STAGE.format("1.0.0-rc.45"), "x", user={"login": BOT, "type": "User"}),
        pr(3, STAGE.format("1.0.0-rc.45"), "y", user={"login": "dependabot[bot]", "type": "Bot"}),
    ]
    return numbers(pulls, "cargo", "1.0.0-rc.46") == []


def never_the_one_just_opened_nor_a_later_or_same_version():
    pulls = [
        pr(10, STAGE.format("1.0.0-rc.46"), "chore/core-staging-1.0.0-rc.46"),
        pr(11, STAGE.format("1.0.0-rc.47"), "chore/core-staging-1.0.0-rc.47"),
        pr(12, STAGE.format("1.0.0-rc.9"), "chore/core-staging-1.0.0-rc.9"),
    ]
    # rc.9 is before rc.46 numerically, not by string order; rc.47 is a later cut.
    return numbers(pulls, "cargo", "1.0.0-rc.46", keep=10) == [12]


def a_release_supersedes_its_candidates():
    return c.version_key("1.0.0") > c.version_key("1.0.0-rc.46") > c.version_key("1.0.0-rc.9") > c.version_key("0.12.0")


def a_title_with_more_after_it_is_not_matched():
    pulls = [pr(1, STAGE.format("1.0.0-rc.45") + " (manual)", "chore/core-staging-1.0.0-rc.45")]
    return numbers(pulls, "cargo", "1.0.0-rc.46") == []


def closes_comments_and_deletes_the_bots_branch():
    fake = FakeApi([pr(7, STAGE.format("1.0.0-rc.45"), "chore/core-staging-1.0.0-rc.45"), pr(8, STAGE.format("1.0.0-rc.46"), "chore/core-staging-1.0.0-rc.46")])
    code, _, writes = run(fake, "--kind", "cargo", "--version", "1.0.0-rc.46", "--keep", "8")
    return code == 0 and writes == [
        ("POST", f"/repos/{REPO}/issues/7/comments", {"body": "Superseded by #8: 1.0.0-rc.46."}),
        ("PATCH", f"/repos/{REPO}/pulls/7", {"state": "closed"}),
        ("DELETE", f"/repos/{REPO}/git/refs/heads/chore/core-staging-1.0.0-rc.45", None),
    ]


def keeps_a_branch_the_bot_did_not_make():
    fake = FakeApi(
        [
            # Someone pushed onto the bot's branch: their commit is at its head.
            pr(1, STAGE.format("1.0.0-rc.44"), "chore/core-staging-1.0.0-rc.44", sha="human"),
            # Not the name fleet-bump gives that kind's branch for that version.
            pr(2, STAGE.format("1.0.0-rc.45"), "fix/rc45-pins"),
            # A fork's branch is not this repository's to delete.
            pr(3, STAGE.format("1.0.0-rc.43"), "chore/core-staging-1.0.0-rc.43", repo="someone/apps"),
        ],
        commit_authors={"human": "someone"},
    )
    code, _, writes = run(fake, "--kind", "cargo", "--version", "1.0.0-rc.46", "--keep", "9")
    return code == 0 and [w[0] for w in writes].count("PATCH") == 3 and not any(w[0] == "DELETE" for w in writes)


def keeps_a_branch_another_open_pull_request_uses():
    fake = FakeApi(
        [
            pr(1, STAGE.format("1.0.0-rc.45"), "chore/core-staging-1.0.0-rc.45"),
            pr(2, "a person's follow-up", "chore/core-staging-1.0.0-rc.45", user={"login": "someone", "type": "User"}),
        ]
    )
    _, _, writes = run(fake, "--kind", "cargo", "--version", "1.0.0-rc.46", "--keep", "9")
    return ("PATCH", f"/repos/{REPO}/pulls/1", {"state": "closed"}) in writes and not any(w[0] == "DELETE" for w in writes)


def dry_run_writes_nothing():
    fake = FakeApi([pr(1, STAGE.format("1.0.0-rc.45"), "chore/core-staging-1.0.0-rc.45")])
    code, out, writes = run(fake, "--kind", "cargo", "--version", "1.0.0-rc.46", "--dry-run")
    return code == 0 and writes == [] and "would close #1" in out and "would delete branch chore/core-staging-1.0.0-rc.45" in out


def refuses_without_keep_unless_dry_run():
    code, _, writes = run(FakeApi([]), "--kind", "cargo", "--version", "1.0.0-rc.46")
    return code == 1 and writes == []


def refuses_a_bad_version():
    code, _, _ = run(FakeApi([]), "--kind", "cargo", "--version", "rc46", "--dry-run")
    return code == 1


def a_failed_close_is_reported_and_the_rest_still_run():
    class Flaky(FakeApi):
        def __call__(self, method, path, body=None):
            if method == "PATCH" and path.endswith("/pulls/1"):
                raise RuntimeError("HTTP 403")
            return super().__call__(method, path, body)

    fake = Flaky(
        [
            pr(1, STAGE.format("1.0.0-rc.44"), "chore/core-staging-1.0.0-rc.44"),
            pr(2, STAGE.format("1.0.0-rc.45"), "chore/core-staging-1.0.0-rc.45"),
        ]
    )
    code, _, writes = run(fake, "--kind", "cargo", "--version", "1.0.0-rc.46", "--keep", "9")
    return code == 1 and ("PATCH", f"/repos/{REPO}/pulls/2", {"state": "closed"}) in writes


def closes_an_earlier_upgrade_path_pin_and_only_that():
    up = "chore(release): upgrade path from {}"
    pulls = [
        pr(1, up.format("1.0.0-rc.46"), "chore/upgrade-from-1.0.0-rc.46", repo="calimero-network/core"),
        pr(2, up.format("1.0.0-rc.47"), "chore/upgrade-from-1.0.0-rc.47", repo="calimero-network/core"),
        # A person's pin pull request, as every one before the workflow was.
        pr(3, up.format("1.0.0-rc.41"), "chore/upgrade-path-from-rc41", user={"login": "someone", "type": "User"}),
        # A release cut is never an upgrade path pin.
        pr(4, "chore(release): cut 1.0.0", "release/cut"),
    ]
    script = (SCRIPT.parent / "release" / "upgrade-from-pin.py").read_text()
    written = re.search(r'^TITLE = "([^"]+)"', script, re.M).group(1).replace("{v}", "1.0.0-rc.1")
    return (
        numbers(pulls, "upgrade-from", "1.0.0-rc.47", keep=2) == [1]
        and numbers(pulls, "cargo", "1.0.0-rc.47") == []
        and c.title_version("upgrade-from", written) == "1.0.0-rc.1"
    )


def every_title_fleet_bump_writes_has_a_kind():
    """The titles in fleet-bump.yml, each matched by exactly one kind."""
    workflow = (SCRIPT.parent.parent / ".github" / "workflows" / "fleet-bump.yml").read_text()
    titles = [t.replace("$VERSION", "1.0.0-rc.1") for t in re.findall(r'title="(chore[^"]+)"', workflow)]
    return len(titles) >= 9 and all(sum(c.title_version(k, t) == "1.0.0-rc.1" for k in c.KINDS) == 1 for t in titles)


CASES = [
    closes_earlier_cut_of_the_same_kind,
    closes_the_legacy_title_of_the_same_kind,
    closes_a_breaking_title,
    leaves_other_kinds,
    a_cut_leaves_a_promotion_and_back,
    never_a_persons_pull_request,
    never_the_one_just_opened_nor_a_later_or_same_version,
    a_release_supersedes_its_candidates,
    a_title_with_more_after_it_is_not_matched,
    closes_comments_and_deletes_the_bots_branch,
    keeps_a_branch_the_bot_did_not_make,
    keeps_a_branch_another_open_pull_request_uses,
    dry_run_writes_nothing,
    refuses_without_keep_unless_dry_run,
    refuses_a_bad_version,
    a_failed_close_is_reported_and_the_rest_still_run,
    closes_an_earlier_upgrade_path_pin_and_only_that,
    every_title_fleet_bump_writes_has_a_kind,
]

if __name__ == "__main__":
    failed = [case.__name__ for case in CASES if not case()]
    for name in failed:
        print(f"FAIL {name}")
    print(f"{len(CASES) - len(failed)}/{len(CASES)} passed")
    sys.exit(1 if failed else 0)
