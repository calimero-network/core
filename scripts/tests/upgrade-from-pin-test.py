#!/usr/bin/env python3
"""Tests for scripts/release/upgrade-from-pin.py: the pin a published cut proposes.

Its pull request moves what every PR's `Upgrade path` job and the next cut's compatibility
check run from, and what mdma offers clusters, so each rule that keeps it from listing a
build that cannot roll in place, or from pinning a release that is not published, is a case.

    python3 scripts/tests/upgrade-from-pin-test.py
"""

import contextlib
import importlib.util
import io
import json
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent.parent
sys.dont_write_bytecode = True  # imports a sibling script; leave no __pycache__ in the tree
spec = importlib.util.spec_from_file_location("upgrade_from_pin", ROOT / "scripts" / "release" / "upgrade-from-pin.py")
pin = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = pin  # a dataclass looks its module up by name
spec.loader.exec_module(pin)
key = pin.compat.key

PIN_HEADER = "# The core release every cluster must be able to roll forward from.\n# Keep it at the latest.\n"
CUTOVER_PIN = PIN_HEADER + "hard-cutover: 6008, 6009 receipt v2\n"

COMPAT = """# What this release line promises.
schema: 1

# The X.Y.Z this line releases.
version: "1.0.0"
baseline: null
support_window_days: 90

# Every build a cluster may roll forward from.
{upgrade_from}

# N-1 for the downgrade test.
downgrade_to: null

breaks:
  - since: "1.0.0-rc.42"
    kind: hard-cutover
    ref: "core#5896"
    why: "Formats restart at 1."
  - since: "1.0.0-rc.46"
    kind: hard-cutover
    ref: "core#6008 core#6009"
    why: "Receipt v2."
"""


def compat_text(upgrade_from="upgrade_from: []"):
    return COMPAT.format(upgrade_from=upgrade_from)


def release(version, drop=(), draft=False, state="uploaded"):
    assets = [{"name": n, "state": state} for n in pin.REQUIRED_ASSETS if n not in drop]
    assets.append({"name": "meroctl_aarch64-apple-darwin.tar.gz", "state": "uploaded"})
    return {"tagName": version, "isDraft": draft, "assets": assets}


def plan(version, pin_text=CUTOVER_PIN, compat=None, workspace="1.0.0-rc.45", rel=None):
    return pin.plan(version, rel or release(version), pin_text, compat or compat_text(), workspace)


def listed(text):
    return pin._validated(text)["upgrade_from"]


class AfterACutover(unittest.TestCase):
    """Master pins `hard-cutover:` and lists nothing, as after core#6008/core#6009."""

    def test_the_next_cut_puts_a_version_back(self):
        p = plan("1.0.0-rc.47")
        self.assertEqual(p.action, "open")
        self.assertEqual(pin.pin_lines(p.pin_text)[1], "1.0.0-rc.47")
        self.assertEqual(listed(p.compat_text), ["1.0.0-rc.47"])
        self.assertEqual(p.dropped, [])

    def test_the_cut_that_carries_the_cutover_is_pinned(self):
        # since == the cut: it wrote its data in the new shape, so the next cut rolls from it.
        p = plan("1.0.0-rc.46")
        self.assertEqual(p.action, "open")
        self.assertEqual(listed(p.compat_text), ["1.0.0-rc.46"])

    def test_a_cut_older_than_a_declared_cutover_is_not_listed(self):
        # rc.45 published, then master declared the rc.46 cutover: rc.45 cannot roll onto it.
        p = plan("1.0.0-rc.45")
        self.assertEqual(p.action, "skip")
        self.assertIn("hard cutover newer than 1.0.0-rc.45", p.reason)
        self.assertIn("since 1.0.0-rc.46 core#6008 core#6009", p.reason)
        self.assertIn("flag day", p.reason)
        self.assertEqual((p.pin_text, p.compat_text), ("", ""))

    def test_comments_and_other_keys_are_kept(self):
        p = plan("1.0.0-rc.47")
        self.assertTrue(p.pin_text.startswith(PIN_HEADER))
        self.assertNotIn("hard-cutover", p.pin_text)
        expected = compat_text('upgrade_from:\n  - "1.0.0-rc.47"')
        self.assertEqual(p.compat_text, expected)


