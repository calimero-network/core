#!/usr/bin/env python3
"""A promotion's clean rebuild against its candidate: a normalised diff, not byte equality.

A promotion rebuilds each package-manager artifact as the final `X.Y.Z` from the
candidate's tag (RELEASING.md, "Promoting a candidate"). Before it uploads one,
this compares the rebuild with the candidate `X.Y.Z-rc.N` the registry already
serves, member by member, and fails on any difference that is not the version:

  - every spelling of the candidate's version (`1.0.0-rc.45`, and PEP 440's
    `1.0.0rc45`) is read as the final's, in member paths and contents. That
    covers a package's `version`, its internal pins (`workspace:*` packed as the
    exact version, `=1.0.0-rc.45` between crates) and a version the build writes
    into the code;
  - crates: in a packaged `Cargo.lock`, the `checksum` of each crate this
    release publishes (`--crate NAME`, or every crate `crates` compares): it
    is the hash of that crate's own package, which holds the version;
  - PyPI: the `.dist-info` directory's name (by the rule above), and its
    `METADATA` and `RECORD`, and an sdist's `PKG-INFO` (METADATA's copy), are
    not compared; in the CycloneDX SBOM maturin writes into every wheel
    (`.dist-info/sboms/*.cyclonedx.json`), the `serialNumber` and
    `metadata.timestamp` are not compared either (each build draws a new
    one), the rest of it (every dependency and its version) is;
  - `--skip GLOB` leaves out members a build cannot reproduce with another
    version, each named in the output (mero-py's extension module compiles
    `VERSION` in, so its bytes move with the version's length).

Archive metadata (timestamps, owners, order) is not compared; contents are.

    release-diff.py npm    --candidate C --final F TARBALL...
    release-diff.py crates --candidate C --final F CRATE...
    release-diff.py pypi   --candidate C --final F [--skip GLOB]... FILE...
    release-diff.py files  --candidate C --final F [--kind K] [--crate NAME]... [--skip GLOB]... CANDIDATE FINAL

`npm`, `crates` and `pypi` fetch the candidate's artifact of each rebuilt file
from its registry (checked against the registry's digest where it publishes
one); `files` compares two local archives. Exit 0 when every pair matches, 1 on
a difference or a missing twin, 2 on a usage error.
"""

from __future__ import annotations

import argparse
import base64
import fnmatch
import hashlib
import io
import json
import re
import sys
import tarfile
import urllib.request
import zipfile
from pathlib import Path

CANDIDATE_RE = re.compile(r"^(\d+\.\d+\.\d+)-rc\.(\d+)$")
FINAL_RE = re.compile(r"^\d+\.\d+\.\d+$")
USER_AGENT = "calimero-release-diff"

# Not compared, by registry: what the spec's normalised diff ignores besides the version.
IGNORED = {
    "pypi": ["*.dist-info/METADATA", "*.dist-info/RECORD", "PKG-INFO", "*/PKG-INFO"],
}


class DiffError(Exception):
    """A usage or fetch error: nothing was compared."""


def pep440(version: str) -> str:
    """`1.0.0-rc.45` as PyPI spells it, `1.0.0rc45`."""
    m = CANDIDATE_RE.match(version)
    return f"{m.group(1)}rc{m.group(2)}" if m else version


def spellings(candidate: str, final: str) -> list[tuple[bytes, bytes]]:
    """Each spelling of the candidate's version and the final's, longest first."""
    pairs = {candidate: final, pep440(candidate): final}
    return sorted(((c.encode(), f.encode()) for c, f in pairs.items()), key=lambda p: -len(p[0]))


def normalise(data: bytes, pairs: list[tuple[bytes, bytes]]) -> bytes:
    for old, new in pairs:
        data = data.replace(old, new)
    return data


# A wheel's CycloneDX SBOM (maturin, cargo-cyclonedx): a fresh serialNumber and
# timestamp on every build, the rest (sorted components and dependencies) the same.
SBOM_GLOB = "*.dist-info/sboms/*.cyclonedx.json"


def drop_sbom_identity(data: bytes) -> bytes:
    """A CycloneDX SBOM without what each build draws anew: `serialNumber` and `metadata.timestamp`."""
    try:
        bom = json.loads(data)
    except ValueError:
        return data
    if not isinstance(bom, dict):
        return data
    bom.pop("serialNumber", None)
    if isinstance(bom.get("metadata"), dict):
        bom["metadata"].pop("timestamp", None)
    return json.dumps(bom, sort_keys=True, indent=1).encode()


LOCK_PACKAGE_RE = re.compile(rb"(?ms)^\[\[package\]\]\n.*?(?=^\[\[package\]\]|\Z)")


