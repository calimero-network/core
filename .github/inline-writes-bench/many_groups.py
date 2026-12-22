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


class Caller:
    """Writes to the apps in turn through the running nodes, back to back."""

    def __init__(self, fleet, owner, apps):
        self.stop, self.took, self.errors = threading.Event(), [], 0
        self.thread = threading.Thread(target=self.run, args=(fleet, owner, apps))
        self.thread.start()

    def run(self, fleet, owner, apps):
        n = 0
        while not self.stop.is_set():
            n, t = n + 1, time.time()
            try:
                owner.call(apps[n % len(apps)], "set", {"key": "beside", "value": str(n)}, timeout=20)
                self.took.append(time.time() - t)
            except Exception:  # noqa: BLE001 -- counted
                self.errors += 1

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

        caller = Caller(fleet, owner, apps)
        time.sleep(20)
        report["alone"] = caller.end()
        watch, caller = Sealed(snapshots), Caller(fleet, owner, apps)
        times = []
        for i in fleet.ids:
            t = time.time()
            fleet.restart(i)
            wait(f"node {i} serves", lambda: fleet.app_status(i, first) is not None, 600)
            times.append(round(time.time() - t, 1))
            time.sleep(15)
        report["rollingRestart"] = {**caller.end(), "restartSeconds": times, "sealed": watch.end()}
        fleet.join(4, binary, "2.3.1000")
        watch, caller = Sealed([*snapshots, fleet.dir(4) / "snapshots"]), Caller(fleet, owner, apps)
        t = time.time()
        with ThreadPoolExecutor(8) as pool:
            list(pool.map(lambda a: rollout._move(fleet, a, [2, 3, 4], print), apps[:MOVED]))
        report["replacement"] = {**caller.end(), "secondsToMove": round(time.time() - t, 1), "sealed": watch.end()}
    finally:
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