class FromAVersion(unittest.TestCase):
    def test_the_range_grows_with_the_new_cut(self):
        text = compat_text('upgrade_from:\n  - "1.0.0-rc.46"')
        p = plan("1.0.0-rc.47", PIN_HEADER + "1.0.0-rc.46\n", text)
        self.assertEqual(p.action, "open")
        self.assertEqual(listed(p.compat_text), ["1.0.0-rc.46", "1.0.0-rc.47"])
        self.assertEqual(pin.pin_lines(p.pin_text)[1], "1.0.0-rc.47")

    def test_a_build_behind_a_cutover_is_dropped(self):
        # Written before compat.py refused it: rc.44 behind the rc.46 cutover.
        text = compat_text('upgrade_from: ["1.0.0-rc.44"]')
        p = plan("1.0.0-rc.47", PIN_HEADER + "1.0.0-rc.44\n", text)
        self.assertEqual(p.action, "open")
        self.assertEqual(listed(p.compat_text), ["1.0.0-rc.47"])
        self.assertEqual(p.dropped, ["1.0.0-rc.44"])
        self.assertIn("Dropped from `upgrade_from`: `1.0.0-rc.44`", pin.body("1.0.0-rc.47", "1.0.0-rc.44", p))

    def test_already_pinned_writes_nothing(self):
        text = compat_text('upgrade_from:\n  - "1.0.0-rc.47"')
        p = plan("1.0.0-rc.47", PIN_HEADER + "1.0.0-rc.47\n", text)
        self.assertEqual(p.action, "skip")
        self.assertIn("already pins 1.0.0-rc.47", p.reason)

    def test_pinned_but_not_listed_is_repaired(self):
        # The pin names the cut but compat.yaml does not list it (check fails on master): list it.
        p = plan("1.0.0-rc.47", PIN_HEADER + "1.0.0-rc.47\n", compat_text())
        self.assertEqual(p.action, "open")
        self.assertEqual(listed(p.compat_text), ["1.0.0-rc.47"])

    def test_a_rerun_of_an_older_cut_leaves_a_later_pin(self):
        text = compat_text('upgrade_from:\n  - "1.0.0-rc.48"')
        p = plan("1.0.0-rc.47", PIN_HEADER + "1.0.0-rc.48\n", text)
        self.assertEqual(p.action, "skip")
        self.assertIn("already pins 1.0.0-rc.48, a later release", p.reason)


class Published(unittest.TestCase):
    def test_every_asset_the_upgrade_path_downloads(self):
        for name in ("merod_x86_64-unknown-linux-gnu.tar.gz", "kv-store-test-fixture.mpk", "SHA256SUMS"):
            with self.subTest(name=name), self.assertRaisesRegex(pin.PinError, f"no uploaded {name}"):
                plan("1.0.0-rc.47", rel=release("1.0.0-rc.47", drop=(name,)))

    def test_an_asset_still_uploading_does_not_count(self):
        with self.assertRaisesRegex(pin.PinError, "no uploaded"):
            plan("1.0.0-rc.47", rel=release("1.0.0-rc.47", state="starter"))

    def test_a_draft_or_another_release_is_refused(self):
        with self.assertRaisesRegex(pin.PinError, "draft"):
            plan("1.0.0-rc.47", rel=release("1.0.0-rc.47", draft=True))
        with self.assertRaisesRegex(pin.PinError, "not 1.0.0-rc.47"):
            plan("1.0.0-rc.47", rel=release("1.0.0-rc.46"))

    def test_a_version_that_does_not_parse_is_refused(self):
        with self.assertRaisesRegex(pin.PinError, "is not a version"):
            plan("1.0.0-rc.47; rm -rf /", rel=release("1.0.0-rc.47; rm -rf /"))


class CompatCheck(unittest.TestCase):
    def test_the_edit_must_pass_compat_check(self):
        # The workspace moved to 1.1.0 but compat.yaml still says 1.0.0: refuse to open.
        with self.assertRaisesRegex(pin.PinError, "compat.py check fails"):
            plan("1.0.0-rc.47", workspace="1.1.0")


