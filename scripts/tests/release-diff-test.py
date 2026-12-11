#!/usr/bin/env python3
"""Tests for scripts/release-diff.py: what the normalised diff ignores, and what it does not.

    python3 scripts/tests/release-diff-test.py
"""

from __future__ import annotations

import importlib.util
import io
import json
import tarfile
import unittest
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
_spec = importlib.util.spec_from_file_location("release_diff", ROOT / "scripts" / "release-diff.py")
rd = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(rd)

C, F = "1.0.0-rc.45", "1.0.0"


def tgz(files: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w:gz") as t:
        for name, data in files.items():
            info = tarfile.TarInfo(name)
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))
    return buf.getvalue()


def whl(files: dict[str, bytes]) -> bytes:
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, "w") as z:
        for name, data in files.items():
            z.writestr(name, data)
    return buf.getvalue()


def npm(version: str, code: bytes = b"export const x = 1;\n", react_pin: str | None = None) -> bytes:
    manifest = {"name": "@calimero-network/mero-react", "version": version}
    if react_pin:
        manifest["peerDependencies"] = {"@calimero-network/mero-js": react_pin}
    return tgz({"package/package.json": json.dumps(manifest).encode(), "package/dist/index.mjs": code})


def diff(cand: tuple[str, bytes], final: tuple[str, bytes], kind: str, skip: list[str] | None = None, siblings=None):
    return rd.compare(cand, final, C, F, kind, skip or [], siblings)


class Npm(unittest.TestCase):
    def test_the_version_and_internal_pins_are_ignored(self):
        problems, _ = diff(("c.tgz", npm(C, react_pin=C)), ("f.tgz", npm(F, react_pin=F)), "npm")
        self.assertEqual(problems, [])

    def test_a_version_the_build_writes_into_the_code_is_the_version(self):
        problems, _ = diff(
            ("c.tgz", npm(C, b'export const VERSION = "1.0.0-rc.45";\n')),
            ("f.tgz", npm(F, b'export const VERSION = "1.0.0";\n')),
            "npm",
        )
        self.assertEqual(problems, [])

    def test_any_other_change_fails(self):
        problems, _ = diff(("c.tgz", npm(C)), ("f.tgz", npm(F, b"export const x = 2;\n")), "npm")
        self.assertEqual(len(problems), 1)
        self.assertIn("differs: package/dist/index.mjs (line 1:", problems[0])

    def test_a_pin_on_another_version_fails(self):
        problems, _ = diff(("c.tgz", npm(C, react_pin=C)), ("f.tgz", npm(F, react_pin="1.0.0-rc.44")), "npm")
        self.assertEqual([p.split(" (")[0] for p in problems], ["differs: package/package.json"])

    def test_a_file_added_or_dropped_fails(self):
        cand = tgz({"package/package.json": b"{}", "package/a.js": b"a"})
        final = tgz({"package/package.json": b"{}", "package/b.js": b"a"})
        problems, _ = diff(("c.tgz", cand), ("f.tgz", final), "npm")
        self.assertEqual(problems, ["only in the candidate: package/a.js", "only in the rebuild: package/b.js"])


class Crates(unittest.TestCase):
    def crate(self, version: str, dep: str, src: bytes = b"pub fn f() {}\n") -> bytes:
        toml = f'[package]\nname = "calimero-sdk"\nversion = "{version}"\n\n[dependencies.calimero-storage]\nversion = "={dep}"\n'
        return tgz({f"calimero-sdk-{version}/Cargo.toml": toml.encode(), f"calimero-sdk-{version}/src/lib.rs": src})

    def test_the_directory_versions_and_exact_pins_are_ignored(self):
        problems, _ = diff(("c.crate", self.crate(C, C)), ("f.crate", self.crate(F, F)), "crates")
        self.assertEqual(problems, [])

    def lock(self, version: str, sibling_sum: str, other_sum: str) -> bytes:
        return (
            f'version = 4\n\n[[package]]\nname = "calimero-primitives"\nversion = "{version}"\n'
            'source = "registry+https://github.com/rust-lang/crates.io-index"\n'
            f'checksum = "{sibling_sum}"\n\n[[package]]\nname = "serde"\nversion = "1.0.0"\n'
            f'source = "registry+https://github.com/rust-lang/crates.io-index"\nchecksum = "{other_sum}"\n'
        ).encode()

    def test_a_sibling_crates_checksum_in_the_lockfile_is_the_version(self):
        def crate(v: str, sibling_sum: str, other_sum: str = "aa") -> bytes:
            return tgz({f"calimero-bundle-{v}/Cargo.lock": self.lock(v, sibling_sum, other_sum)})

        siblings = {"calimero-bundle", "calimero-primitives"}
        problems, _ = diff(("c.crate", crate(C, "11")), ("f.crate", crate(F, "22")), "crates", siblings=siblings)
        self.assertEqual(problems, [])
        # A third-party crate's checksum still counts, even at a version that reads like the final.
        problems, _ = diff(("c.crate", crate(C, "11", "aa")), ("f.crate", crate(F, "22", "bb")), "crates", siblings=siblings)
        self.assertEqual([p.split(" (")[0] for p in problems], ["differs: calimero-bundle-1.0.0/Cargo.lock"])
        # Without the sibling named, its checksum counts too.
        problems, _ = diff(("c.crate", crate(C, "11")), ("f.crate", crate(F, "22")), "crates", siblings={"calimero-bundle"})
        self.assertEqual(len(problems), 1)

    def test_a_source_change_fails(self):
        problems, _ = diff(("c.crate", self.crate(C, C)), ("f.crate", self.crate(F, F, b"pub fn g() {}\n")), "crates")
        self.assertEqual([p.split(" (")[0] for p in problems], ["differs: calimero-sdk-1.0.0/src/lib.rs"])


