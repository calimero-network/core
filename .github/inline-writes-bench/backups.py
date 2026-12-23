"""Measures rounds of backups on three merod processes, base against change (BACKUPS.md).

    backups.py --bin DIR --out DIR --shape apps-100|apps-1000|gb-1 [--pairs 5]

DIR holds merod-base, merod-pr, meroctl, request_latency and kv.wasm. Writes one report and one
vmstat per run, as `compare.py` reads them.
"""

import argparse
import json
import os
import shutil
import statistics
import subprocess
import sys
import tempfile
import threading
import time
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

SHAPES = {"apps-100": (100, 64 << 10), "apps-1000": (1000, 64 << 10), "gb-1": (1, 1 << 30)}
WRITERS = 16
ROUND_EVERY = 20  # seconds between rounds while writers run
APPS_PER_OWNER = 90
FOUNDINGS = 5
WARM_ROUNDS = 10  # one takes a few clock ticks
TICK = os.sysconf("SC_CLK_TCK")
ROUND_LIMIT = 900  # seconds one round of backups may take


class Cluster(rv2.Cluster):
    """Each node with its own backup directory, as in production."""

    restore_from = None

    def backups(self, i):
        return self.workdir / f"backups{i}"

    def args(self, i):
        a = super().args(i)
        a[a.index("--backup-dir") + 1] = str(self.restore_from or self.backups(i)) if i == 1 else str(self.backups(i))
        a += ["--sys-read-lease-ms", "50", "--metrics-listen", f"127.0.0.1:{self.base_port + 50 + i}"]
        if self.restore_from and i == 1:
            a += ["--restore-from", str(self.restore_from)]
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

    def round(self):
        with ThreadPoolExecutor(self.n) as pool:
            return list(pool.map(lambda i: self.ops(i, "ops/backup"), self.ids))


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
    """Rounds until one writes nothing. Answers how many backups each wrote."""
    written = []
    while not written or written[-1]:
        assert len(written) < 10, f"every round still writes: {written}"
        written.append(sum(r["written"] for r in c.round()))
    return written


def write_load(c, leader, app, name, figures, beside=None):
    """16 writers on `app`; `beside` runs meanwhile. Answers the failed writes."""
    out = Path(tempfile.mkstemp(suffix=".json")[1])
    cpu = c.used()[0]
    background = threading.Thread(target=beside) if beside else None
    if background:
        background.start()
    bench("--write-records", "--urls", c.url(leader), "--app", app["app"], "--api-key", app["key"],
          "--writers", WRITERS, "--secs", A.secs, "--out", out)
    cpu = c.used()[0] - cpu
    if background:
        background.join()
    r = json.loads(out.read_text())
    figures[f"{name}: calls/s"] = r["callsPerSecond"]
    figures[f"{name}: p50 ms"] = r["p50Ms"]
    figures[f"{name}: p99 ms"] = r["p99Ms"]
    figures[f"{name}: node CPU ms/call"] = 1000 * cpu / max(1, r["calls"])
    return r["errors"]


def founded_apps(c):
    """How many apps the system state of the founder holds: none until it is founded."""
    try:
        return c.ops_status(1)["apps"]
    except Exception:
        return 0


def found(c, side, figures, apps):
    """The median of `FOUNDINGS` foundings: a single one takes too short a time to judge."""
    c.stop()  # first: a running node's temporary files come and go
    each = [found_once(c, side, apps) for _ in range(FOUNDINGS)]
    for name, values in zip(("seconds", "CPU s"), zip(*each)):
        figures[f"found the cluster: {name}"] = statistics.median(values)


def found_once(c, side, apps):
    """Founds the cluster again, on new disks, from every node's backups: its time and CPU."""
    work = Path(tempfile.mkdtemp(prefix="founded-", dir=c.workdir))
    store = work / "store"
    for i in c.ids:
        shutil.copytree(c.backups(i), store, dirs_exist_ok=True, ignore=shutil.ignore_patterns(".*"))
    new = Cluster(work, base_port=7640, cluster=c.cluster, binary=str(A.bin / f"merod-{side}"))
    new.restore_from = store
    drop_caches()
    t = time.monotonic()
    new.start_node(1, wait=False)
    while founded_apps(new) != apps:
        if new.procs[1].poll() is not None or time.monotonic() - t > 300:
            raise SystemExit("the cluster was not founded: " + (work / "node1.log").read_text()[-3000:])
        time.sleep(0.01)
    took = time.monotonic() - t, new.used()[0]
    new.stop()
    shutil.rmtree(work)
    return took


def one_run(c, apps, side):
    figures = {}
    for i in c.ids:
        shutil.rmtree(c.backups(i), ignore_errors=True)
        c.binaries[i] = str(A.bin / f"merod-{side}")
    c.start(timeout=300)
    deadline = time.monotonic() + 300
    wanted = {a["app"] for a in apps}
    while True:
        led = {i: c.led(i) for i in c.ids}
        if wanted <= set().union(*led.values()):
            break
        assert time.monotonic() < deadline, "not every app has a leader"
        time.sleep(1)
    leader = next(i for i in c.ids if apps[0]["app"] in led[i])
    where = {app: i for i in c.ids for app in led[i]}
    reports = measured_round(c, "first round", figures)
    written = sum(r["written"] for r in reports)
    size = sum(f.stat().st_size for i in c.ids for f in c.backups(i).rglob("*") if f.is_file())
    figures["backups: MB"] = size / 1e6
    figures["backups: MB per CPU s"] = size / 1e6 / figures["first round: CPU s"]
    settling = settle(c)
    time.sleep(5)  # past the time a directory counts as just changed
    listing = measured_round(c, "first round after a change, not judged", figures)
    settling.append(sum(r["written"] for r in listing))
    idle = measured_round(c, "round with nothing changed", figures)
    settling.append(sum(r["written"] for r in idle))
    # As a node does it once a minute, with the files' names still in memory. Not judged.
    cpu = c.used()[0]
    for _ in range(WARM_ROUNDS):
        settling.append(sum(r["written"] for r in c.round()))
    figures["round with nothing changed, caches warm: CPU s, not judged"] = (c.used()[0] - cpu) / WARM_ROUNDS
    c.stop()
    assert written >= len(apps), f"{written} backups of {len(apps)} apps"
    return {"sysReadLeaseMs": 50, "figures": figures, "errors": 0, "written": written, "settling": settling}
    errors = write_load(c, leader, apps[0], "16 writers", figures)
    rounds = []

    def change_and_back_up():
        t = time.monotonic()
        for n in range(A.secs // ROUND_EVERY):
            time.sleep(max(0, t + 2 + n * ROUND_EVERY - time.monotonic()))
            with ThreadPoolExecutor(4) as pool:
                list(pool.map(lambda a: rv2.Client(c, a["app"], a["key"]).call(
                    where[a["app"]], "set", {"key": "touched", "value": f"{t} {n}"}), apps))
            r = time.monotonic()
            c.round()
            rounds.append(time.monotonic() - r)

    errors += write_load(c, leader, apps[0], "16 writers beside backups", figures, change_and_back_up)
    figures["round beside writers: seconds"] = sum(rounds) / len(rounds)
    found(c, side, figures, len(apps))
    assert written >= len(apps), f"{written} backups of {len(apps)} apps"
    return {"sysReadLeaseMs": 50, "figures": figures, "errors": errors, "written": written, "settling": settling}


def main():
    count, size = SHAPES[A.shape]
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
