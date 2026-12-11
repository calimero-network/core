#!/usr/bin/env python3
"""Tests for scripts/release-cut.py: naming a cut, checking what it breaks, and stamping it.

    python3 scripts/tests/release-cut-test.py
"""

import copy
import importlib.util
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("release_cut", ROOT / "scripts" / "release-cut.py")
rc = importlib.util.module_from_spec(spec)
spec.loader.exec_module(rc)
compat_spec = importlib.util.spec_from_file_location("compat", ROOT / "scripts" / "release" / "compat.py")
compat = importlib.util.module_from_spec(compat_spec)
compat_spec.loader.exec_module(compat)

TAGS = ["v0.2.2", "merod-0.3.1", "prerelease-1254", "0.11.0-rc.90", "1.0.0-rc.43", "1.0.0-rc.44", "1.0.0-rc.9"]
MASTER = "refs/heads/master"


class Plan(unittest.TestCase):
    def test_a_push_that_is_not_a_cut_names_nothing(self):
        for subject in ["fix(node): something (#1)", "chore(release): upgrade path from 1.0.0-rc.44 (#2)", ""]:
            self.assertEqual(rc.plan("1.0.0", MASTER, subject, TAGS, [])["cut"], "false", subject)

    def test_the_next_number_follows_the_highest_tag_of_any_release(self):
        out = rc.plan("1.0.0", MASTER, "chore(release): cut 1.0.0 (#6100)", TAGS, [])
        self.assertEqual(out, {"cut": "true", "name": "1.0.0-rc.45", "reused": "false"})
        # The counter is shared: a 1.0.1 cut takes rc.45 as well.
        out = rc.plan("1.0.1", MASTER, "chore(release): cut 1.0.1 (#6101)", TAGS, [])
        self.assertEqual(out["name"], "1.0.1-rc.45")

    def test_the_commits_old_suffix_and_the_titles_number_are_ignored(self):
        out = rc.plan("1.0.0-rc.44", MASTER, "chore(release): cut 1.0.0-rc.44 (#6100)", TAGS + ["1.0.0-rc.46"], [])
        self.assertEqual(out["name"], "1.0.0-rc.47")

    def test_a_re_run_reuses_the_name_its_commit_carries(self):
        out = rc.plan("1.0.0", MASTER, "chore(release): cut 1.0.0 (#6100)", TAGS + ["1.0.0-rc.45"], ["1.0.0-rc.45"])
        self.assertEqual(out, {"cut": "true", "name": "1.0.0-rc.45", "reused": "true"})

    def test_a_first_cut_is_rc_1(self):
        self.assertEqual(rc.plan("2.0.0", MASTER, "chore(release): cut 2.0.0", [], [])["name"], "2.0.0-rc.1")

    def test_the_0x_lines_counters_do_not_count(self):
        # 0.11.0 reached rc.90 before 1.0.0 began again at rc.1.
        self.assertEqual(rc.next_counter(["0.11.0-rc.90", "1.0.0-rc.44"]), 45)
        self.assertEqual(rc.next_counter(["0.11.0-rc.90"]), 1)
        # A 2.0.0 cut continues 1.x's counter.
        self.assertEqual(rc.next_counter(["1.0.0-rc.44", "1.1.0-rc.50", "2.0.0-rc.51"]), 52)

    def test_refuses_a_title_for_another_release(self):
        with self.assertRaisesRegex(rc.CutError, "title cuts 1.1.0"):
            rc.plan("1.0.0", MASTER, "chore(release): cut 1.1.0 (#1)", TAGS, [])

    def test_refuses_any_branch_but_master(self):
        for ref in ["refs/heads/feature", "refs/heads/release/1.0"]:
            with self.assertRaisesRegex(rc.CutError, "not master", msg=ref):
                rc.plan("1.0.0", ref, "chore(release): cut 1.0.0", TAGS, [])