class Pypi(unittest.TestCase):
    def wheel(self, version: str, so: bytes, metadata: bytes = b"Version: x\n") -> bytes:
        info = f"mero_py-{rd.pep440(version)}.dist-info"
        return whl(
            {
                "calimero/__init__.py": f'__version__ = "{rd.pep440(version)}"\n'.encode(),
                "calimero_client_py/_native.abi3.so": so,
                f"{info}/METADATA": metadata,
                f"{info}/RECORD": b"hashes that differ\n" + version.encode(),
                f"{info}/WHEEL": b"Wheel-Version: 1.0\n",
            }
        )

    def test_dist_info_name_metadata_and_record_are_ignored(self):
        problems, _ = diff(("c.whl", self.wheel(C, b"so", b"a")), ("f.whl", self.wheel(F, b"so", b"b")), "pypi")
        self.assertEqual(problems, [])

    def test_an_extension_that_compiles_the_version_in_differs_unless_skipped(self):
        cand, final = ("c.whl", self.wheel(C, b"\x00v1.0.0-rc.45\x00tail")), ("f.whl", self.wheel(F, b"\x00v1.0.0\x00tail!"))
        problems, _ = diff(cand, final, "pypi")
        self.assertEqual([p.split(" (")[0] for p in problems], ["differs: calimero_client_py/_native.abi3.so"])
        problems, skipped = diff(cand, final, "pypi", ["*.so"])
        self.assertEqual((problems, skipped), ([], ["calimero_client_py/_native.abi3.so"]))

    def sbom(self, version: str, serial: str, stamp: str, dep: str = "1.0.235") -> bytes:
        return json.dumps(
            {
                "bomFormat": "CycloneDX",
                "serialNumber": f"urn:uuid:{serial}",
                "metadata": {"timestamp": stamp, "component": {"name": "mero-py", "version": version}},
                "components": [{"name": "serde", "version": dep}],
            }
        ).encode()

    def test_the_sboms_serial_number_and_timestamp_are_ignored(self):
        path = lambda v: f"mero_py-{rd.pep440(v)}.dist-info/sboms/mero-py.cyclonedx.json"
        cand = ("c.whl", whl({path(C): self.sbom(C, "c757e1e6", "2026-12-10T22:14:07Z")}))
        final = ("f.whl", whl({path(F): self.sbom(F, "0b1d2e3f", "2026-12-12T09:00:00Z")}))
        self.assertEqual(diff(cand, final, "pypi")[0], [])

    def test_a_dependency_change_in_the_sbom_fails(self):
        path = lambda v: f"mero_py-{rd.pep440(v)}.dist-info/sboms/mero-py.cyclonedx.json"
        cand = ("c.whl", whl({path(C): self.sbom(C, "c757e1e6", "2026-12-10T22:14:07Z")}))
        final = ("f.whl", whl({path(F): self.sbom(F, "0b1d2e3f", "2026-12-12T09:00:00Z", dep="1.0.236")}))
        problems, _ = diff(cand, final, "pypi")
        self.assertEqual([p.split(" (")[0] for p in problems], ["differs: mero_py-1.0.0.dist-info/sboms/mero-py.cyclonedx.json"])

    def test_the_sdist_pkg_info_is_ignored(self):
        def sdist(v: str, info: bytes) -> bytes:
            root = f"mero_py-{rd.pep440(v)}"
            return tgz({f"{root}/PKG-INFO": info, f"{root}/pyproject.toml": f'version = "{v}"\n'.encode()})

        problems, _ = diff(("c.tar.gz", sdist(C, b"x")), ("f.tar.gz", sdist(F, b"y")), "pypi")
        self.assertEqual(problems, [])

    def test_pep440(self):
        self.assertEqual(rd.pep440("1.0.0-rc.45"), "1.0.0rc45")
        self.assertEqual(rd.pep440("1.0.0"), "1.0.0")


class Usage(unittest.TestCase):
    def test_versions_must_be_a_candidate_and_its_final(self):
        for cand, final in [("1.0.0", "1.0.0"), (C, "1.0.1"), (C, "1.0.0-rc.46")]:
            with self.assertRaises(rd.DiffError, msg=(cand, final)):
                rd.check_versions(cand, final)
        rd.check_versions(C, F)

    def test_not_an_archive(self):
        with self.assertRaisesRegex(rd.DiffError, "not an archive"):
            rd.members("x.jar", b"")

    def test_files_exit_codes(self):
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            c, f, g = Path(tmp, "c.tgz"), Path(tmp, "f.tgz"), Path(tmp, "g.tgz")
            c.write_bytes(npm(C))
            f.write_bytes(npm(F))
            g.write_bytes(npm(F, b"changed\n"))
            self.assertEqual(rd.main(["files", "--candidate", C, "--final", F, str(c), str(f)]), 0)
            self.assertEqual(rd.main(["files", "--candidate", C, "--final", F, str(c), str(g)]), 1)
            self.assertEqual(rd.main(["files", "--candidate", F, "--final", F, str(c), str(f)]), 2)


if __name__ == "__main__":
    unittest.main()
