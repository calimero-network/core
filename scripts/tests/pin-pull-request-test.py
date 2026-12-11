#!/usr/bin/env python3
"""Tests for pin-pull-request.py: refresh only an open pull request, else open one.

The failure it exists for: a pin branch whose pull request had been closed was pushed
again, the closed one was "refreshed", and the run went green with no open pull request
(fleet-bump, apps #1151-#1153 for 1.0.0-rc.46). Each rule is a case, and so is each
workflow that pushes a pin branch going through it.

    python3 scripts/tests/pin-pull-request-test.py
"""

import contextlib
import importlib.util
import io
import re
import sys
import tempfile
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "pin-pull-request.py"
WORKFLOWS = SCRIPT.parent.parent / ".github" / "workflows"
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("pin_pull_request", SCRIPT)
p = importlib.util.module_from_spec(spec)
spec.loader.exec_module(p)

REPO = "calimero-network/apps"
BRANCH = "chore/core-staging-1.0.0-rc.46"


def pr(number, state, branch=BRANCH, repo=REPO, merged=False):
    return {
        "number": number,
        "state": state,
        "merged_at": "2026-12-10T00:00:00Z" if merged else None,
        "head": {"ref": branch, "repo": {"full_name": repo}},
    }


class FakeApi:
    """Answers the pulls listing from `pulls`; records each path asked for."""

    def __init__(self, pulls):
        self.pulls, self.paths = pulls, []

    def __call__(self, method, path):
        if method != "GET" or "/pulls?" not in path:
            raise AssertionError(f"unexpected {method} {path}")
        self.paths.append(path)
        return self.pulls if "page=1" in path else []


def run(fake, *argv, github_output=None):
    """main() against a fake API: (exit code, stdout, stderr)."""
    p.api = fake
    sys.argv = ["pin-pull-request.py", *argv, "--repo", REPO, "--branch", BRANCH]
    if github_output:
        sys.argv += ["--github-output", github_output]
    out, err, code = io.StringIO(), io.StringIO(), 0
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        try:
            code = p.main()
        except SystemExit as exit_:
            code = exit_.code
    return code, out.getvalue(), err.getvalue()


def refreshes_the_open_one():
    return p.plan([pr(1151, "closed"), pr(1155, "open")]) == {
        "action": "refresh",
        "number": "1155",
        "replaces": "",
        "note": "",
    }


def opens_a_new_one_when_the_only_one_is_closed():
    """The rc.46 case: never `refresh` a closed pull request."""
    got = p.plan([pr(1151, "closed")])
    return got["action"] == "open" and got["number"] == "" and got["replaces"] == "1151" and got["note"].startswith(
        "Replaces #1151, closed "
    )


def opens_a_new_one_when_the_only_one_is_merged():
    got = p.plan([pr(1151, "closed", merged=True)])
    return got["action"] == "open" and got["replaces"] == "1151" and got["note"].startswith("Replaces #1151, merged ")


def names_the_latest_closed_one():
    return p.plan([pr(1100, "closed"), pr(1151, "closed"), pr(1120, "closed", merged=True)])["replaces"] == "1151"


def opens_without_a_note_on_a_new_branch():
    return p.plan([]) == {"action": "open", "number": "", "replaces": "", "note": ""}


def ignores_a_forks_and_another_branchs_pull_requests():
    fake = FakeApi(
        [
            pr(7, "open", repo="someone/apps"),
            pr(8, "open", branch="chore/core-staging-1.0.0-rc.45"),
            pr(1151, "closed"),
        ]
    )
    code, out, _ = run(fake, "plan")
    return code == 0 and "action=open\n" in out and "replaces=1151\n" in out


def asks_for_every_state_of_this_repositorys_branch():
    fake = FakeApi([])
    run(fake, "plan")
    path = fake.paths[0]
    return "state=all" in path and "head=calimero-network%3Achore%2Fcore-staging-1.0.0-rc.46" in path


def plan_writes_github_output():
    with tempfile.TemporaryDirectory() as directory:
        output = Path(directory) / "out"
        output.write_text("earlier=1\n")
        code, out, _ = run(FakeApi([pr(1151, "closed")]), "plan", github_output=str(output))
        written = output.read_text()
    return code == 0 and written.startswith("earlier=1\naction=open\n") and written.endswith("\n") and out in written


def require_open_prints_the_open_one():
    code, out, _ = run(FakeApi([pr(1151, "closed"), pr(1155, "open")]), "require-open")
    return code == 0 and out == "1155\n"


def require_open_fails_loudly_when_only_closed_ones_exist():
    code, out, err = run(FakeApi([pr(1151, "closed")]), "require-open")
    return code == 1 and out == "" and err.startswith("::error::") and "#1151 closed" in err


def require_open_names_a_merged_one_as_merged():
    code, _, err = run(FakeApi([pr(1151, "closed"), pr(1155, "closed", merged=True)]), "require-open")
    return code == 1 and "#1151 closed" in err and "#1155 merged" in err


def require_open_fails_loudly_with_none_at_all():
    code, _, err = run(FakeApi([]), "require-open")
    return code == 1 and "none at all" in err


def a_failed_listing_fails():
    def broken(method, path):
        raise RuntimeError("HTTP 502")

    code, _, err = run(broken, "plan")
    return code == 1 and "HTTP 502" in err


def every_pin_workflow_goes_through_it():
    """Neither workflow asks gh for "the" pull request of a branch: that may be a closed one."""
    ok = True
    for name in ("fleet-bump.yml", "upgrade-from-pin.yml"):
        text = (WORKFLOWS / name).read_text()
        ok &= "scripts/pin-pull-request.py" in text
        ok &= bool(re.search(r" plan --repo \"\$REPO\" --branch", text))
        ok &= bool(re.search(r" require-open --repo \"\$REPO\" --branch", text))
        ok &= not re.search(r'gh pr (view|edit) "\$(branch|BRANCH)"', text)
        ok &= "gh pr list" not in text
    return ok


CASES = [
    refreshes_the_open_one,
    opens_a_new_one_when_the_only_one_is_closed,
    opens_a_new_one_when_the_only_one_is_merged,
    names_the_latest_closed_one,
    opens_without_a_note_on_a_new_branch,
    ignores_a_forks_and_another_branchs_pull_requests,
    asks_for_every_state_of_this_repositorys_branch,
    plan_writes_github_output,
    require_open_prints_the_open_one,
    require_open_fails_loudly_when_only_closed_ones_exist,
    require_open_names_a_merged_one_as_merged,
    require_open_fails_loudly_with_none_at_all,
    a_failed_listing_fails,
    every_pin_workflow_goes_through_it,
]

if __name__ == "__main__":
    failed = [case.__name__ for case in CASES if not case()]
    for name in failed:
        print(f"FAIL {name}")
    print(f"{len(CASES) - len(failed)}/{len(CASES)} passed")
    sys.exit(1 if failed else 0)