class Promotion(unittest.TestCase):
    def test_promotes_the_candidate_its_tag_names(self):
        out = rc.promotion("refs/tags/1.0.0-rc.45", TAGS + ["1.0.0-rc.45"], ["1.0.0-rc.45"])
        self.assertEqual(
            out, {"candidate": "1.0.0-rc.45", "final": "1.0.0", "latest": "true", "npm_tag": "latest"}
        )

    def test_a_hotfix_of_an_older_line_does_not_take_latest(self):
        tags = ["1.0.0", "1.1.0", "1.0.1-rc.60"]
        out = rc.promotion("refs/tags/1.0.1-rc.60", tags, ["1.0.1-rc.60"])
        self.assertEqual((out["final"], out["latest"]), ("1.0.1", "false"))
        # Its JavaScript SDKs take a line tag, never `latest` (and never `1.0`, a semver range).
        self.assertEqual(out["npm_tag"], "latest-1.0")
        # Re-running the promotion of the newest final keeps it latest; 0.x finals do not count.
        out = rc.promotion("refs/tags/1.1.0-rc.58", tags + ["0.9.9"], ["1.1.0-rc.58", "1.1.0"])
        self.assertEqual(out["latest"], "true")

    def test_runs_only_from_a_candidate_tag_on_its_commit(self):
        for ref in ["refs/heads/master", "refs/tags/1.0.0", "refs/tags/v1.0.0-rc.45", "refs/heads/release/1.0"]:
            with self.assertRaisesRegex(rc.CutError, "candidate tag like", msg=ref):
                rc.promotion(ref, TAGS, [])
        with self.assertRaisesRegex(rc.CutError, "does not carry"):
            rc.promotion("refs/tags/1.0.0-rc.44", TAGS, ["1.0.0-rc.43"])


# compat.yaml as it stood for the 1.0.0-rc.46 cut (core#6055): a hard cutover since rc.46.
RC46 = {
    "schema": 1,
    "version": "1.0.0",
    "baseline": None,
    "support_window_days": 90,
    "upgrade_from": [],
    "downgrade_to": None,
    "breaks": [
        {"since": "1.0.0-rc.42", "kind": "hard-cutover", "ref": "core#5896", "why": "formats restart at 1"},
        {"since": "1.0.0-rc.46", "kind": "hard-cutover", "ref": "core#6008 core#6009", "why": "receipt v2"},
    ],
}
BEFORE_RC46 = ["0.11.0-rc.90", "1.0.0-rc.44", "1.0.0-rc.45"]
ACK = "Cuts 1.0.0.\n\n- **Flag day accepted:** receipt v2 (core#6008)\n- **Data:** none carried\n"


def compat_data(**over):
    d = copy.deepcopy(RC46)
    d.update(over)
    return d


