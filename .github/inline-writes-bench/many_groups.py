"""Many idle apps with backups and the recovery disk on, on each side of a change:
many_groups.py BASE_MEROD PR_MEROD MEROCTL KV_MPK APPS IDLE_S FIRST(base|pr) OUT_DIR

Three merod processes with `--backup-dir` and `--recovery-dir`. For each side: APPS apps are made
and written to once; once two recovery passes have gone by, the cluster is left alone for IDLE_S.
Then one caller writes to one app in turn while each node restarts, and while a fourth node joins
and takes 50 apps from the first.

The rule, written before the first run, on two of three machines: in the idle time the change may
not write more than 3 % more to disk, use more than 3 % more CPU, or add more files to the backup
directory than the base. What must improve: snapshot files on the followers' disks.
Reported, not judged: memory a node takes before the apps and after the idle time, so per idle
app; snapshot files made (all, and the most for one group), and the latencies.

From one minute before the rolling restart to one minute after the replacement, on both sides:
- every 5 s, each node's memory by what holds it: RocksDB's block cache, memtables and table
  readers as the node reports them, and from /proc glibc's heaps, mapped files and the rest;
- every 2 s, which node leads each app. An app's time without a leader is the time between the
  last answer that showed one and the next, so a gap below 3 s cannot be told from none.
  The change makes a leader change slower if the p99 of those gaps is 1 s and 10 % longer in
  the same direction on all three machines; else nothing is said about it;
- every failed call: when, which app, the error, and whether that app had no leader then.
"""

import collections
import json
import re
import shutil
import subprocess
import sys
import tarfile
import threading
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / "crates/node/tests/fault"))
sys.path.insert(0, str(HERE))
import rollout  # noqa: E402
import rv2  # noqa: E402
import suite  # noqa: E402
from catch_up import disk, pct  # noqa: E402
from rollout import Fleet, wait  # noqa: E402

RECOVERY_PASS_S = 300
MOVED = 50


class Nodes(Fleet):
    def args(self, i):
        return super().args(i) + ["--app-upgrades", "operator", "--recovery-dir", str(self.workdir / f"recovery{i}")]


class Sealed:
    """The snapshot files made, by `inotifywait` (none where it is not installed)."""

    def __init__(self, dirs):
        self.seen, self.proc = [], None
        if shutil.which("inotifywait"):
            self.proc = subprocess.Popen(["inotifywait", "-m", "-q", "-e", "create", "--format", "%f", *map(str, dirs)],
                                         stdout=subprocess.PIPE, text=True)
            threading.Thread(target=lambda: self.seen.extend(ln.strip() for ln in self.proc.stdout), daemon=True).start()
            time.sleep(2)

    def end(self):
        if not self.proc:
            return None
        self.proc.terminate()
        self.proc.wait()
        groups = collections.Counter(m[1] for f in self.seen if (m := re.match(r"g(\d+)-", f)))
        return {"files": sum(groups.values()), "mostForOneGroup": max(groups.values(), default=0)}


def spent(fleet):
    """CPU seconds and bytes the nodes had written to disk (Linux only)."""
    cpu = wrote = 0
    for i in fleet.running():
        proc = Path(f"/proc/{fleet.procs[i].pid}")
        if not proc.exists():
            return {"cpuSeconds": 0, "writtenMB": 0}
        stat = (proc / "stat").read_text().rsplit(") ", 1)[1].split()
        cpu += (int(stat[11]) + int(stat[12])) / 100
        wrote += int(re.search(r"^write_bytes: (\d+)", (proc / "io").read_text(), re.M)[1])
    return {"cpuSeconds": cpu, "writtenMB": wrote / 1e6}


def memory(fleet):
    """Each node's resident memory in MB (Linux only)."""
    out = []
    for i in sorted(fleet.running()):
        status = Path(f"/proc/{fleet.procs[i].pid}/status")
        rss = re.search(r"^VmRSS:\s+(\d+)", status.read_text(), re.M) if status.exists() else None
        out.append(round(int(rss[1]) / 1024) if rss else 0)
    return out


def files(path):
    return sum(1 for p in Path(path).rglob("*") if p.is_file())