def drop_sibling_checksums(lock: bytes, siblings: set[str], final: str) -> bytes:
    """A Cargo.lock without the checksums of this release's own crates at the final version."""

    def one(m: re.Match) -> bytes:
        block = m.group(0)
        name = re.search(rb'(?m)^name = "([^"]+)"$', block)
        version = re.search(rb'(?m)^version = "([^"]+)"$', block)
        if name and version and name.group(1).decode() in siblings and version.group(1).decode() == final:
            return re.sub(rb'(?m)^checksum = "[0-9a-f]+"\n', b"", block)
        return block

    return LOCK_PACKAGE_RE.sub(one, lock)


def members(name: str, blob: bytes) -> dict[str, bytes]:
    """Every regular file of an archive, by path."""
    out: dict[str, bytes] = {}
    if name.endswith((".whl", ".zip")):
        with zipfile.ZipFile(io.BytesIO(blob)) as z:
            for info in z.infolist():
                if not info.is_dir():
                    out[info.filename] = z.read(info)
        return out
    if name.endswith((".tgz", ".tar.gz", ".crate")):
        with tarfile.open(fileobj=io.BytesIO(blob), mode="r:gz") as t:
            for info in t.getmembers():
                if info.isfile():
                    f = t.extractfile(info)
                    out[info.name] = f.read() if f else b""
        return out
    raise DiffError(f"{name}: not an archive this compares (.tgz, .tar.gz, .crate, .whl, .zip)")


def first_difference(a: bytes, b: bytes) -> str:
    try:
        la, lb = a.decode().splitlines(), b.decode().splitlines()
    except UnicodeDecodeError:
        return f"binary, {len(a)} bytes against {len(b)}"
    for i, (x, y) in enumerate(zip(la, lb), 1):
        if x != y:
            return f"line {i}: {x.strip()[:120]!r} against {y.strip()[:120]!r}"
    return f"{len(la)} lines against {len(lb)}"


def compare(
    candidate: tuple[str, bytes],
    final: tuple[str, bytes],
    cand_version: str,
    final_version: str,
    kind: str,
    skip: list[str],
    siblings: set[str] | None = None,
) -> tuple[list[str], list[str]]:
    """(differences, skipped members) between a candidate archive and its rebuild."""
    pairs = spellings(cand_version, final_version)
    ignored = IGNORED.get(kind, [])

    def view(entries: dict[str, bytes]) -> tuple[dict[str, bytes], set[str]]:
        kept: dict[str, bytes] = {}
        skipped: set[str] = set()
        for path, data in entries.items():
            path = normalise(path.encode(), pairs).decode()
            if any(fnmatch.fnmatchcase(path, g) for g in ignored):
                continue
            if any(fnmatch.fnmatchcase(path, g) for g in skip):
                skipped.add(path)
                continue
            data = normalise(data, pairs)
            if kind == "crates" and siblings and path.endswith("/Cargo.lock"):
                data = drop_sibling_checksums(data, siblings, final_version)
            if kind == "pypi" and fnmatch.fnmatchcase(path, SBOM_GLOB):
                data = drop_sbom_identity(data)
            kept[path] = data
        return kept, skipped

    a, a_skipped = view(members(*candidate))
    b, b_skipped = view(members(*final))
    problems = [f"only in the candidate: {p}" for p in sorted(set(a) - set(b))]
    problems += [f"only in the rebuild: {p}" for p in sorted(set(b) - set(a))]
    problems += [f"differs: {p} ({first_difference(a[p], b[p])})" for p in sorted(set(a) & set(b)) if a[p] != b[p]]
    problems += [f"skipped in one only: {p}" for p in sorted(a_skipped ^ b_skipped)]
    return problems, sorted(a_skipped & b_skipped)


def report(label: str, problems: list[str], skipped: list[str]) -> bool:
    for path in skipped:
        print(f"::notice::{label}: {path} not compared (--skip)")
    for p in problems:
        print(f"::error::{label}: {p}")
    if not problems:
        print(f"{label}: the rebuild matches the candidate, the version aside")
    return not problems


def fetch(url: str) -> bytes:
    req = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return r.read()
    except OSError as e:
        raise DiffError(f"cannot fetch {url}: {e}") from e


def check_versions(candidate: str, final: str) -> None:
    if not CANDIDATE_RE.match(candidate):
        raise DiffError(f"--candidate {candidate!r} is not a candidate like 1.0.0-rc.45")
    if not FINAL_RE.match(final):
        raise DiffError(f"--final {final!r} is not a final like 1.0.0")
    if CANDIDATE_RE.match(candidate).group(1) != final:
        raise DiffError(f"{final} is not the final of {candidate}")


