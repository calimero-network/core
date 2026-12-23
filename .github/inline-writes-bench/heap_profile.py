"""What fills a node's heap while its peers restart:
heap_profile.py MEROD MEROCTL KV_MPK APPS MODE(glibc|jemalloc|profiled) LIBS_DIR OUT_DIR

Three merods with APPS idle apps. Nodes 1 and 2 restart, node 3 runs on for ten minutes and
restarts then. Everything is taken of node 3, at four points: before the restarts, at its peak
(the most live bytes from the first restart until a minute after the second), one minute after
the second restart, and ten minutes after it. The last two tell memory still in use from memory
that is only slow to go back.

Written before the first run:
- node 3 grows if its resident memory at the peak is 100 MB or more above the point before;
- a call site is the innermost frame of an allocation that is not the allocator, Rust's or C++'s
  standard library, or a container or buffer crate (heap_sites.py lists them);
- the cause is found if at most five call sites hold half or more of the rise in live bytes from
  before to the peak, and live bytes rose by at least half of what resident memory rose. If live
  bytes rose by less, the allocator holds the memory, not the program;
- `glibc` and `jemalloc` run the same without a profile. If node 3 grows by less than half as much
  with jemalloc as with glibc, that is reported as its own finding;
- the profiler's cost is `profiled` against `jemalloc`: CPU seconds, resident memory, calls.

All results go to OUT_DIR, which is encrypted before it is uploaded. This prints progress only.
"""

import collections
import json
import os
import re
import shutil
import sys
import tarfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import many_groups as mg  # noqa: E402
from many_groups import Caller, Nodes, held, rv2, suite, wait  # noqa: E402

WATCHED = 3
STATES = {1: "ESTABLISHED", 2: "SYN_SENT", 3: "SYN_RECV", 4: "FIN_WAIT1", 5: "FIN_WAIT2", 6: "TIME_WAIT", 7: "CLOSE",
          8: "CLOSE_WAIT", 9: "LAST_ACK", 10: "LISTEN", 11: "CLOSING"}


def tcp():
    """Every TCP socket of the machine: inode, local port, remote port, state."""
    for name in ("tcp", "tcp6"):
        for ln in Path(f"/proc/net/{name}").read_text().splitlines()[1:]:
            f = ln.split()
            yield f[9], int(f[1].rsplit(":", 1)[1], 16), int(f[2].rsplit(":", 1)[1], 16), STATES.get(int(f[3], 16), f[3])


def owned(pid):
    out = set()
    for fd in Path(f"/proc/{pid}/fd").glob("*"):
        try:
            if m := re.match(r"socket:\[(\d+)\]", os.readlink(fd)):
                out.add(m[1])
        except OSError:  # closed meanwhile
            pass
    return out


def connections(fleet):
    """The watched node's sockets by peer, direction and state."""
    listens = {fleet.base_port + i: f"node {i}" for i in fleet.ids}
    rows, inodes = list(tcp()), {i: owned(fleet.procs[i].pid) for i in fleet.running()}
    # The node a dialled end belongs to, by the port it dialled from.
    dialler = {local: f"node {i}" for ino, local, _, _ in rows for i in inodes if ino in inodes[i] and local not in listens}
    mine, seen, out = inodes.get(WATCHED, set()), 0, collections.Counter()
    for ino, local, remote, state in rows:
        if ino not in mine:
            continue
        seen += 1
        if state == "LISTEN":
            out["listening"] += 1
        elif local in listens:
            out[f"accepted from {dialler.get(remote, 'a client or a closed end')}, {state}"] += 1
        else:
            out[f"dialled to {listens.get(remote, 'another')}, {state}"] += 1
    return {"sockets": len(mine), "not TCP": len(mine) - seen, "by": dict(out)}


def cpu(pid):
    stat = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    return (int(stat[11]) + int(stat[12])) / 100


class Watch:
    """The watched node every 5 s: its memory, its connections and, with the profiler, its heap."""

    def __init__(self, fleet, ask, out):
        self.fleet, self.ask, self.out, self.rows, self.stop = fleet, ask, out, [], threading.Event()
        self.pid = fleet.procs[WATCHED].pid
        self.lock = threading.Lock()
        self.thread = threading.Thread(target=self.run)
        self.thread.start()

    def run(self):
        while not self.stop.is_set():
            began = time.time()
            try:
                self.take()
            except (OSError, AttributeError) as e:  # a peer restarts meanwhile
                self.rows.append({"at": began, "error": str(e)})
            self.stop.wait(max(0, began + 5 - time.time()))

    def take(self):
        with self.lock:
            row = {"at": time.time(), "cpuSeconds": cpu(self.pid)}
            row["memoryMB"] = {k: round(v, 1) for k, v in held(Path(f"/proc/{self.pid}/smaps").read_text()).items()}
            row["residentMB"] = round(sum(row["memoryMB"].values()), 1)
            row["connections"] = connections(self.fleet)
            if self.ask:
                to = self.out / f"dump-{len(self.rows):04}"
                tmp = self.ask.with_suffix(".tmp")
                tmp.write_text(str(to))
                tmp.rename(self.ask)
                totals = Path(f"{to}.totals")
                for _ in range(300):
                    if totals.exists():
                        break
                    time.sleep(0.1)
                row |= {"heap": json.loads(totals.read_text()), "dump": to.name}
            self.rows.append(row)

    def end(self):
        self.stop.set()
        self.thread.join()