def held(smaps):
    """What a process's resident memory is, in MB, from its mappings (Linux only)."""
    out, kind = collections.Counter(), None
    for ln in smaps.splitlines():
        if m := re.match(r"([0-9a-f]+)-([0-9a-f]+) (\S+) \S+ \S+ (\d+)\s*(.*)", ln):
            # A heap glibc makes for a thread starts at a multiple of 64 MiB and is at most that long.
            start, size = int(m[1], 16), int(m[2], 16) - int(m[1], 16)
            kind = ("glibc heaps" if m[5] == "[heap]" or (m[4] == "0" and start % (64 << 20) == 0 and size <= 64 << 20)
                    else "files" if m[4] != "0" else "other mappings")
        elif ln.startswith("Rss:"):
            out[kind] += int(ln.split()[1]) / 1024
    return out


def numbers(fleet, apps):
    """Each group's number to its app: the metrics show only numbers."""
    out, cursor = {}, None
    while True:
        page = fleet.ops_status(1, timeout=30, cursor=cursor)
        out |= {str(g["status"]["group"]): g["app"] for g in rv2.items(page, "groups") if g["app"] in apps}
        if (cursor := page.get("next")) is None:
            assert len(out) == len(apps), (len(out), len(apps))
            return out


DB = {"calimero_db_block_cache_bytes": "block cache", "calimero_db_memtable_bytes": "memtables",
      "calimero_db_table_readers_bytes": "table readers"}


class Look:
    """Each node's memory every 5 s and each app's leader every 2 s, until `end`."""

    def __init__(self, fleet, apps, out):
        self.fleet, self.apps, self.out = fleet, numbers(fleet, set(apps)), out
        self.stop, self.memory, self.seen, self.gaps, self.marks = threading.Event(), [], {}, [], {}
        self.threads = [threading.Thread(target=self.leaders), threading.Thread(target=self.sizes)]
        for t in self.threads:
            t.start()

    def ask(self, i):
        req = urllib.request.Request(self.fleet.url(i) + "ops/metrics", headers={"authorization": f"Bearer {self.fleet.ops_token}"})
        try:
            with urllib.request.urlopen(req, timeout=5) as r:
                return r.read().decode()
        except Exception:  # noqa: BLE001 -- a node that restarts
            return ""

    def leaders(self):
        with ThreadPoolExecutor(4) as pool:
            while not self.stop.is_set():
                began = time.time()
                led = {a for text in pool.map(self.ask, self.fleet.running())
                       for g in re.findall(r'^calimero_group_leader\{group="(\d+)"\} 1$', text, re.M) if (a := self.apps.get(g))}
                now = time.time()
                for a in led:
                    if a in self.seen and now - self.seen[a] > 3:
                        self.gaps.append((a, self.seen[a], now))
                    self.seen[a] = now
                self.stop.wait(max(0, began + 2 - time.time()))

    def sizes(self):
        while not self.stop.is_set():
            began = time.time()
            for i in self.fleet.running():
                try:
                    row = {"node": i, "at": round(began, 1), **{k: round(v) for k, v in held(Path(f"/proc/{self.fleet.procs[i].pid}/smaps").read_text()).items()}}
                except (OSError, AttributeError):  # it restarts
                    continue
                text = self.ask(i)
                for name, label in DB.items():
                    if m := re.search(rf"^{name} (\d+)", text, re.M):
                        row[label] = round(int(m[1]) / 1e6)
                row["quiet groups"] = sum(map(int, re.findall(r"^calimero_raft_quiet_groups\{.*\} (\d+)$", text, re.M)))
                row["terms of all groups"] = sum(map(int, re.findall(r"^calimero_group_term\{.*\} (\d+)$", text, re.M)))
                self.memory.append(row)
            self.stop.wait(max(0, began + 5 - time.time()))

    def mark(self, name):
        self.marks[name] = time.time()

    def without(self, app, at):
        """Whether `app` had no leader at `at`."""
        return any(a == app and f <= at <= t for a, f, t in self.gaps)

    def end(self, failed):
        self.stop.set()
        for t in self.threads:
            t.join()
        never = [a for a in self.apps.values() if self.seen.get(a, 0) < time.time() - 30]
        with open(self.out, "w") as f:
            json.dump({"marks": self.marks, "memory": self.memory, "gaps": self.gaps, "neverAgain": never, "failed": failed}, f)
        total = lambda r: sum(r.get(k, 0) for k in ("glibc heaps", "files", "other mappings"))  # noqa: E731
        spans, names = {}, [*self.marks, "end"]
        for name, until in zip(names, names[1:]):
            lo, hi = self.marks[name], self.marks.get(until, time.time())
            rows = [r for r in self.memory if lo <= r["at"] < hi]
            spans[name] = {f"node {i}": max((r for r in rows if r["node"] == i), key=total)
                           for i in sorted({r["node"] for r in rows})}
        took = [t - f for _, f, t in self.gaps]
        return {"mostMemoryMB": spans, "withoutALeader": {"apps": len({a for a, _, _ in self.gaps}), "gaps": len(took),
                "p50S": round(pct(took, 0.5) / 1000, 1), "p99S": round(pct(took, 0.99) / 1000, 1), "maxS": round(max(took, default=0), 1),
                "stillWithoutOne": len(never)} if took else {"gaps": 0, "stillWithoutOne": len(never)}}


