"""Measures the nodes' own backup passes over many apps on three merod processes, base against change.

    drive.py --bin DIR --out DIR --shape SHAPE [--pairs 5] [--secs 600]

DIR holds merod-base, merod-change, meroctl, request_latency and kv.wasm. Writes one report and
one vmstat for each run, as `compare.py` reads them, and `switch.json` once.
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
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

APPS = 1000
STATE_BYTES = 64 << 10
WRITTEN_APPS = {"quiet": 0, "few-active": 50}  # each gets one small write a minute
APPS_PER_OWNER = 90
QUIET_FOR = 120  # seconds without a new backup, after which a cluster is settled
SETTLE_LIMIT = 1800
SAMPLE_EVERY = 10
PASS = 70  # seconds in which every node ends a pass
WRITER_DOWN = 180
MIB = 1 << 20
SNAPSHOT = re.compile(r"^(\d{20})\..*\.snap$")
REQUESTS = re.compile(r'^http_requests_total\{method="[^"]*",path="([^"]*)",status="[^"]*",group="([^"]*)"\} (\d+)', re.M)
BYTES = re.compile(r'^calimero_http_(?:request|response)_bytes_total\{group="internal"\} (\d+)', re.M)


def newest_in(directory):
    """The log index of each app's newest backup in one node's directory."""
    out = {}
    for f in directory.glob("*/*.snap"):
        if found := SNAPSHOT.match(f.name):
            app = f.parent.name
            out[app] = max(out.get(app, -1), int(found[1]))
    return out


def misplaced(newest, led, apps, by_follower):
    """The apps whose newest backup is not where the side under test keeps it: in the directory of
    a node that does not lead the app (`by_follower`), or of its leader; `None`: in any."""
    wrong = []
    for app in apps:
        at = {i: n[app] for i, n in newest.items() if app in n}
        holders = {i for i, index in at.items() if index == max(at.values())}
        good = holders if by_follower is None else {i for i in holders if (i != led[app][0]) == by_follower}
        if not good:
            wrong.append(app)
    return wrong


def requests_of(text):
    """The requests between nodes so far, by route, without those of raft."""
    out = {}
    for path, group, n in REQUESTS.findall(text):
        if path.startswith("/internal/") and group != "raft":
            out[path] = out.get(path, 0) + int(n)
    return out


def less(after, before):
    return {k: n - before.get(k, 0) for k, n in after.items() if n != before.get(k, 0)}


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--bin", type=Path, required=True)
    ap.add_argument("--out", type=Path, required=True)
    ap.add_argument("--shape", choices=WRITTEN_APPS, required=True)
    ap.add_argument("--pairs", type=int, default=5)
    ap.add_argument("--secs", type=int, default=600)
    a = ap.parse_args()
    os.environ["RV2_MEROD"] = str(a.bin / "merod-base")
    os.environ["RV2_MEROCTL"] = str(a.bin / "meroctl")
    sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "crates/node/tests/fault"))
    import rv2

    tick = os.sysconf("SC_CLK_TCK")

    class Cluster(rv2.Cluster):
        """Each node with its own backup directory, as in production."""

        def backups(self, i):
            return self.workdir / f"backups{i}"

        def args(self, i):
            args = super().args(i)
            args[args.index("--backup-dir") + 1] = str(self.backups(i))
            return args + ["--sys-read-lease-ms", "50", "--metrics-listen", f"127.0.0.1:{self.base_port + 50 + i}"]

        def used(self):
            """CPU seconds and bytes written to the disk by the nodes that run."""
            cpu = wrote = 0
            for p in filter(None, self.procs.values()):
                f = Path(f"/proc/{p.pid}/stat").read_text().rsplit(") ", 1)[1].split()
                cpu += (int(f[11]) + int(f[12])) / tick
                io = dict(line.split(": ") for line in Path(f"/proc/{p.pid}/io").read_text().splitlines())
                wrote += int(io["write_bytes"])
            return cpu, wrote

        def asked(self):
            """The requests between nodes by route, and their bytes."""
            routes, size = {}, 0
            for i in self.running():
                with urllib.request.urlopen(f"http://127.0.0.1:{self.base_port + 50 + i}/metrics", timeout=60) as r:
                    text = r.read().decode()
                for path, n in requests_of(text).items():
                    routes[path] = routes.get(path, 0) + n
                size += sum(map(int, BYTES.findall(text)))
            return routes, size

        def led(self):
            """The node that leads each app, and its term."""
            out = {}
            for i in self.running():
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
            return out

        def version(self):
            placement = rv2.http("GET", self.url(1) + "ops/placement", None,
                                 {"authorization": f"Bearer {self.ops_token}"}, 60)
            return placement["clusterVersion"]

        def newest(self):
            return {i: newest_in(self.backups(i)) for i in self.ids}

        def snapshots(self, apps):
            """The apps' backups; the organizations' and the system's go on by themselves."""
            return {f for i in self.ids for f in self.backups(i).glob("*/*.snap") if f.parent.name in apps}

        def backups_mib(self):
            files = (f for i in self.ids for f in self.backups(i).rglob("*"))
            return sum(f.stat().st_size for f in files if f.is_file()) / MIB

        def peak_mib(self):
            status = (Path(f"/proc/{p.pid}/status").read_text() for p in filter(None, self.procs.values()))
            return max(int(re.search(r"VmHWM:\s+(\d+)", s)[1]) for s in status) / 1024

    def leaders(c, apps):
        deadline = time.monotonic() + 300
        while True:
            led = c.led()
            if all(app in led for app in apps):
                return led
            assert time.monotonic() < deadline, f"{sum(app not in led for app in apps)} apps have no leader"
            time.sleep(1)

    def settle(c, apps, by_follower):
        """Waits until every app's newest backup is where it belongs and no new one comes. Answers
        what that took."""
        start = last = time.monotonic()
        (_, wrote), (routes, _) = c.used(), c.asked()
        before, had, fastest = wrote, c.snapshots(apps), 0
        first = set(had)
        while True:
            time.sleep(SAMPLE_EVERY)
            now, now_wrote, has = time.monotonic(), c.used()[1], c.snapshots(apps)
            fastest = max(fastest, now_wrote - before)
            before = now_wrote
            if has != had:
                had, last = has, now
            if now - last >= QUIET_FOR:
                wrong = misplaced(c.newest(), leaders(c, apps), apps, by_follower)
                if not wrong:
                    break
                assert now - start < SETTLE_LIMIT, f"{len(wrong)} apps have no newest backup where it belongs"
            assert now - start < SETTLE_LIMIT, "new backups go on"
        return {
            "seconds until the last new backup": last - start,
            "MiB written": (before - wrote) / MIB,
            "most MiB/s in 10 s": fastest / MIB / SAMPLE_EVERY,
            "new backups": len(had - first),
            "requests outside raft": sum(less(c.asked()[0], routes).values()),
        }

    def write_steadily(c, apps, led, until, errors):
        """One write a minute to each of `apps`, spread over the minute. Answers how many were taken."""
        def one(app, n):
            for _ in range(2):  # the second time from the leader as it is now
                try:
                    node = led[app["app"]][0]
                    rv2.Client(c, app["app"], app["key"]).call(node, "set", {"key": "n", "value": str(n)})
                    return True
                except Exception as e:
                    print(f"a write failed: {e}", flush=True)
                    led.update(c.led())
            errors.append(app["app"])
            return False

        writes, start, n = [], time.monotonic(), 0
        with ThreadPoolExecutor(8) as pool:
            while start + n * 60 / len(apps) < until:
                time.sleep(max(0, start + n * 60 / len(apps) - time.monotonic()))
                writes.append(pool.submit(one, apps[n % len(apps)], n))
                n += 1
        return sum(w.result() for w in writes)

    def fill(side):
        """A cluster of `side`, with its cluster version, filled and stopped. Answers its directory."""
        work = root / f"filled-{side}"
        c = Cluster(work, cluster="bench", binary=str(a.bin / f"merod-{side}"))
        work.mkdir()
        c.start()
        keys, orgs = [], []
        for n in range(-(-APPS // APPS_PER_OWNER)):
            home, passkey = work / f"cfg{n}", work / f"passkey{n}.json"
            c.cli(1, "login", "--dev-passkey", str(passkey), "--name", f"owner{n}", "--origin", rv2.ORIGIN, home=home)
            orgs.append(c.cli(1, "org", "create", f"bench{n}", home=home)["orgId"])
            keys.append(c.cli(1, "account", "api-key", "create", "--label", "bench", "--dev-passkey", str(passkey), home=home)["key"])
        t = time.monotonic()
        subprocess.run([a.bin / "request_latency", "--bench", "--fill", "--urls", c.url(1), "--api-keys", ",".join(keys),
                        "--orgs", ",".join(orgs), "--apps", str(APPS), "--bytes", str(STATE_BYTES),
                        "--wasm", a.bin / "kv.wasm", "--out", work / "apps.json"], check=True, timeout=3600)
        print(f"{side}: filled {APPS} apps in {time.monotonic() - t:.0f} s, cluster version {c.version()}", flush=True)
        c.stop()
        for i in c.ids:
            shutil.rmtree(c.backups(i), ignore_errors=True)
        return work

    def started(side):
        """A cluster of `side` on a copy of its data, with empty backup directories."""
        work = root / "run"
        shutil.rmtree(work, ignore_errors=True)
        subprocess.run(["cp", "-a", root / f"filled-{side}", work], check=True)
        c = Cluster(work, cluster="bench", binary=str(a.bin / f"merod-{side}"))
        c.start(timeout=300)
        return c, json.loads((work / "apps.json").read_text())

    def one_run(side):
        by_follower = side == "change"
        c, apps = started(side)
        ids = dict.fromkeys(app["app"] for app in apps)
        first = settle(c, ids, by_follower)
        led, had = leaders(c, ids), c.snapshots(ids)
        version, errors, writes = c.version(), [], 0
        (cpu, wrote), (routes, size), start = c.used(), c.asked(), time.monotonic()
        if active := WRITTEN_APPS[a.shape]:
            writes = write_steadily(c, apps[:active], dict(led), start + a.secs, errors)
        time.sleep(max(0, start + a.secs - time.monotonic()))
        minutes = (time.monotonic() - start) / 60
        (cpu_after, wrote_after), (routes_after, size_after) = c.used(), c.asked()
        routes = less(routes_after, routes)
        figures = {
            "new backups": len(c.snapshots(ids) - had),
            "written to disk: MiB a minute": (wrote_after - wrote) / MIB / minutes,
            "backup directories at the end: MiB": c.backups_mib(),
            "CPU: s a minute": (cpu_after - cpu) / minutes,
            "requests outside raft: a minute": sum(routes.values()) / minutes,
        }
        if active:
            figures["requests outside raft: for each new state"] = sum(routes.values()) / writes
        figures["bytes between nodes: KiB a minute"] = (size_after - size) / 1024 / minutes
        figures["peak memory of a node: MiB"] = c.peak_mib()
        figures |= {f"first backups: {name}": n for name, n in first.items()}
        now = leaders(c, ids)
        if active:
            time.sleep(PASS)
        wrong = misplaced(c.newest(), now, ids, by_follower)
        c.stop()
        return {
            "figures": figures, "errors": len(errors), "routes": routes, "clusterVersion": version,
            "elections": sum(now[app] != led[app] for app in ids), "misplaced": len(wrong),
        }

    def at_rest(c, apps):
        newest, mib = c.newest(), c.backups_mib()
        return {
            "backup directories: MiB": mib,
            "for each app: KiB": mib * 1024 / len(apps),
            "for each app: nodes with a backup": sum(app in n for n in newest.values() for app in apps) / len(apps),
            "for each app: backups": len(c.snapshots(apps)) / len(apps),
        }

    def absence(c, apps, by_follower):
        """The node away for three minutes that wrote the most of the newest backups. Which apps got
        new backups by what it was to them, how often each app's leader changed, and at what
        indexes."""
        led, newest, had = leaders(c, apps), c.newest(), c.snapshots(apps)
        wrote = {i: {app for app in apps if newest[i].get(app, -1) == max(n.get(app, -1) for n in newest.values())
                     and (led[app][0] == i) != by_follower} for i in c.ids}
        away = max(c.ids, key=lambda i: len(wrote[i]))
        part = {app: "led by it" if led[app][0] == away else "backed up by it" if app in wrote[away] else "neither"
                for app in apps}

        def new_since(before, then):
            now, new, moved = c.snapshots(apps), {}, {}
            for f in now - before:
                on = next(i for i in c.ids if f.is_relative_to(c.backups(i)))
                kind = f"{part[f.parent.name]}, on {'it' if on == away else 'another'}"
                new[kind] = new.get(kind, 0) + 1
            leaders_now = leaders(c, apps)
            for app in apps:
                if leaders_now[app][1] != then[app][1]:
                    moved[part[app]] = moved.get(part[app], 0) + 1
            return now, leaders_now, {"new backups": dict(sorted(new.items())), "apps with a new term": moved}

        out = {"apps": {p: list(part.values()).count(p) for p in sorted(set(part.values()))}}
        c.kill(away)
        time.sleep(WRITER_DOWN)
        had, led, out["while it was away"] = new_since(had, led)
        c.start_node(away)
        out |= settle(c, apps, None) | at_rest(c, apps)
        _, _, out["once it was back"] = new_since(had, led)
        return out

    def switch():
        """A cluster of the base that goes over to the change with its backups, and on either side a
        node away for three minutes. Told, not judged."""
        out = {}

        def told(name, what):
            out[name] = what
            print(f"== {name}: {json.dumps(what)}", flush=True)
            (a.out / "switch.json").write_text(json.dumps(out, indent=1))

        def ids_of(apps):
            return dict.fromkeys(app["app"] for app in apps)

        c, apps = started("base")
        ids = ids_of(apps)
        told("base", settle(c, ids, False) | at_rest(c, ids))
        told("base, a node away for 3 minutes", absence(c, ids, False))
        c.stop()
        c, _ = started("base")
        settle(c, ids, False)
        version = c.version()
        c.stop()
        c.binaries = {i: str(a.bin / "merod-change") for i in c.ids}
        c.start(timeout=300)
        # The leader's backup of before counts until the app changes.
        told("switched", settle(c, ids, None) | at_rest(c, ids))
        told("cluster version", [version, c.version()])
        c.stop()
        c, apps = started("change")
        ids = ids_of(apps)
        settle(c, ids, True)
        told("change, a node away for 3 minutes", absence(c, ids, True))
        c.stop()

    def report_of(side, name):
        with open(a.out / f"{side}-{name}.vmstat", "w") as stat:
            watch = subprocess.Popen(["vmstat", "-n", "1"], stdout=stat)
            try:
                return one_run(side)
            finally:
                watch.terminate()
                watch.wait()

    a.out.mkdir(parents=True, exist_ok=True)
    (a.out / "exits.txt").touch()
    root = Path(tempfile.mkdtemp(prefix="backups-", dir=os.environ.get("RUNNER_TEMP")))
    for side in ("base", "change"):
        fill(side)
    for i in range(a.pairs + 1 if a.pairs else 0):  # 0: the warm-up
        for side in ("base", "change") if i % 2 else ("change", "base"):
            report = report_of(side, i)
            if report["elections"] or report["misplaced"]:
                print(f"== pair {i}, {side}, repeated: {json.dumps(report)}", flush=True)
                report = report_of(side, i) | {"repeated": True}
            print(f"== pair {i}, {side}: {json.dumps(report)}", flush=True)
            if i:
                (a.out / f"{side}-{i}.json").write_text(json.dumps(report, indent=1))
    if a.shape == "quiet":
        switch()
    shutil.rmtree(root)


if __name__ == "__main__":
    main()