class CheckCompat(unittest.TestCase):
    def run_check(self, data, tags=BEFORE_RC46, body=""):
        return rc.cut_compat(data, "1.0.0", tags, body, compat)

    def test_a_new_cutover_without_an_acknowledgement_fails(self):
        report, problems = self.run_check(compat_data())
        text = "\n".join(report)
        self.assertIn("named 1.0.0-rc.46; the previous published release is 1.0.0-rc.45", text)
        self.assertIn("since 1.0.0-rc.46 core#6008 core#6009: receipt v2", text)
        self.assertNotIn("core#5896", text)  # an older cutover is not this cut's
        self.assertIn("FLAG DAY", text)
        self.assertEqual(len(problems), 1)
        self.assertIn("Flag day accepted:", problems[0])

    def test_a_new_cutover_with_an_acknowledgement_and_its_data_passes(self):
        report, problems = self.run_check(compat_data(), body=ACK)
        self.assertEqual(problems, [])
        self.assertIn("Data: none carried", report)
        # A named migration passes as well.
        _, problems = self.run_check(compat_data(), body="Flag day accepted: x\nData: store format 5 (core#7000)\n")
        self.assertEqual(problems, [])

    def test_an_acknowledgement_needs_a_data_line(self):
        _, problems = self.run_check(compat_data(), body="Flag day accepted: receipt v2\n")
        self.assertEqual(len(problems), 1)
        self.assertIn("needs a `Data:` line", problems[0])

    def test_an_acknowledgement_in_a_comment_or_code_does_not_count(self):
        hidden = "<!-- Flag day accepted: x\nData: none carried -->\n```\nFlag day accepted: x\n```\n"
        _, problems = self.run_check(compat_data(), body=hidden)
        self.assertIn("Flag day accepted:", problems[0])

    def test_no_new_cutover_and_the_previous_release_in_range_passes(self):
        data = compat_data(upgrade_from=["1.0.0-rc.46"])
        report, problems = self.run_check(data, tags=BEFORE_RC46 + ["1.0.0-rc.46"])
        self.assertEqual(problems, [])
        self.assertIn("named 1.0.0-rc.47", report[0])
        self.assertIn("Hard cutovers this cut introduces: none", report[1])
        self.assertFalse(any("FLAG DAY" in line for line in report))

    def test_the_previous_release_left_out_of_upgrade_from_is_a_flag_day_too(self):
        # No new break, but mdma offers only the jumps upgrade_from lists.
        _, problems = self.run_check(compat_data(), tags=BEFORE_RC46 + ["1.0.0-rc.46"])
        self.assertEqual(len(problems), 1)
        self.assertIn("flag day for clusters on 1.0.0-rc.46", problems[0])

    def test_after_a_baseline_a_flag_day_must_carry_its_data(self):
        data = compat_data(version="2.0.0", baseline="1.0.0")
        data["breaks"].append({"since": "2.0.0-rc.61", "kind": "hard-cutover", "ref": "core#7000", "why": "x"})
        tags = ["1.0.0-rc.50", "1.0.0", "2.0.0-rc.60"]
        report, problems = rc.cut_compat(data, "2.0.0", tags, ACK, compat)
        self.assertIn("previous published release is 2.0.0-rc.60", report[0])
        self.assertEqual(len(problems), 1)
        self.assertIn("names the baseline 1.0.0", problems[0])
        _, problems = rc.cut_compat(data, "2.0.0", tags, "Flag day accepted: x\nData: store format 5\n", compat)
        self.assertEqual(problems, [])

    def test_the_previous_release_may_be_a_final(self):
        data = compat_data(version="1.0.1", upgrade_from=["1.0.0"])
        report, problems = rc.cut_compat(data, "1.0.1", ["1.0.0-rc.50", "1.0.0"], "", compat)
        self.assertIn("named 1.0.1-rc.51; the previous published release is 1.0.0", report[0])
        self.assertEqual(problems, [])

    def test_a_cutover_declared_after_the_cut_fails(self):
        data = compat_data()
        data["breaks"][-1]["since"] = "1.0.0-rc.47"
        _, problems = self.run_check(data, body=ACK)
        self.assertTrue(any("set its `since` to 1.0.0-rc.46" in p for p in problems), problems)

    def test_a_title_that_is_not_a_cut_passes_and_a_malformed_cut_fails(self):
        report, problems = rc.check_compat("fix(node): something", [], "")
        self.assertEqual(problems, [])
        self.assertIn("Not a release cut", report[0])
        with self.assertRaisesRegex(rc.CutError, "names no release"):
            rc.check_compat("chore(release): cut the next one", [], "")
        with self.assertRaisesRegex(rc.CutError, "title cuts 9.9.9"):
            rc.check_compat("chore(release): cut 9.9.9", [], "")


class Stamp(unittest.TestCase):
    CARGO = (
        '[workspace]\nmembers = ["a"]\n\n[workspace.package]\nversion = "0.0.0"\n\n'
        '[workspace.metadata.workspaces]\n# Shared version.\nversion = "1.0.0-rc.44"  # kept\nexclude = []\n\n'
        '[workspace.dependencies]\nfoo = { version = "1" }\n'
    )

    def test_writes_only_the_release_version(self):
        out = rc.stamp_cargo(self.CARGO, "1.0.0-rc.45")
        self.assertIn('version = "1.0.0-rc.45"  # kept\n', out)
        self.assertIn('[workspace.package]\nversion = "0.0.0"', out)
        self.assertIn('foo = { version = "1" }', out)
        self.assertEqual(out.replace("1.0.0-rc.45", "1.0.0-rc.44"), self.CARGO)

    def test_reads_the_release_version(self):
        self.assertEqual(rc.workspace_version(self.CARGO), "1.0.0-rc.44")
        # This repository's own manifest names a release.
        rc.release_of(rc.workspace_version((ROOT / "Cargo.toml").read_text()))

    def test_refuses_a_manifest_without_the_section(self):
        with self.assertRaises(rc.CutError):
            rc.stamp_cargo('[workspace.package]\nversion = "0.0.0"\n', "1.0.0-rc.45")


if __name__ == "__main__":
    unittest.main()