class Caller:
    """Writes to the apps in turn through the running nodes, back to back."""

    def __init__(self, fleet, owner, apps):
        self.stop, self.took, self.errors, self.failed = threading.Event(), [], 0, []
        self.thread = threading.Thread(target=self.run, args=(fleet, owner, apps))
        self.thread.start()

    def run(self, fleet, owner, apps):
        n = 0
        while not self.stop.is_set():
            n, t = n + 1, time.time()
            try:
                owner.call(apps[n % len(apps)], "set", {"key": "beside", "value": str(n)}, timeout=20)
                self.took.append(time.time() - t)
            except Exception as e:  # noqa: BLE001 -- counted
                self.errors += 1
                self.failed.append({"app": apps[n % len(apps)], "from": t, "to": time.time(), "error": f"{type(e).__name__}: {e}"[:400]})

    def end(self):
        self.stop.set()
        self.thread.join()
        return {"writes": len(self.took), "p50Ms": pct(self.took, 0.5), "p99Ms": pct(self.took, 0.99), "errors": self.errors}


def one(binary, meroctl, wasm, count, idle, work):
    work.mkdir()
    fleet = Nodes(work, base_port=7870, cluster="many-groups", binary=binary, meroctl=meroctl, release="2.3.1000")
    report = {}
    try:
        fleet.start()
        owner = suite.Account(fleet, "olga", 0).sign_up()
        fleet.operate("set-quotas", json.dumps({"maxAppsPerAccount": count + 10}))
        key = fleet.operate("recovery-keygen", "--out", str(work / "recovery.key"))
        public = next(v for v in key.values() if re.fullmatch(r"[0-9a-f]{64}", str(v)))
        fleet.operate("backup-key", "--public-key", public)
        first = owner.deploy(wasm, "app-0")
        head = {"authorization": f"Bearer {owner.key}"}
        bundle = rv2.http("GET", fleet.url(1) + f"apps/{first}", headers=head)["bundle"]
        began = time.time()
        report["memoryMB"] = {"oneApp": memory(fleet)}

        def make(n):
            for attempt in range(20):
                try:
                    if n % 250 == 0:
                        print(f"making app {n}, {time.time() - began:.0f} s", flush=True)
                    app = rv2.http("POST", fleet.url(n % 3 + 1) + "apps", {"name": f"app-{n}", "bundle": bundle}, head, 60)["appId"]
                    break
                except Exception:  # noqa: BLE001 -- a loaded node answers 503: again
                    if attempt == 19:
                        raise
                    time.sleep(1)
            for attempt in range(60):
                try:
                    owner.call(app, "set", {"key": "first", "value": f"app {n}"}, timeout=20)
                    return app
                except Exception:  # noqa: BLE001 -- the app is still electing
                    if attempt == 59:
                        raise
                    time.sleep(1)

        with ThreadPoolExecutor(16) as pool:
            apps = [first, *pool.map(make, range(1, count))]
        report["secondsToMake"] = round(time.time() - began)
        time.sleep(min(2 * RECOVERY_PASS_S + 60, 4 * idle))

        backups, snapshots = work / "backups", [fleet.dir(i) / "snapshots" for i in fleet.ids]
        report["atRest"] = {"snapshotFiles": [files(s) for s in snapshots], "snapshotMB": [round(disk(s) / 1e6, 1) for s in snapshots],
                            "nodeMB": [round(disk(fleet.dir(i)) / 1e6, 1) for i in fleet.ids]}
        report["memoryMB"]["allApps"] = memory(fleet)
        watch, was = Sealed(snapshots), spent(fleet)
        backed = files(backups), disk(backups)
        time.sleep(idle)
        now = spent(fleet)
        report["memoryMB"]["afterIdle"] = memory(fleet)
        report["idle"] = {"seconds": idle, "sealed": watch.end(), **{k: round(now[k] - was[k], 1) for k in now},
                          "backupFilesAdded": files(backups) - backed[0], "backupMBAdded": round((disk(backups) - backed[1]) / 1e6, 1)}

        look = Look(fleet, apps, work.parent / f"look-{work.name}.json")
        look.mark("before")
        first_caller = caller = Caller(fleet, owner, apps)
        time.sleep(60)
        report["alone"] = caller.end()
        look.mark("rolling restart")
        watch, caller = Sealed(snapshots), Caller(fleet, owner, apps)
        times = []
        for i in fleet.ids:
            t = time.time()
            fleet.restart(i)
            wait(f"node {i} serves", lambda: fleet.app_status(i, first) is not None, 600)
            times.append(round(time.time() - t, 1))
            time.sleep(15)
        restart_caller = caller
        report["rollingRestart"] = {**caller.end(), "restartSeconds": times, "sealed": watch.end()}
        look.mark("a minute after it")
        time.sleep(60)
        look.mark("replacement")
        fleet.join(4, binary, "2.3.1000")
        watch, caller = Sealed([*snapshots, fleet.dir(4) / "snapshots"]), Caller(fleet, owner, apps)
        t = time.time()
        with ThreadPoolExecutor(8) as pool:
            list(pool.map(lambda a: rollout._move(fleet, a, [2, 3, 4], print), apps[:MOVED]))
        report["replacement"] = {**caller.end(), "secondsToMove": round(time.time() - t, 1), "sealed": watch.end()}
        look.mark("a minute after that")
        time.sleep(60)
        failed = [f for c in (first_caller, restart_caller, caller) for f in c.failed]
        report["look"] = look.end(failed)
        for f in failed:
            print("FAILED CALL", json.dumps({**f, "noLeaderThen": look.without(f["app"], f["from"]) or look.without(f["app"], f["to"])}), flush=True)
    finally:
        if "look" in locals():
            look.stop.set()
        print(work.name, json.dumps(report), flush=True)
        fleet.stop()
    return report


def main():
    base, pr, meroctl, mpk, count, idle, first, out = sys.argv[1:]
    out = Path(out).resolve()
    out.mkdir(parents=True)
    with tarfile.open(mpk) as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (out / "kv.wasm").write_bytes(tar.extractfile(name).read())
    got = {}
    for side in (first, "pr" if first == "base" else "base"):
        got[side] = one({"base": base, "pr": pr}[side], meroctl, out / "kv.wasm", int(count), int(idle), out / side)
        (out / "many-groups.json").write_text(json.dumps(got, indent=1))
        for d in (out / side).iterdir():
            if d.is_dir():
                shutil.rmtree(d)
    print(f"### {count} apps, idle for {idle} s, {first} first\n\n| figure | base | change |\n|---|---|---|")

    def flat(d, at=""):
        for k, v in d.items():
            if isinstance(v, dict):
                yield from flat(v, f"{at}{k}: ")
            else:
                yield at + k, v

    sides = {s: dict(flat(r)) for s, r in got.items()}
    for name in sides["base"]:
        print(f"| {name} | {sides['base'][name]} | {sides['pr'].get(name)} |")


if __name__ == "__main__":
    main()
