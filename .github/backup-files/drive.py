"""Measures backups with the bytes of apps' files on three merod processes, base against change.

    drive.py --bin DIR --out DIR --shape SHAPE [--pairs 5]

DIR holds merod-base, merod-pr, meroctl, request_latency and kv.wasm. Writes one report and one
vmstat per run, as `compare.py` reads them.
"""

import argparse
import json
import os
import re
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ap = argparse.ArgumentParser()
ap.add_argument("--bin", type=Path, required=True)
ap.add_argument("--out", type=Path, required=True)
ap.add_argument("--shape", required=True)
ap.add_argument("--pairs", type=int, default=5)
ap.add_argument("--secs", type=int, default=40)
A = ap.parse_args()
os.environ["RV2_MEROD"] = str(A.bin / "merod-base")
os.environ["RV2_MEROCTL"] = str(A.bin / "meroctl")
ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
import rv2  # noqa: E402

# apps, bytes of state in each, files in each, bytes of a file, what is measured
SHAPES = {
    "apps-1000": (1000, 64 << 10, 0, 1, "idle"),
    "apps-1000-files": (1000, 64 << 10, 1, 64 << 10, "idle"),
    "gb-2-files": (1, 64 << 10, 128, 16 << 20, "copy"),
    "files-100000": (1, 64 << 10, 100_000, 8, "wait"),
}
WRITERS = 16
ROUND_EVERY = 10  # seconds between rounds while writers run
COPYING = 18  # seconds of writes beside a copying pass, which takes 20
OWN_PASSES = 150  # seconds in which a node makes two passes of its own, one a minute
APPS_PER_OWNER = 90
IDLE_ROUNDS = 20  # one takes a few clock ticks
LISTING_ROUNDS = 3
SETTLED = 6  # seconds after which a directory no longer counts as just changed
TICK = os.sysconf("SC_CLK_TCK")
ROUND_LIMIT = 900  # seconds one round of backups may take


class Cluster(rv2.Cluster):
    """Each node with its own backup directory, as in production."""

    copies = False  # whether the side that runs copies the bytes of files

    def backups(self, i):
        return self.workdir / f"backups{i}"

    def args(self, i):
        a = super().args(i)
        a[a.index("--backup-dir") + 1] = str(self.backups(i))
        a += ["--sys-read-lease-ms", "50", "--metrics-listen", f"127.0.0.1:{self.base_port + 50 + i}"]
        return a

    def ops(self, i, path, method="POST", timeout=ROUND_LIMIT):
        return rv2.http(method, self.url(i) + path, None, {"authorization": f"Bearer {self.ops_token}"}, timeout)

    def used(self):
        """CPU seconds and bytes read from the disk by the nodes so far."""
        cpu = read = 0
        for p in filter(None, self.procs.values()):
            f = Path(f"/proc/{p.pid}/stat").read_text().rsplit(") ", 1)[1].split()
            cpu += (int(f[11]) + int(f[12])) / TICK
            io = dict(line.split(": ") for line in Path(f"/proc/{p.pid}/io").read_text().splitlines())
            read += int(io["read_bytes"])
        return cpu, read

    def led(self, i):
        """The apps node i leads."""
        out, cursor = set(), None
        while True:
            s = self.ops_status(i, timeout=60, cursor=cursor)
            out |= {g["app"] for g in rv2.items(s, "groups") if g["status"].get("is_leader")}
            cursor = s.get("next")
            if cursor is None:
                return out

    def round(self, may_fail=False):
        """One pass of every node. `may_fail`: its answer may be an error, as when the disk takes no files."""

        def one(i):
            try:
                return self.ops(i, "ops/backup")
            except Exception:
                if not may_fail:
                    raise
                return {"written": 0}

        with ThreadPoolExecutor(self.n) as pool:
            return list(pool.map(one, self.ids))

    def waiting(self):
        """The segments not copied yet, on all nodes, once a round ran; 0 on the side that copies none."""
        n = 0
        for i in self.ids:
            with urllib.request.urlopen(f"http://127.0.0.1:{self.base_port + 50 + i}/metrics", timeout=60) as r:
                text = r.read().decode()
            found = re.search(r"^calimero_backup_segments_waiting (\d+)", text, re.M)
            assert found or not self.copies, f"node {i} does not know what waits"
            n += int(found[1]) if found else 0
        return n

    def peak_mib(self, i):
        status = Path(f"/proc/{self.procs[i].pid}/status").read_text()
        return int(re.search(r"VmHWM:\s+(\d+)", status)[1]) / 1024


