"""Measures whether the node that leads apps is relieved when a follower backs them up: three
merod processes, base against change, while the apps are written to steadily.

    relief.py --bin DIR --out DIR --shape one-node|even [--pairs 5] [--secs 480]

- `even`: apps as they are created; each node leads a third.
- `one-node`: the same apps after a rollout as mdma does it. Each app's leader hands its lead to the
  new voter furthest along, of equal ones the one with the highest id, so one node leads them all, or all but a few.

Each node has one hardware thread of its own, the load the fourth, beside the busiest leader's.
Writes one report for each run, which `relief_compare.py` judges by the rule in its head.
"""

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

from drive import BYTES, MIB, less, misplaced, newest_in, requests_of

APPS = 50
STATE_BYTES = 8 << 20
WRITES_A_SECOND = 50  # one a second to each app
WRITERS = 16  # of the last part, back to back
FULL_SECS = 180
LEAD_IN = 120  # seconds of load before anything counts: the first pass after a change backs up as any other
SETTLE_LIMIT = 900
PASS_GAP = 10  # seconds without a new backup end a pass; one starts every 60 s
FIRST_BACKUP = 1  # seconds a pass works before its first backup is there
METRICS = 50
SHAPES = ("one-node", "even")
LED_BY_ONE = 48  # of the apps, at least: a new voter may be behind as its app moves
BUILDS = 4  # of a cluster until its leads are as the shape has them
# What a node asks to admit a caller: with each write or none, as the leaders of those groups fall.
ADMITS = {"/internal/clock", "/internal/read-index", "/internal/system/index", "/internal/tenant/index", "/internal/session/index"}


def threads():
    """The machine's hardware threads: the leader's, the one beside it, and two others."""
    cores = []
    for n in sorted(os.sched_getaffinity(0)):
        text = Path(f"/sys/devices/system/cpu/cpu{n}/topology/thread_siblings_list").read_text()
        ends = [int(x) for x in re.split("[,-]", text.strip())]
        if ends not in cores:
            cores.append(ends)
    assert len(cores) == 2 and all(len(c) == 2 for c in cores), cores
    return [*cores[0], *cores[1]]


def pct(ordered, p):
    return ordered[min(len(ordered) - 1, round((len(ordered) - 1) * p))] / 1000 if ordered else 0


def passes(ends):
    """The times of the backup passes, from when each of their backups was there."""
    out = []
    for t in sorted(ends):
        if out and t - out[-1][1] < PASS_GAP:
            out[-1][1] = t
        else:
            out.append([t - FIRST_BACKUP, t])
    return out


def latencies(calls, windows):
    """p50, p95 and p99 in ms: of all calls, and of those within and without a backup pass."""
    during = lambda c: any(a <= (c[0] + c[1] / 1000) / 1000 and c[0] / 1000 <= b for a, b in windows)  # noqa: E731
    parts = {"all": calls, "in a pass": [c for c in calls if during(c)], "between passes": [c for c in calls if not during(c)]}
    out = {}
    for name, part in parts.items():
        ordered = sorted(c[1] for c in part)
        out |= {f"write p{p}, {name}: ms": pct(ordered, p / 100) for p in (50, 95, 99)}
    out["writes in a pass: %"] = 100 * len(parts["in a pass"]) / max(1, len(calls))
    return out


