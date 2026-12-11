#!/usr/bin/env python3
"""Tests for scripts/release/compat.py: reading compat.yaml.

    python3 scripts/tests/compat-test.py
"""

import copy
import importlib.util
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("compat", ROOT / "scripts" / "release" / "compat.py")
compat = importlib.util.module_from_spec(spec)
spec.loader.exec_module(compat)

BASE = {
    "schema": 1,
    "version": "1.0.0",
    "baseline": None,
    "support_window_days": 90,
    "upgrade_from": ["1.0.0-rc.44"],
    "downgrade_to": None,
    "breaks": [
        {"since": "1.0.0-rc.40", "kind": "hard-cutover", "ref": "core#1", "why": "x"},
        {"since": "1.0.0-rc.42", "kind": "client-visible", "ref": "", "why": "y"},
    ],
}


def data(**over):
    d = copy.deepcopy(BASE)
    d.update(over)
    return d


class Order(unittest.TestCase):
    def test_clean_version_then_build_counter(self):
        self.assertEqual(compat.key("1.0.0-rc.41"), compat.key("1.0.0+rc.41"))
        self.assertLess(compat.key("1.0.0-rc.9"), compat.key("1.0.0-rc.41"))
        self.assertLess(compat.key("1.0.0-rc.99"), compat.key("1.0.0"))
        self.assertLess(compat.key("1.0.0"), compat.key("1.0.1-rc.1"))

    def test_a_version_that_does_not_parse_is_refused(self):
        with self.assertRaises(compat.CompatError):
            compat.key("1.0")


class Check(unittest.TestCase):
    def test_the_tree_agrees(self):
        self.assertEqual(compat.check(data(), "1.0.0-rc.44", "1.0.0-rc.45"), [])

    def test_the_version_is_the_workspaces(self):
        self.assertTrue(compat.check(data(), "1.0.0-rc.44", "1.1.0-rc.45"))

    def test_upgrade_from_must_be_in_the_range(self):
        self.assertTrue(compat.check(data(), "1.0.0-rc.43", "1.0.0"))

    def test_a_cutover_empties_the_range_and_ends_the_breaks(self):
        self.assertTrue(compat.check(data(), "hard-cutover: 1 why", "1.0.0"))
        ok = data(upgrade_from=[], breaks=[BASE["breaks"][1], dict(BASE["breaks"][0], since="1.0.0-rc.43")])
        self.assertEqual(compat.check(ok, "hard-cutover: 1 why", "1.0.0"), [])

    def test_no_build_older_than_a_hard_cutover_is_in_the_range(self):
        d = data(upgrade_from=["1.0.0-rc.39", "1.0.0-rc.44"])
        problems = compat.check(d, "1.0.0-rc.44", "1.0.0-rc.45")
        self.assertEqual(len(problems), 1)
        self.assertIn("upgrade_from lists 1.0.0-rc.39, but the hard cutover since 1.0.0-rc.40", problems[0])
        # The build that carries the cutover rolls onto what follows it.
        self.assertEqual(compat.check(data(upgrade_from=["1.0.0-rc.40"]), "1.0.0-rc.40", "1.0.0-rc.45"), [])

    def test_a_break_after_the_baseline_moves_the_major_once(self):
        after = data(baseline="1.0.0", version="1.1.0", upgrade_from=["1.0.0"], breaks=[
            {"since": "1.1.0-rc.50", "kind": "client-visible", "ref": "", "why": "z"}])
        self.assertEqual(compat.part(after), "major")
        self.assertTrue(compat.check(after, "1.0.0", "1.1.0"))
        self.assertEqual(compat.check(dict(after, version="2.0.0"), "1.0.0", "2.0.0"), [])
        self.assertTrue(compat.check(dict(after, version="3.0.0"), "1.0.0", "3.0.0"))

    def test_no_break_no_major(self):
        quiet = data(baseline="1.0.0", version="2.0.0", upgrade_from=["1.0.0"])
        self.assertEqual(compat.part(quiet), "minor or patch")
        self.assertTrue(compat.check(quiet, "1.0.0", "2.0.0"))
        self.assertEqual(compat.check(dict(quiet, version="1.1.0"), "1.0.0", "1.1.0"), [])

    def test_a_deprecation_does_not_move_the_major(self):
        dep = data(baseline="1.0.0", version="1.1.0", upgrade_from=["1.0.0"], breaks=[
            {"since": "1.1.0-rc.50", "kind": "deprecation", "ref": "", "why": "w"}])
        self.assertEqual(compat.check(dep, "1.0.0", "1.1.0"), [])


class Crossed(unittest.TestCase):
    def test_only_hard_cutovers_inside_the_move_count(self):
        d = data()
        self.assertEqual([b["since"] for b in compat.crossed(d, "1.0.0-rc.39", "1.0.0")], ["1.0.0-rc.40"])
        self.assertEqual(compat.crossed(d, "1.0.0-rc.40", "1.0.0"), [])
        self.assertEqual(len(compat.crossed(d, "1.0.0-rc.39", "1.0.0", compat.KINDS)), 2)


class Load(unittest.TestCase):
    def write(self, text):
        f = tempfile.NamedTemporaryFile("w", suffix=".yaml", delete=False)
        f.write(text)
        f.close()
        return Path(f.name)

    def test_the_repository_file_loads_and_checks(self):
        self.assertEqual(compat.main(["check"]), 0)

    def test_an_unknown_key_or_kind_is_refused(self):
        import yaml

        for bad in (dict(BASE, extra=1), dict(BASE, breaks=[dict(BASE["breaks"][0], kind="oops")])):
            with self.assertRaises(compat.CompatError):
                compat.load(self.write(yaml.safe_dump(bad)))

    def test_breaks_are_oldest_first(self):
        import yaml

        bad = dict(BASE, breaks=list(reversed(BASE["breaks"])))
        with self.assertRaises(compat.CompatError):
            compat.load(self.write(yaml.safe_dump(bad)))

    def test_cutovers_exit_4_on_a_flag_day(self):
        import yaml

        path = str(self.write(yaml.safe_dump(BASE)))
        self.assertEqual(compat.main(["--compat", path, "cutovers", "1.0.0-rc.39", "1.0.0"]), 4)
        self.assertEqual(compat.main(["--compat", path, "cutovers", "1.0.0-rc.40", "1.0.0"]), 0)


if __name__ == "__main__":
    unittest.main()