def bench(*args):
    subprocess.run([A.bin / "request_latency", "--bench", *map(str, args)], check=True, timeout=3600)


def drop_caches():
    subprocess.run(["sudo", "sh", "-c", "sync; echo 3 > /proc/sys/vm/drop_caches"], check=True)


def measured_round(c, name, figures):
    drop_caches()
    (cpu, read), t = c.used(), time.monotonic()
    reports = c.round()
    figures[f"{name}: seconds"] = time.monotonic() - t
    after = c.used()
    figures[f"{name}: CPU s"] = after[0] - cpu
    figures[f"{name}: MB read"] = (after[1] - read) / 1e6
    return reports


def settle(c):
    """Rounds until one writes nothing and the nodes' own passes copied all that waits."""
    deadline = time.monotonic() + ROUND_LIMIT
    while sum(r["written"] for r in c.round()) or c.waiting():
        assert time.monotonic() < deadline, f"it does not settle: {c.waiting()} segments wait"
        time.sleep(1)


def copying_begins(c):
    """Waits until a pass of a node's own copies what waits."""
    before, deadline = c.waiting(), time.monotonic() + OWN_PASSES
    assert before, "nothing waits"
    while c.waiting() >= before:
        assert time.monotonic() < deadline, f"no pass copied any of {before} segments"
        time.sleep(0.2)


def write_load(c, leader, app, name, figures, beside=None, secs=A.secs):
    """16 writers on `app`; `beside` runs meanwhile. Answers the failed writes."""
    out = Path(tempfile.mkstemp(suffix=".json")[1])
    cpu = c.used()[0]
    background = threading.Thread(target=beside) if beside else None
    if background:
        background.start()
    bench("--write-records", "--urls", c.url(leader), "--app", app["app"], "--api-key", app["key"],
          "--writers", WRITERS, "--secs", secs, "--out", out)
    cpu = c.used()[0] - cpu
    if background:
        background.join()
    r = json.loads(out.read_text())
    figures[f"{name}: calls/s"] = r["callsPerSecond"]
    figures[f"{name}: p50 ms"] = r["p50Ms"]
    figures[f"{name}: p99 ms"] = r["p99Ms"]
    figures[f"{name}: node CPU ms/call"] = 1000 * cpu / max(1, r["calls"])
    return r["errors"]


def ready(c, apps):
    """Waits until every app has a leader. Answers which node leads each."""
    deadline = time.monotonic() + 300
    wanted = {a["app"] for a in apps}
    while True:
        led = {i: c.led(i) for i in c.ids}
        if wanted <= set().union(*led.values()):
            return {app: i for i in c.ids for app in led[i]}
        assert time.monotonic() < deadline, "not every app has a leader"
        time.sleep(1)


def cpu_of_rounds(c, n):
    before = c.used()[0]
    for _ in range(n):
        wrote = sum(r["written"] for r in c.round())
        assert not wrote, f"an idle round wrote {wrote} backups"
    return (c.used()[0] - before) / n


def idle(c, apps, figures):
    """Rounds with nothing new, those that list every directory again, and the first after a start."""
    measured_round(c, "first round, not judged", figures)
    settle(c)
    time.sleep(SETTLED)
    c.round()  # lists what changed just now
    figures["idle round: CPU s"] = quiet = cpu_of_rounds(c, IDLE_ROUNDS)
    listing = 0
    for _ in range(LISTING_ROUNDS):
        for i in c.ids:
            for app in c.backups(i).iterdir():
                (app / ".touched").touch()
                (app / ".touched").unlink()
        time.sleep(SETTLED)
        listing += cpu_of_rounds(c, 1) / LISTING_ROUNDS
    figures["listing round: CPU s, not judged"] = listing
    figures["average minute: CPU s"] = (9 * quiet + listing) / 10
    c.stop()
    c.start(timeout=300)
    ready(c, apps)
    before = c.used()[0]
    c.round()
    figures["first round after a start: CPU s, not judged"] = c.used()[0] - before
    return 0