class OtherLeads(Exception):
    """The apps' leads are not spread as the shape has them."""


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--shape", choices=SHAPES, required=True)
    ap.add_argument("--pairs", type=int, default=5)
    ap.add_argument("--secs", type=int, default=480)
    a = ap.parse_args()
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "crates/node/tests/fault"))
    os.environ["ROLLOUT_MOVE_JOBS"] = "1"  # as mdma moves them
    import rollout
    import rv2
    from upgrade_path import TO_RELEASE

    tick, everywhere = os.sysconf("SC_CLK_TCK"), os.sched_getaffinity(0)
    lead_cpu, load_cpu, *other_cpus = threads()

    class Cluster(rollout.Fleet):
        """Each node with its own backup directory, as in production."""

        def backups(self, i):
            return self.workdir / f"backups{i}"

        def args(self, i):
            args = super().args(i)
            args[args.index("--backup-dir") + 1] = str(self.backups(i))
            return args + ["--sys-read-lease-ms", "50", "--metrics-listen", f"127.0.0.1:{self.base_port + METRICS + i}"]

        def pin(self, busiest):
            """Gives each node a thread of its own; its threads to come inherit it."""
            free = list(other_cpus)
            for i in self.members:
                cpu = lead_cpu if i == busiest else free.pop()
                subprocess.run(["taskset", "-apc", str(cpu), str(self.procs[i].pid)], check=True, stdout=subprocess.DEVNULL)

        def used(self):
            """CPU seconds and bytes written to the disk, by node."""
            out = {}
            for i in self.members:
                pid = self.procs[i].pid
                f = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
                io = dict(line.split(": ") for line in Path(f"/proc/{pid}/io").read_text().splitlines())
                out[i] = ((int(f[11]) + int(f[12])) / tick, int(io["write_bytes"]))
            return out

        def asked(self):
            """The requests between nodes by route, and their bytes."""
            routes, size = {}, 0
            for i in self.members:
                with urllib.request.urlopen(f"http://127.0.0.1:{self.base_port + METRICS + i}/metrics", timeout=60) as r:
                    text = r.read().decode()
                for path, n in requests_of(text).items():
                    routes[path] = routes.get(path, 0) + n
                size += sum(map(int, BYTES.findall(text)))
            return routes, size

        def led(self, apps):
            """The node that leads each app, once each has one."""
            for _ in range(120):
                out = {}
                for i in self.members:
                    cursor = None
                    while True:
                        s = self.ops_status(i, timeout=60, cursor=cursor)
                        for g in rv2.items(s, "groups"):
                            term = g["status"]["term"]
                            if g["status"].get("is_leader") and term > out.get(g["app"], (0, -1))[1]:
                                out[g["app"]] = (i, term)
                        cursor = s.get("next")
                        if cursor is None:
                            break
                if all(app in out for app in apps):
                    return {app: out[app] for app in apps}
                time.sleep(1)
            raise AssertionError("an app has no leader")

        def newest(self):
            return {i: newest_in(self.backups(i)) for i in self.members}

        def written_at(self, i, apps):
            """When each of the apps' backups in node `i`'s directory was there."""
            return [f.stat().st_mtime for f in self.backups(i).glob("*/*.snap") if f.parent.name in apps]

    def load(c, apps, led, name, secs, *how):
        """Starts the writes, each app's to the node that leads it."""
        to = [{**app, "url": c.url(led[app["app"]][0])} for app in apps]
        (c.workdir / "load.json").write_text(json.dumps(to))
        out = c.workdir / f"{name}.json"
        cmd = ["taskset", "-c", str(load_cpu), a.bin / "request_latency", "--bench", "--overwrite", "--urls", c.url(c.members[0]),
               "--load", c.workdir / "load.json", "--secs", str(secs), *how, "--out", out]
        return subprocess.Popen(cmd), out

    def taken(proc, out, limit):
        assert proc.wait(limit) == 0, "the load failed"
        return json.loads(out.read_text())

    def one_run(side, secs, full_secs):
        os.sched_setaffinity(0, everywhere)
        by_follower = side == "change"
        work = root / "run"
        shutil.rmtree(work, ignore_errors=True)
        work.mkdir()
        binary = str(a.bin / f"merod-{side}")
        c = Cluster(work, base_port=7600, cluster="bench", binary=binary, meroctl=str(a.bin / "meroctl"), release=TO_RELEASE)
        t = time.monotonic()
        try:
            c.start()
            passkey = work / "passkey.json"
            c.cli(1, "login", "--dev-passkey", str(passkey), "--name", "owner", "--origin", rv2.ORIGIN)
            org = c.cli(1, "org", "create", "bench")["orgId"]
            key = c.cli(1, "account", "api-key", "create", "--label", "bench", "--dev-passkey", str(passkey))["key"]
            subprocess.run([a.bin / "request_latency", "--bench", "--fill", "--urls", c.url(1), "--api-keys", key, "--orgs", org,
                            "--apps", str(APPS), "--at-once", "1", "--bytes", str(STATE_BYTES), "--wasm", a.bin / "kv.wasm",
                            "--out", work / "apps.json"], check=True, timeout=1800)
            apps = json.loads((work / "apps.json").read_text())
            ids = {app["app"] for app in apps}
            filled = time.monotonic() - t
            if a.shape == "one-node":
                rollout.roll_forward(c, binary, TO_RELEASE, [4, 5, 6], log=lambda *_: None)
            led = c.led(ids)
            leads = {i: sum(at == i for at, _ in led.values()) for i in c.members}
            busiest = max(leads, key=lambda i: (leads[i], -i))
            as_wanted = leads[busiest] >= LED_BY_ONE if a.shape == "one-node" else set(leads.values()) == {16, 17}
            if not as_wanted:
                raise OtherLeads(leads)
            rolled = time.monotonic() - t - filled
            while wrong := misplaced(c.newest(), led, ids, by_follower):
                assert time.monotonic() - t < SETTLE_LIMIT, f"{len(wrong)} apps have no newest backup where it belongs"
                time.sleep(2)
            print(f"{side}: filled in {filled:.0f} s, rolled in {rolled:.0f} s, backed up after {time.monotonic() - t:.0f} s, leads {leads}", flush=True)
            c.pin(busiest)
            os.sched_setaffinity(0, {load_cpu})

            steady, out = load(c, apps, led, "steady", LEAD_IN + secs, "--rate", str(WRITES_A_SECOND))
            time.sleep(LEAD_IN)
            began, used, (routes, size) = time.time(), c.used(), c.asked()
            time.sleep(began + secs - 5 - time.time())  # it ends while the load goes on
            ended, used_after, (routes_after, size_after) = time.time(), c.used(), c.asked()
            calls = [x for x in taken(steady, out, 120) if began <= x[0] / 1000 < ended]
            full, out = load(c, apps, led, "full", full_secs, "--writers", str(WRITERS))
            at_full = time.time()
            full_calls = taken(full, out, full_secs + 120)
            now, minutes = c.led(ids), (ended - began) / 60
            time.sleep(PASS_GAP)
            wrong = misplaced(c.newest(), now, ids, by_follower)
            ends = {i: c.written_at(i, ids) for i in c.members}
        finally:
            c.stop()
        counted = {i: [t for t in ts if began <= t < ended] for i, ts in ends.items()}
        per = {i: {"leads": leads[i], "CPU: s a minute": (used_after[i][0] - used[i][0]) / minutes,
                   "written to disk: MiB a minute": (used_after[i][1] - used[i][1]) / MIB / minutes,
                   "backups a minute": len(counted[i]) / minutes} for i in c.members}
        states = APPS * minutes  # each app has a new one for every pass
        requests = less(routes_after, routes)
        windows = passes([t for ts in ends.values() for t in ts])
        busy = per[busiest]
        rest = [per[i] for i in c.members if i != busiest]
        ok, ok_full = ([x for x in part if x[2]] for part in (calls, full_calls))
        figures = {
            "leader, CPU: s a minute": busy["CPU: s a minute"],
            "leader, written to disk: MiB a minute": busy["written to disk: MiB a minute"],
            "a follower, CPU: s a minute": sum(r["CPU: s a minute"] for r in rest) / 2,
            "a follower, written to disk: MiB a minute": sum(r["written to disk: MiB a minute"] for r in rest) / 2,
            "all nodes, CPU: s a minute": sum(p["CPU: s a minute"] for p in per.values()),
            "all nodes, written to disk: MiB a minute": sum(p["written to disk: MiB a minute"] for p in per.values()),
            **latencies(ok, windows),
            "writes taken a second": len(ok) / (ended - began),
            "back to back: writes a second": len(ok_full) / full_secs,
            "back to back: p99 ms": pct(sorted(x[1] for x in ok_full), 0.99),
            "requests for backups: for each new state": sum(n for path, n in requests.items() if path not in ADMITS) / states,
            "requests outside raft: for each new state": sum(requests.values()) / states,
            "bytes between nodes: KiB a minute": (size_after - size) / 1024 / minutes,
            "backups: a minute, all nodes": sum(p["backups a minute"] for p in per.values()),
        }
        return {
            "figures": figures, "nodes": per, "leader": busiest, "routes": requests, "filled": filled, "rolled": rolled,
            "passes": [[round(x - began, 1), round(y - began, 1)] for x, y in windows], "full from": at_full - began,
            "errors": len(calls) + len(full_calls) - len(ok) - len(ok_full),
            "elections": sum(now[app] != led[app] for app in ids), "misplaced": len(wrong),
        }

    def report_of(side, name):
        with open(a.out / f"{side}-{name}.vmstat", "w") as stat:
            watch = subprocess.Popen(["vmstat", "-n", "1"], stdout=stat)
            try:
                for _ in range(BUILDS):
                    try:
                        return one_run(side, a.secs, FULL_SECS) if name else one_run(side, 65, 20)
                    except OtherLeads as e:
                        print(f"pair {name}, {side}: built again, leads {e}", flush=True)
                raise AssertionError(f"{a.shape}: the leads fell otherwise {BUILDS} times")
            finally:
                watch.terminate()
                watch.wait()

    a.out.mkdir(parents=True, exist_ok=True)
    (a.out / "exits.txt").touch()
    root = Path(tempfile.mkdtemp(prefix="backups-", dir=os.environ.get("RUNNER_TEMP")))
    for i in range(a.pairs + 1):  # 0: the warm-up
        for side in ("base", "change") if i % 2 else ("change", "base"):
            report = report_of(side, i)
            if report["elections"] or report["misplaced"]:
                print(f"== pair {i}, {side}, repeated: {json.dumps(report)}", flush=True)
                report = report_of(side, i) | {"repeated": True}
            print(f"== pair {i}, {side}: {json.dumps(report)}", flush=True)
            if i:
                (a.out / f"{side}-{i}.json").write_text(json.dumps(report, indent=1))
    shutil.rmtree(root)


if __name__ == "__main__":
    main()