def main():
    merod, meroctl, mpk, count, mode, libs, out = sys.argv[1:]
    out, libs, count = Path(out).resolve(), Path(libs).resolve(), int(count)
    out.mkdir(parents=True)
    work = Path(os.environ["RUNNER_TEMP"]) / "nodes"
    work.mkdir()
    with tarfile.open(mpk) as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (work / "kv.wasm").write_bytes(tar.extractfile(name).read())
    fleet = Nodes(work, base_port=7870, cluster="many-groups", binary=merod, meroctl=meroctl, release="2.3.1000")
    ask = work / "ask" if mode == "profiled" else None
    for i in fleet.ids:
        if mode != "glibc":
            fleet.node_env[i] = {"LD_PRELOAD": f"{libs}/libjemalloc.so.2:{libs}/heap_dump.so",
                                 "MALLOC_CONF": f"prof:{'true' if ask else 'false'},lg_prof_sample:18"}
        if ask and i == WATCHED:
            fleet.node_env[i]["HEAP_ASK"] = str(ask)
    marks, report, watch = {}, {"apps": count, "mode": mode}, None

    def say(what):
        marks[what] = time.time()
        print(what, flush=True)

    try:
        fleet.start()
        pid = fleet.procs[WATCHED].pid
        report["limits"] = Path(f"/proc/{pid}/limits").read_text()
        report["allocator"] = [ln.split()[-1] for ln in Path(f"/proc/{pid}/maps").read_text().splitlines() if "jemalloc" in ln][:1]
        assert bool(report["allocator"]) == (mode != "glibc"), report["allocator"]
        owner = suite.Account(fleet, "olga", 0).sign_up()
        fleet.operate("set-quotas", json.dumps({"maxAppsPerAccount": count + 10}))
        key = fleet.operate("recovery-keygen", "--out", str(work / "recovery.key"))
        public = next(v for v in key.values() if re.fullmatch(r"[0-9a-f]{64}", str(v)))
        fleet.operate("backup-key", "--public-key", public)
        first = owner.deploy(work / "kv.wasm", "app-0")
        head = {"authorization": f"Bearer {owner.key}"}
        bundle = rv2.http("GET", fleet.url(1) + f"apps/{first}", headers=head)["bundle"]

        def again(what):
            for attempt in range(60):
                try:
                    return what()
                except Exception:  # noqa: BLE001 -- a loaded node or an app still electing
                    if attempt == 59:
                        raise
                    time.sleep(1)

        def make(n):
            app = again(lambda: rv2.http("POST", fleet.url(n % 3 + 1) + "apps", {"name": f"app-{n}", "bundle": bundle}, head, 60)["appId"])
            again(lambda: owner.call(app, "set", {"key": "first", "value": f"app {n}"}, timeout=20))
            return app

        say("making the apps")
        with ThreadPoolExecutor(16) as pool:
            apps = [first, *pool.map(make, range(1, count))]
        say("settling")
        time.sleep(120)
        watch = Watch(fleet, ask, out)
        say("before")
        caller = Caller(fleet, owner, apps)
        time.sleep(60)
        report["callsBefore"] = caller.end()
        watch.take()
        caller = Caller(fleet, owner, apps)
        for i in (1, 2):
            say(f"node {i} restarts")
            fleet.restart(i)
            wait(f"node {i} serves", lambda i=i: fleet.app_status(i, first) is not None, 600)
            time.sleep(15)
        report["callsInRestart"] = caller.end()
        say("both are back")
        time.sleep(60)
        say("one minute after")
        time.sleep(540)
        say("ten minutes after")
        time.sleep(10)
        watch.end()
        caller = Caller(fleet, owner, apps)
        say("node 3 restarts")
        fleet.restart(3)
        wait("node 3 serves", lambda: fleet.app_status(3, first) is not None, 600)
        report["callsInItsOwnRestart"] = caller.end()
        after = held(Path(f"/proc/{fleet.procs[WATCHED].pid}/smaps").read_text())
        report["residentMBAfterItsOwnRestart"] = round(sum(after.values()), 1)
        say("done")
    finally:
        if watch:
            watch.end()
        fleet.stop()
        rows = watch.rows if watch else []
        (out / "report.json").write_text(json.dumps({**report, "marks": marks, "rows": rows}, indent=1))
        for log in work.glob("node*.log"):
            shutil.copy(log, out)

    full = [r for r in rows if "residentMB" in r]
    weight = (lambda r: r["heap"]["allocated"]) if ask else (lambda r: r["residentMB"])
    points = {"before": max((r for r in full if r["at"] < marks["node 1 restarts"]), key=lambda r: r["at"]),
              "peak": max((r for r in full if marks["node 1 restarts"] <= r["at"] < marks["one minute after"]), key=weight),
              "one minute after": min((r for r in full if r["at"] >= marks["one minute after"]), key=lambda r: r["at"]),
              "ten minutes after": min((r for r in full if r["at"] >= marks["ten minutes after"]), key=lambda r: r["at"])}
    (out / "points.json").write_text(json.dumps(points, indent=1))
    kept = {r.get("dump") for r in points.values()}
    for dump in out.glob("dump-*"):
        if dump.name.split(".")[0] not in kept:
            dump.unlink()


if __name__ == "__main__":
    main()
