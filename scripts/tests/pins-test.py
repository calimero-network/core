#!/usr/bin/env python3
"""Tests for scripts/release/pins.py: the platform pins and the pin job.

    python3 scripts/tests/pins-test.py
"""

import datetime
import importlib.util
import io
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

ROOT = Path(__file__).resolve().parent.parent.parent
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("pins", ROOT / "scripts" / "release" / "pins.py")
pins = importlib.util.module_from_spec(spec)
spec.loader.exec_module(pins)

# The tests' own copies of the two files, so a change to the live releases/*.yaml (a staged
# candidate, a promotion) does not change what the tests see. Same shape as the live files.
STAGING_FIXTURE = """\
# What staging runs (test fixture).
#
# Edited by scripts/release/pins.py; keep this shape (two-space indent, quoted values).
environment: staging
manager: https://manager.staging.example
frozen: null
platform:
  core: "1.0.0-rc.46"
  build: "rc.46"
  mero_tee: "2.3.173"
rings:
  candidate: platform
  production-line: production
  services: production
"""
PRODUCTION_FIXTURE = """\
# What production runs (test fixture).
#
# Edited by scripts/release/pins.py; keep this shape (two-space indent, quoted values).
environment: production
manager: https://manager.production.example
platform:
  # The core release tag production runs.
  core: "1.0.0-rc.44"
  # Its build counter.
  build: "rc.44"
  # The mero-tee release.
  mero_tee: "2.3.169"
"""


class Fixture(unittest.TestCase):
    """Each test gets fresh fixture files in a temp dir; pins.FILES points at them, so the
    default-path calls (load, plan) read the fixture too."""

    def setUp(self):
        self.dir = Path(tempfile.mkdtemp())
        self.staging = self.dir / "staging.yaml"
        self.production = self.dir / "production.yaml"
        self.staging.write_text(STAGING_FIXTURE)
        self.production.write_text(PRODUCTION_FIXTURE)
        files = mock.patch.dict(pins.FILES, {"staging": self.staging, "production": self.production})
        files.start()
        self.addCleanup(files.stop)

    def tearDown(self):
        shutil.rmtree(self.dir)


class Repository(unittest.TestCase):
    def test_the_repository_files_are_valid(self):
        self.assertEqual(pins.main(["check"]), 0)


class Files(Fixture):

    def test_stage_writes_the_candidate_set_and_keeps_comments(self):
        before = self.staging.read_text()
        self.assertEqual(pins.stage("2.3.174", "1.0.0-rc.47", "refs/heads/master", self.staging), 0)
        after = self.staging.read_text()
        self.assertEqual(
            pins.load("staging", self.staging)["platform"],
            {"core": "1.0.0-rc.47", "build": "rc.47", "mero_tee": "2.3.174"},
        )
        self.assertEqual([x for x in before.splitlines() if x.startswith("#")], [x for x in after.splitlines() if x.startswith("#")])
        self.assertEqual(pins.stage("2.3.174", "1.0.0+rc.47", "refs/heads/master", self.staging), 2)

    def test_a_frozen_staging_takes_only_its_branch(self):
        self.staging.write_text(pins.rewrite(self.staging.read_text(), top={"frozen": "release/1.0"}))
        self.assertEqual(pins.stage("2.3.174", "1.0.0-rc.47", "refs/heads/master", self.staging), 3)
        self.assertEqual(pins.stage("2.3.174", "1.0.0-rc.47", "refs/heads/release/1.0", self.staging), 0)

    def test_promote_copies_staging_with_the_clean_version(self):
        self.assertEqual(pins.promote("2.3.173", self.staging, self.production), 0)
        self.assertEqual(
            pins.load("production", self.production)["platform"],
            {"core": "1.0.0", "build": "rc.46", "mero_tee": "2.3.173"},
        )
        self.assertEqual(pins.promote("2.3.173", self.staging, self.production), 2)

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


class Plan(Fixture):
    def test_production_pins_its_set_with_no_ring(self):
        self.assertEqual(pins.plan("production"), [{"version": "2.3.169", "ring": None, "core": "1.0.0-rc.44", "build": "rc.44"}])

    def test_staging_rings_follow_their_source(self):
        calls = {c["ring"]: c["version"] for c in pins.plan("staging")}
        self.assertEqual(calls, {"candidate": "2.3.173", "production-line": "2.3.169", "services": "2.3.169"})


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
            text = STAGING_FIXTURE
            for at, (n, rc) in ((1700000000, ("2.3.170", "45")), (1700001000, ("2.3.170", "45")), (1700004000, ("2.3.171", "46"))):
                text = pins.rewrite(text, platform={"core": f"1.0.0-rc.{rc}", "build": f"rc.{rc}", "mero_tee": n})
                (repo / "releases" / "staging.yaml").write_text(text + ("\n" if at == 1700001000 else ""))
                git("add", "-A", at=at)
                git("commit", "-q", "-m", str(at), at=at)
            runs = pins.staged_runs("HEAD", cwd=repo)
            self.assertEqual([(r["platform"]["mero_tee"], r["start"], r["end"]) for r in runs], [("2.3.170", 1700000000, 1700004000), ("2.3.171", 1700004000, None)])
        finally:
            shutil.rmtree(repo)