class Rewrite(unittest.TestCase):
    def test_block_and_flow_lists(self):
        for before in ("upgrade_from: []", 'upgrade_from: ["1.0.0-rc.46"]', 'upgrade_from:\n  - "1.0.0-rc.46"\n\n  - "1.0.0-rc.47"'):
            with self.subTest(before=before):
                out = pin.write_upgrade_from(compat_text(before), ["1.0.0-rc.47", "1.0.0-rc.48"])
                self.assertEqual(out, compat_text('upgrade_from:\n  - "1.0.0-rc.47"\n  - "1.0.0-rc.48"'))
                self.assertEqual(pin.write_upgrade_from(out, []), compat_text())


class Main(unittest.TestCase):
    def run_main(self, version, pin_text=CUTOVER_PIN, rel=None):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "upgrade-from").write_text(pin_text)
            (d / "compat.yaml").write_text(compat_text())
            (d / "Cargo.toml").write_text('[workspace.metadata.workspaces]\nversion = "1.0.0-rc.45"\n')
            (d / "release.json").write_text(json.dumps(rel or release(version)))
            argv = [version, "--release", str(d / "release.json"), "--write", "--body", str(d / "body.md")]
            argv += ["--github-output", str(d / "out"), "--compat", str(d / "compat.yaml")]
            argv += ["--upgrade-from-file", str(d / "upgrade-from"), "--cargo-toml", str(d / "Cargo.toml")]
            stdout, stderr = io.StringIO(), io.StringIO()
            with contextlib.redirect_stdout(stdout), contextlib.redirect_stderr(stderr):
                code = pin.main(argv)
            files = {p.name: p.read_text() for p in d.iterdir()}
            return code, stdout.getvalue() + stderr.getvalue(), files

    def test_open_writes_the_files_body_and_outputs(self):
        code, log, files = self.run_main("1.0.0-rc.47")
        self.assertEqual(code, 0, log)
        self.assertIn("action=open", files["out"])
        self.assertIn("title=chore(release): upgrade path from 1.0.0-rc.47\n", files["out"])
        self.assertIn("branch=chore/upgrade-from-1.0.0-rc.47\n", files["out"])
        self.assertEqual(pin.pin_lines(files["upgrade-from"])[1], "1.0.0-rc.47")
        self.assertEqual(listed(files["compat.yaml"]), ["1.0.0-rc.47"])
        self.assertIn("a `hard-cutover:` line -> `1.0.0-rc.47`", files["body.md"])
        # The workflow commits the fixture it records with the pin; the body names it.
        self.assertIn("`crates/node/tests/fixtures/upgrade/1.0.0-rc.47`: 1.0.0-rc.47's replay fixture", files["body.md"])

    def test_skip_writes_nothing_but_the_outputs(self):
        code, log, files = self.run_main("1.0.0-rc.45")
        self.assertEqual(code, 0, log)
        self.assertIn("action=skip", files["out"])
        self.assertIn("::notice::", log)
        self.assertNotIn("body.md", files)
        self.assertEqual(files["upgrade-from"], CUTOVER_PIN)
        self.assertEqual(files["compat.yaml"], compat_text())

    def test_an_unpublished_release_fails(self):
        code, log, files = self.run_main("1.0.0-rc.47", rel=release("1.0.0-rc.47", drop=("SHA256SUMS",)))
        self.assertEqual(code, 1)
        self.assertIn("::error::upgrade-from-pin: release 1.0.0-rc.47 has no uploaded SHA256SUMS", log)
        self.assertNotIn("out", files)
        self.assertEqual(files["upgrade-from"], CUTOVER_PIN)


class TheRepository(unittest.TestCase):
    def test_master_files_take_the_next_cut(self):
        # Whatever master pins now, a cut newer than every declared break opens a PR that passes check.
        data = pin.compat.load()
        newest = max([b["since"] for b in data["breaks"]] + data["upgrade_from"], key=key)
        m = pin.compat.VERSION_RE.match(newest)
        version = f"{m[1]}.{m[2]}.{m[3]}-rc.{int(m[4] or 0) + 100}"
        p = pin.plan(
            version,
            release(version),
            pin.compat.UPGRADE_FROM.read_text(),
            pin.compat.COMPAT.read_text(),
            pin.compat.workspace_version(),
        )
        self.assertEqual(p.action, "open", p.reason)


if __name__ == "__main__":
    unittest.main()