def npm_candidate(name: str, candidate: str) -> tuple[str, bytes]:
    meta = json.loads(fetch(f"https://registry.npmjs.org/{name}/{candidate}"))
    dist = meta.get("dist") or {}
    url, integrity = dist.get("tarball"), dist.get("integrity", "")
    if not url:
        raise DiffError(f"npm has no tarball for {name}@{candidate}")
    blob = fetch(url)
    if integrity.startswith("sha512-"):
        got = "sha512-" + base64.b64encode(hashlib.sha512(blob).digest()).decode()
        if got != integrity:
            raise DiffError(f"{url} does not match npm's integrity {integrity}")
    return url.rsplit("/", 1)[-1], blob


def run_npm(a) -> bool:
    ok = True
    for path in a.files:
        blob = Path(path).read_bytes()
        manifest = json.loads(members(path, blob).get("package/package.json", b"{}"))
        name, version = manifest.get("name"), manifest.get("version")
        if not name or version != a.final:
            raise DiffError(f"{path} is {name}@{version}, not a rebuild at {a.final}")
        problems, skipped = compare(npm_candidate(name, a.candidate), (path, blob), a.candidate, a.final, "npm", a.skip)
        ok &= report(f"{name}@{a.final}", problems, skipped)
    return ok


def run_crates(a) -> bool:
    suffix = f"-{a.final}.crate"
    names = {}
    for path in a.files:
        file = Path(path).name
        if not file.endswith(suffix):
            raise DiffError(f"{path} is not a crate rebuilt at {a.final}")
        names[path] = file[: -len(suffix)]
    siblings = set(names.values()) | set(a.crate)
    ok = True
    for path, name in names.items():
        url = f"https://static.crates.io/crates/{name}/{name}-{a.candidate}.crate"
        rebuilt = (path, Path(path).read_bytes())
        problems, skipped = compare((url, fetch(url)), rebuilt, a.candidate, a.final, "crates", a.skip, siblings)
        ok &= report(f"{name} {a.final}", problems, skipped)
    return ok


def run_pypi(a) -> bool:
    files = [Path(p) for p in a.files]
    projects = {re.split(r"-\d", f.name, maxsplit=1)[0].replace("_", "-").lower() for f in files}
    if len(projects) != 1:
        raise DiffError(f"the files are not one project's: {sorted(projects)}")
    (project,) = projects
    meta = json.loads(fetch(f"https://pypi.org/pypi/{project}/{pep440(a.candidate)}/json"))
    pairs = spellings(a.candidate, a.final)
    twins = {normalise(u["filename"].encode(), pairs).decode(): u for u in meta.get("urls", [])}
    ok = True
    for name in sorted(set(twins) - {f.name for f in files}):
        print(f"::error::{project}: the candidate has {twins[name]['filename']}, the rebuild has no {name}")
        ok = False
    for f in files:
        twin = twins.get(f.name)
        if twin is None:
            print(f"::error::{project}: the rebuild has {f.name}, the candidate has no twin")
            ok = False
            continue
        blob = fetch(twin["url"])
        want = (twin.get("digests") or {}).get("sha256")
        if want and hashlib.sha256(blob).hexdigest() != want:
            raise DiffError(f"{twin['url']} does not match PyPI's sha256 {want}")
        problems, skipped = compare((twin["filename"], blob), (str(f), f.read_bytes()), a.candidate, a.final, "pypi", a.skip)
        ok &= report(f.name, problems, skipped)
    return ok


def run_files(a) -> bool:
    if len(a.files) != 2:
        raise DiffError("files compares exactly two archives: CANDIDATE FINAL")
    c, f = (Path(p) for p in a.files)
    cand, rebuilt = (c.name, c.read_bytes()), (f.name, f.read_bytes())
    problems, skipped = compare(cand, rebuilt, a.candidate, a.final, a.kind, a.skip, set(a.crate))
    return report(f.name, problems, skipped)


def main(argv: list[str]) -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("registry", choices=["npm", "crates", "pypi", "files"])
    ap.add_argument("--candidate", required=True)
    ap.add_argument("--final", required=True)
    ap.add_argument("--kind", default="", choices=["", "npm", "crates", "pypi"], help="with files: whose rules apply")
    ap.add_argument("--skip", action="append", default=[], metavar="GLOB")
    ap.add_argument("--crate", action="append", default=[], metavar="NAME", help="crates: another crate this release publishes")
    ap.add_argument("files", nargs="+")
    a = ap.parse_args(argv)
    run = {"npm": run_npm, "crates": run_crates, "pypi": run_pypi, "files": run_files}[a.registry]
    try:
        check_versions(a.candidate, a.final)
        return 0 if run(a) else 1
    except DiffError as e:
        print(f"::error::{e}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