class PrereleaseException(unittest.TestCase):
    SET = {"core": "1.0.0-rc.47", "build": "rc.47", "mero_tee": "2.3.174"}
    BEFORE = datetime.date(2027, 1, 15)
    AFTER = datetime.date(2027, 1, 16)

    def problems(self, platform, today, releases=None, check_core=True):
        """release_problems with GitHub answering: every release a non-draft pre-release
        (or `releases[tag]`), every tag on commit `abc`."""
        releases = releases or {}

        def github(path):
            if "/releases/tags/" in path:
                tag = path.rsplit("/", 1)[1]
                return releases.get(tag, {"prerelease": True, "draft": False})
            return {"sha": "abc"}

        with mock.patch.object(pins, "github", github), mock.patch("sys.stdout", io.StringIO()):
            return pins.release_problems(platform, "core", "tee", check_core=check_core, today=today)

    def test_admits_exactly_its_set_until_expiry(self):
        self.assertEqual(self.problems(self.SET, self.BEFORE), [])
        self.assertEqual(self.problems(self.SET, datetime.date(2026, 12, 22)), [])
        self.assertIsNotNone(pins.prerelease_exception(self.SET, self.BEFORE))

    def test_refuses_any_other_prerelease(self):
        for other in (
            dict(self.SET, mero_tee="2.3.175"),
            dict(self.SET, mero_tee="2.3.173"),
            {"core": "1.0.0-rc.48", "build": "rc.48", "mero_tee": "2.3.174"},
            {"core": "1.0.0-rc.46", "build": "rc.46", "mero_tee": "2.3.173"},
        ):
            self.assertIsNone(pins.prerelease_exception(other, self.BEFORE), other)
            self.assertTrue(self.problems(other, self.BEFORE), other)

    def test_stops_applying_after_expiry(self):
        self.assertIsNone(pins.prerelease_exception(self.SET, self.AFTER))
        problems = self.problems(self.SET, self.AFTER)
        self.assertTrue(any("candidate tag" in p for p in problems), problems)
        self.assertTrue(any("mero-tee-v2.3.174" in p for p in problems), problems)
        # The pin job's path (core skipped as before): the mero-tee pre-releases still refuse it.
        self.assertEqual(len(self.problems(self.SET, self.AFTER, check_core=False)), 2)

    def test_keeps_the_other_checks(self):
        missing = self.problems(self.SET, self.BEFORE, releases={"mero-kms-v2.3.174": None})
        self.assertTrue(any("mero-kms-v2.3.174" in p for p in missing), missing)
        draft = self.problems(self.SET, self.BEFORE, releases={"1.0.0-rc.47": {"prerelease": True, "draft": True}})
        self.assertTrue(any("core 1.0.0-rc.47" in p for p in draft), draft)

    def test_exception_entries_are_well_formed(self):
        for exc in pins.PRERELEASE_EXCEPTIONS:
            pins.validate("production", {"environment": "production", "manager": "https://m", "platform": exc["platform"]})
            self.assertTrue(exc["reason"])
            datetime.date.fromisoformat(exc["expires"])
            for check, why in (exc.get("waives") or {}).items():
                self.assertIn(check, pins.WAIVABLE)
                self.assertTrue(why)

    # check-pr's gates, as staging's history and the PR would give them: no staging history,
    # no BACKUP_STATUS_URL, a flag day.
    def gates(self, platform, today, approved=("a", "b"), drift_ok=True):
        with mock.patch.dict("os.environ", {"BACKUP_STATUS_URL": ""}), mock.patch("sys.stdout", io.StringIO()):
            return pins.promotion_problems(
                platform,
                soak=lambda: pins.soak_problem(platform, [], 72, 1),
                releases=[],
                drift_ok=drift_ok,
                cut=[{"since": "1.0.0-rc.47", "ref": "core#6078"}],
                approved=lambda: set(approved),
                backup=pins.backup_problem,
                today=today,
            )

    def test_waives_soak_and_backup_for_its_set_only(self):
        self.assertEqual(self.gates(self.SET, self.BEFORE), [])
        other = {"core": "1.0.0-rc.48", "build": "rc.48", "mero_tee": "2.3.175"}
        problems = self.gates(other, self.BEFORE)
        self.assertTrue(any("never ran" in p for p in problems), problems)
        self.assertTrue(any("backup" in p for p in problems), problems)

    def test_keeps_approvers_and_drift_for_its_set(self):
        problems = self.gates(self.SET, self.BEFORE, approved=("a",))
        self.assertEqual(len(problems), 1)
        self.assertIn("two approvers", problems[0])
        problems = self.gates(self.SET, self.BEFORE, drift_ok=False)
        self.assertEqual(len(problems), 1)
        self.assertIn("drift", problems[0])

    def test_waivers_stop_after_expiry(self):
        problems = self.gates(self.SET, self.AFTER)
        self.assertTrue(any("never ran" in p for p in problems), problems)
        self.assertTrue(any("backup" in p for p in problems), problems)


if __name__ == "__main__":
    unittest.main()
