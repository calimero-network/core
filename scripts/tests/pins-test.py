#!/usr/bin/env python3
"""Tests for scripts/release/pins.py: the platform pins and the pin job.

    python3 scripts/tests/pins-test.py
"""

import importlib.util
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("pins", ROOT / "scripts" / "release" / "pins.py")
pins = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pins)


class Files(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.staging = self.dir / "staging.yaml"
        self.production = self.dir / "production.yaml"
        shutil.copy(pins.STAGING, self.staging)
        shutil.copy(pins.PRODUCTION, self.production)

    def tearDown(self):
        shutil.rmtree(self.dir)

    def test_the_repository_files_are_valid(self):
        self.assertEqual(pins.main(["check"]), 0)

    def test_stage_writes_the_candidate_set_and_keeps_comments(self):
        before = self.staging.read_text()
        self.assertEqual(pins.stage("2.3.171", "1.0.0-rc.46", "refs/heads/master", self.staging), 0)
        after = self.staging.read_text()
        self.assertEqual(
            pins.load("staging", self.staging)["platform"],
            {"core": "1.0.0-rc.46", "build": "rc.46", "mero_tee": "2.3.171"},
        )
        self.assertEqual([x for x in before.splitlines() if x.startswith("#")], [x for x in after.splitlines() if x.startswith("#")])
        self.assertEqual(pins.stage("2.3.171", "1.0.0+rc.46", "refs/heads/master", self.staging), 2)

    def test_a_frozen_staging_takes_only_its_branch(self):
        self.staging.write_text(pins.rewrite(self.staging.read_text(), top={"frozen": "release/1.0"}))
        self.assertEqual(pins.stage("2.3.171", "1.0.0-rc.46", "refs/heads/master", self.staging), 3)
        self.assertEqual(pins.stage("2.3.171", "1.0.0-rc.46", "refs/heads/release/1.0", self.staging), 0)

    def test_promote_copies_staging_with_the_clean_version(self):
        self.assertEqual(pins.promote("2.3.170", self.staging, self.production), 0)
        self.assertEqual(
            pins.load("production", self.production)["platform"],
            {"core": "1.0.0", "build": "rc.45", "mero_tee": "2.3.170"},
        )
        self.assertEqual(pins.promote("2.3.170", self.staging, self.production), 2)

    def test_promote_refuses_what_staging_does_not_run(self):
        with self.assertRaises(pins.PinError):
            pins.promote("2.3.999", self.staging, self.production)

    def test_shapes_are_refused(self):
        bad = [
            ("staging", "frozen: master"),
            ("production", 'core: "1.0.0-rc.44x"'),
            ("production", 'build: "44"'),
        ]
        for env, line in bad:
            path = self.staging if env == "staging" else self.production
            key = line.split(":")[0]
            text = "\n".join(
                (("  " if key in pins.PLATFORM_KEYS else "") + line) if l.strip().startswith(f"{key}:") else l
                for l in path.read_text().splitlines()
            )
            with self.assertRaises(pins.PinError, msg=line):
                pins.validate(env, pins.parse(text))

    def test_a_candidate_core_must_match_its_build(self):
        with self.assertRaises(pins.PinError):
            pins.validate("production", dict(pins.load("production"), platform={"core": "1.0.0-rc.44", "build": "rc.45", "mero_tee": "2.3.1"}))


class Plan(unittest.TestCase):
    def test_production_pins_its_set_with_no_ring(self):
        p = pins.load("production")["platform"]
        self.assertEqual(pins.plan("production"), [{"version": p["mero_tee"], "ring": None, "core": p["core"], "build": p["build"]}])

    def test_staging_rings_follow_their_source(self):
        calls = {c["ring"]: c["version"] for c in pins.plan("staging")}
        self.assertEqual(calls["candidate"], pins.load("staging")["platform"]["mero_tee"])
        self.assertEqual(calls["production-line"], pins.load("production")["platform"]["mero_tee"])
        self.assertEqual(calls["services"], pins.load("production")["platform"]["mero_tee"])


class Gates(unittest.TestCase):
    NEW = {"core": "1.0.0", "build": "rc.45", "mero_tee": "2.3.170"}
    RAN = {"core": "1.0.0-rc.45", "build": "rc.45", "mero_tee": "2.3.170"}

    def test_soak_counts_the_longest_stretch_staging_ran_the_set(self):
        h = 3600
        runs = [{"platform": self.RAN, "start": 0, "end": 80 * h}]
        self.assertIsNone(pins.soak_problem(self.NEW, runs, 72, 100 * h))
        self.assertIn("soak", pins.soak_problem(self.NEW, [{"platform": self.RAN, "start": 0, "end": 10 * h}], 72, 100 * h))
        self.assertIsNone(pins.soak_problem(self.NEW, [{"platform": self.RAN, "start": 0, "end": None}], 72, 100 * h))

    def test_production_runs_only_what_staging_ran(self):
        other = dict(self.RAN, build="rc.44", core="1.0.0-rc.44")
        self.assertIn("never ran", pins.soak_problem(self.NEW, [{"platform": other, "start": 0, "end": None}], 0, 1))

    def test_hotfixes_soak_24_hours_and_sev1_needs_its_number(self):
        self.assertEqual(pins.soak_hours(self.NEW, []), 72)
        self.assertEqual(pins.soak_hours(dict(self.NEW, core="1.0.1"), []), 24)
        with self.assertRaises(pins.PinError):
            pins.soak_hours(self.NEW, [pins.SEV1_LABEL])

    def test_approvers_are_the_latest_approvals_of_others(self):
        reviews = [
            {"user": {"login": "a"}, "state": "APPROVED"},
            {"user": {"login": "b"}, "state": "APPROVED"},
            {"user": {"login": "b"}, "state": "CHANGES_REQUESTED"},
            {"user": {"login": "author"}, "state": "APPROVED"},
            {"user": {"login": "c"}, "state": "COMMENTED"},
        ]
        self.assertEqual(pins.approvers(reviews, "author"), {"a"})

    def test_staged_runs_read_master_history(self):
        repo = Path(tempfile.mkdtemp())
        try:
            git = lambda *a, at=None: subprocess.run(  # noqa: E731
                ["git", *a], cwd=repo, check=True, capture_output=True,
                env={"GIT_AUTHOR_DATE": f"@{at} +0000", "GIT_COMMITTER_DATE": f"@{at} +0000", "PATH": "/usr/bin:/bin",
                     "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@t", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@t"},
            )
            git("init", "-q", at=1)
            (repo / "releases").mkdir()
            text = pins.STAGING.read_text()
            for at, (n, rc) in ((1700000000, ("2.3.170", "45")), (1700001000, ("2.3.170", "45")), (1700004000, ("2.3.171", "46"))):
                text = pins.rewrite(text, platform={"core": f"1.0.0-rc.{rc}", "build": f"rc.{rc}", "mero_tee": n})
                (repo / "releases" / "staging.yaml").write_text(text + ("\n" if at == 1700001000 else ""))
                git("add", "-A", at=at)
                git("commit", "-q", "-m", str(at), at=at)
            runs = pins.staged_runs("HEAD", cwd=repo)
            self.assertEqual([(r["platform"]["mero_tee"], r["start"], r["end"]) for r in runs], [("2.3.170", 1700000000, 1700004000), ("2.3.171", 1700004000, None)])
        finally:
            shutil.rmtree(repo)


if __name__ == "__main__":
    unittest.main()