def copy(c, apps, figures, leader):
    """Writes while a pass copies every file again."""
    segments = c.backups(leader) / apps[0]["app"] / "segments"
    t = time.monotonic()
    settle(c)
    took = time.monotonic() - t
    figures["first copy of all bytes: seconds, not judged"] = took
    size = sum(f.stat().st_size for f in segments.glob("*")) if segments.is_dir() else 0
    figures["first copy of all bytes: MB/s, not judged"] = size / 1e6 / took
    errors = write_load(c, leader, apps[0], "16 writers alone, not judged", figures)
    shutil.rmtree(segments, ignore_errors=True)
    c.round()
    left = c.waiting()
    if c.copies:
        copying_begins(c)
    rounds = []

    def back_up_too():
        t = time.monotonic()
        for n in range(-(-COPYING // ROUND_EVERY)):
            time.sleep(max(0, t + n * ROUND_EVERY - time.monotonic()))
            r = time.monotonic()
            c.round()
            rounds.append(time.monotonic() - r)

    errors += write_load(c, leader, apps[0], "16 writers beside the backup", figures, back_up_too, COPYING)
    figures["segments copied beside writers, not judged"] = left - c.waiting()
    figures["round beside writers: seconds, not judged"] = max(rounds)
    return errors


def wait(c, apps, figures, leader):
    """Every segment waits, as the directory takes none."""
    at = c.backups(leader) / apps[0]["app"]
    at.mkdir(parents=True)
    (at / "segments").write_bytes(b"")
    c.round(may_fail=True)
    figures["segments that wait, not judged"] = c.waiting()
    before, t = c.used()[0], time.monotonic()
    for _ in range(5):
        c.round(may_fail=True)
    figures["round while all wait: seconds, not judged"] = (time.monotonic() - t) / 5
    figures["round while all wait: CPU s, not judged"] = (c.used()[0] - before) / 5
    time.sleep(OWN_PASSES)
    figures["leader's peak memory: MiB"] = c.peak_mib(leader)
    # Now it takes them: a pass of its own looks each of them up.
    (at / "segments").unlink()
    c.round()
    before = c.waiting()
    if c.copies:
        time.sleep(OWN_PASSES)
    figures["segments copied in 150 s, not judged"] = before - c.waiting()
    return 0


def one_run(c, apps, side):
    figures = {}
    c.copies = side == "pr"
    for i in c.ids:
        shutil.rmtree(c.backups(i), ignore_errors=True)
        c.binaries[i] = str(A.bin / f"merod-{side}")
    c.start(timeout=300)
    where = ready(c, apps)
    kind = SHAPES[A.shape][4]
    if kind == "idle":
        errors = idle(c, apps, figures)
    else:
        errors = {"copy": copy, "wait": wait}[kind](c, apps, figures, where[apps[0]["app"]])
    c.stop()
    return {"sysReadLeaseMs": 50, "figures": figures, "errors": errors}


def main():
    count, size, files, file_bytes, _ = SHAPES[A.shape]
    A.out.mkdir(parents=True, exist_ok=True)
    (A.out / "exits.txt").touch()
    work = Path(tempfile.mkdtemp(prefix="backups-", dir=os.environ.get("RUNNER_TEMP")))
    c = Cluster(work, cluster="bench")
    c.start()
    keys, orgs = [], []
    for n in range(-(-count // APPS_PER_OWNER)):
        home, passkey = work / f"cfg{n}", work / f"passkey{n}.json"
        c.cli(1, "login", "--dev-passkey", str(passkey), "--name", f"owner{n}", "--origin", rv2.ORIGIN, home=home)
        orgs.append(c.cli(1, "org", "create", f"bench{n}", home=home)["orgId"])
        keys.append(c.cli(1, "account", "api-key", "create", "--label", "bench", "--dev-passkey", str(passkey), home=home)["key"])
    t = time.monotonic()
    bench("--fill", "--urls", c.url(1), "--api-keys", ",".join(keys), "--orgs", ",".join(orgs), "--apps", count, "--bytes", size,
          "--files", files, "--file-bytes", file_bytes,
          "--wasm", A.bin / "kv.wasm", "--out", work / "apps.json")
    print(f"filled {count} apps in {time.monotonic() - t:.0f} s", flush=True)
    apps = json.loads((work / "apps.json").read_text())
    c.stop()
    for i in range(A.pairs + 1):  # 0: the warm-up
        for side in ("base", "pr") if i % 2 else ("pr", "base"):
            stat = open(A.out / f"{side}-{i}-backups.vmstat", "w")
            watch = subprocess.Popen(["vmstat", "-n", "1"], stdout=stat)
            report = one_run(c, apps, side)
            watch.terminate()
            print(f"== pair {i}, {side}: {json.dumps(report)}", flush=True)
            if i:
                (A.out / f"{side}-{i}-backups.json").write_text(json.dumps(report, indent=1))
    c.stop()
    shutil.rmtree(work)


main()
