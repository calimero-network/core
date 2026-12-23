"""Which memory allocator merod should use:
allocators.py memory|speed LIBS_DIR MACHINE OUT_DIR
allocators.py judge RESULTS_DIR

Three merod processes on one machine. Sides:
  glibc     as today
  arenas2   glibc with MALLOC_ARENA_MAX=2 in the environment
  jemalloc  jemalloc 5.3.0 loaded from outside, default settings (Rust and RocksDB)
  rust      jemalloc compiled in for Rust code alone (tikv-jemallocator), RocksDB on glibc
A small library is loaded into every side; it answers what the allocator holds when asked.

`memory`: each side once, glibc first and last. Three states of 1,000 kv apps:
  1 made at once    16 callers make them back to back, one write each; then 10 minutes of rest
  2 restarted       every node restarts, then 30,000 calls over all apps (4 reads to 1 write),
                    an hour of 8 calls a second put into 3 minutes; then 5 minutes of rest
  3 made slowly     a new cluster: 3 apps at a time, 30 such calls after each batch, a pause of
                    half a second; then 5 minutes of rest
Resident memory at rest is the median of the last 3 minutes, sampled every 5 s, all nodes added.
`speed`: five rounds, each side once in every round, the order rotated and turned round; a new
cluster each time, one app, values of 1 KB, 20 s for each load: 64 writers, 64 readers, 1 writer,
then 16 readers, 16 writers, and 16 writers of 32 keys in one call.

The rule, committed before the first run and never changed after a result was seen.
Question 1, memory:
- memory is judged on states 2 and 3. State 1 is only reported: no customer makes 1,000 apps in
  20 seconds. A machine is steady for a state when its two glibc runs differ by at most 15 % of
  their mean; three steady machines are needed for each state;
- a side saves enough if, in both states, its memory is at least 25 % below the mean of the two
  glibc runs on every steady machine;
- speed: calls/s, p99 and CPU per call of each load against glibc in the same round. A machine is
  steady for a figure when glibc's five runs lie within 15 % of their median (20 % for a p99), and
  is dropped above 2 % CPU steal. Worse: calls/s more than 3 % lower, or p99 or CPU at least 10 %
  higher, in the median and in 4 of 5 rounds. Two machines worse: the side fails. One: open.
  Fewer than three steady machines: no verdict for that figure;
- a side is worth it if it saves enough and does not fail on speed. If arenas2 is worth it, a
  jemalloc side beats it only if it takes at least another 20 % less memory than arenas2 in both
  states on every steady machine: arenas2 is one line in a service file, jemalloc a dependency.
Question 2, speed alone, for the jemalloc sides, on the three loads of 16 clients:
- worth it if, for one figure of one load, the median CPU per call is at least 10 % lower or
  calls/s at least 10 % higher than glibc's on 4 of the steady machines (all of them if there are
  only 3; fewer: no verdict), it does not fail on speed above, and its memory in states 2 and 3 is
  at most 10 % above glibc's on every steady machine (three needed).
"""

import collections
import json
import os
import random
import re
import shutil
import statistics
import subprocess
import sys
import tarfile
import threading
import time
import xml.etree.ElementTree as ET
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import many_groups as mg  # noqa: E402
from many_groups import Nodes, held, rv2, suite, wait  # noqa: E402

SIDES = ("glibc", "arenas2", "jemalloc", "rust")
APPS = int(os.environ.get("BENCH_APPS", 1000))
CALLS = int(os.environ.get("BENCH_CALLS", 30000))
REST = int(os.environ.get("BENCH_REST", 300))
WINDOW = min(180, REST)
SAMPLE = 5
ROUNDS = int(os.environ.get("BENCH_ROUNDS", 5))
LOADS = ("64 writers", "64 readers", "1 writer", "16 readers", "16 writers", "16 writers of 32 keys")
SAVES, STEADY, STEADY_P99, BEATS = 0.75, 0.15, 0.20, 0.80
GAIN, GROWS = 0.10, 1.10
STATES = ("made at once", "restarted", "made slowly")


def cluster(libs, side, work):
    work.mkdir(parents=True)
    binary = libs / ("merod-jemalloc" if side == "rust" else "merod")
    fleet = Nodes(work, base_port=7870, cluster="allocators", binary=str(binary), meroctl=str(libs / "meroctl"), release="2.3.1000")
    preload = [*([libs / "libjemalloc.so.2"] if side == "jemalloc" else []), libs / "alloc_ask.so"]
    for i in fleet.ids:
        fleet.node_env[i] = {"LD_PRELOAD": ":".join(map(str, preload)), "HEAP_ASK": str(work / f"ask{i}"),
                             **({"MALLOC_ARENA_MAX": "2"} if side == "arenas2" else {})}
    fleet.start()
    for i in fleet.ids:
        maps = Path(f"/proc/{fleet.procs[i].pid}/maps").read_text()
        assert ("libjemalloc" in maps) == (side == "jemalloc") and "alloc_ask" in maps, side
    return fleet


def stat(pid):
    """CPU seconds and page faults (minor, major) of a process."""
    f = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    return (int(f[11]) + int(f[12])) / 100, int(f[7]), int(f[9])


def resident(pid):
    status = Path(f"/proc/{pid}/status").read_text()
    return {k: int(re.search(rf"^{k}:\s+(\d+)", status, re.M)[1]) / 1024 for k in ("VmRSS", "RssAnon", "RssFile", "RssShmem")}


class Samples:
    """Every node's resident memory, CPU and page faults, every 5 s."""

    def __init__(self, fleet):
        self.fleet, self.rows, self.stop = fleet, [], threading.Event()
        self.thread = threading.Thread(target=self.run)
        self.thread.start()

    def run(self):
        while not self.stop.wait(SAMPLE):
            row = {"at": time.time(), "nodes": {}}
            for i in self.fleet.ids:
                try:
                    pid = self.fleet.procs[i].pid
                    cpu, minor, major = stat(pid)
                    row["nodes"][i] = {**resident(pid), "cpu": cpu, "minor": minor, "major": major}
                except (OSError, AttributeError, TypeError):  # restarting
                    pass
            self.rows.append(row)

    def end(self):
        self.stop.set()
        self.thread.join()


def ask(fleet, work, i, what=""):
    """What node `i`'s allocator holds, in MB."""
    to, tmp = work / f"heap{i}-{time.time_ns()}", work / "ask.tmp"
    tmp.write_text(f"{what}{to}")
    tmp.rename(work / f"ask{i}")
    wait("the allocator's answer", to.exists, 60)
    out = {k: v if isinstance(v, str) or k == "arenas" else round(v / 2**20, 1) for k, v in json.loads(to.read_text()).items()}
    if Path(f"{to}.arenas").exists():
        out["arenas"] = len(ET.parse(f"{to}.arenas").getroot().findall("heap"))
    return out


def rest(fleet, work, samples, seconds, trim=False):
    """Leave the cluster alone, then read what it holds."""
    began = time.time()
    time.sleep(seconds)
    ended = time.time()
    rows = [r for r in samples.rows if ended - WINDOW <= r["at"] and len(r["nodes"]) == 3]
    sums = [sum(n["VmRSS"] for n in r["nodes"].values()) for r in rows]
    first, last = rows[0]["nodes"], rows[-1]["nodes"]
    secs = rows[-1]["at"] - rows[0]["at"]
    pids = {i: fleet.procs[i].pid for i in fleet.ids}
    out = {"residentMB": round(statistics.median(sums), 1), "lowestMB": round(min(sums), 1), "highestMB": round(max(sums), 1),
           "restedSeconds": round(ended - began),
           "perNodeMB": [round(statistics.median(r["nodes"][i]["VmRSS"] for r in rows)) for i in fleet.ids],
           "anonymousMB": round(sum(n["RssAnon"] for n in last.values()), 1), "filesMB": round(sum(n["RssFile"] for n in last.values()), 1),
           "idleCores": round(sum(last[i]["cpu"] - first[i]["cpu"] for i in last) / secs, 4),
           "minorFaultsPerSecond": round(sum(last[i]["minor"] - first[i]["minor"] for i in last) / secs, 1),
           "majorFaults": sum(n["major"] for n in last.values()),
           "heap": [ask(fleet, work, i) for i in fleet.ids],
           "mappings": [{k: round(v) for k, v in held(Path(f"/proc/{p}/smaps").read_text()).items()} for p in pids.values()],
           "threads": [dict(collections.Counter((Path(t) / "comm").read_text().strip() for t in Path(f"/proc/{p}/task").glob("*"))) for p in pids.values()]}
    if trim:  # how much glibc held only because it had not given it back
        trimmed = [ask(fleet, work, i, "trim ") for i in fleet.ids]
        if trimmed[0]["allocator"] == "glibc":
            out["residentMBAfterTrim"] = round(sum(resident(p)["VmRSS"] for p in pids.values()), 1)
    return out


def again(what):
    for attempt in range(60):
        try:
            return what()
        except Exception:  # noqa: BLE001 -- a loaded node or an app still electing
            if attempt == 59:
                raise
            time.sleep(1)


class Apps:
    """An owner and its kv apps."""

    def __init__(self, fleet, work, wasm):
        self.fleet, self.owner = fleet, suite.Account(fleet, "olga", 0).sign_up()
        fleet.operate("set-quotas", json.dumps({"maxAppsPerAccount": APPS + 10}))
        key = fleet.operate("recovery-keygen", "--out", str(work / "recovery.key"))
        fleet.operate("backup-key", "--public-key", next(v for v in key.values() if re.fullmatch(r"[0-9a-f]{64}", str(v))))
        self.head = {"authorization": f"Bearer {self.owner.key}"}
        self.all = [self.owner.deploy(wasm, "app-0")]
        self.bundle = rv2.http("GET", fleet.url(1) + f"apps/{self.all[0]}", headers=self.head)["bundle"]

    def make(self, n):
        app = again(lambda: rv2.http("POST", self.fleet.url(n % 3 + 1) + "apps", {"name": f"app-{n}", "bundle": self.bundle}, self.head, 60)["appId"])
        again(lambda: self.owner.call(app, "set", {"key": "first", "value": f"app {n}"}, timeout=20))
        return app

    def calls(self, pool, count, seed, seconds=0):
        """`count` calls over every app, 4 reads to 1 write, through all nodes: what became of them."""
        dice = random.Random(seed)
        plan = [(dice.choice(self.all), dice.randrange(5), dice.randrange(50), dice.randrange(3) + 1) for _ in range(count)]
        began = time.time()

        def one(n):
            app, kind, key, node = plan[n]
            time.sleep(max(0, began + seconds * n / count - time.time()))
            try:
                if kind:
                    got = self.owner.view(app, "get", {"key": f"k{key}"}, node=node, timeout=20)
                    return "read" if got["result"] else "read, no such key"
                else:
                    self.owner.call(app, "set", {"key": f"k{key}", "value": "v" * dice.randrange(20, 1000)}, node=node, timeout=20)
                return "written"
            except Exception:  # noqa: BLE001 -- counted
                return "failed"

        return collections.Counter(pool.map(one, range(count)))


def memory(libs, machine, out):
    wasm = kv(libs, out)
    others = SIDES[1:]
    order = ["glibc", *(others[(machine + k) % 3] for k in range(3)), "glibc"]
    report = {"machine": machine, "order": order, "runs": [], **host()}
    for n, side in enumerate(order):
        run, work = {"side": side}, out / f"work-{n}"
        for state in ("made at once", "made slowly"):
            print(f"{side}: {state}", flush=True)
            where = work / state.replace(" ", "-")
            fleet = cluster(libs, side, where)
            samples = Samples(fleet)
            try:
                apps, began = Apps(fleet, where, wasm), time.time()
                with ThreadPoolExecutor(16) as pool:
                    if state == "made at once":
                        apps.all += pool.map(apps.make, range(1, APPS))
                        made = round(time.time() - began)
                        run[state] = {"secondsToMake": made, **rest(fleet, where, samples, 2 * REST, trim=True)}
                        print(f"{side}: restarted", flush=True)
                        for i in fleet.ids:
                            fleet.restart(i)
                            wait(f"node {i} serves", lambda i=i: fleet.app_status(i, apps.all[0]) is not None, 600)
                            time.sleep(10)
                        began = time.time()
                        calls = apps.calls(pool, CALLS, machine, CALLS / 170)
                        took = round(time.time() - began, 1)
                        run["restarted"] = {"calls": calls, "secondsOfCalls": took, **rest(fleet, where, samples, REST)}
                    else:
                        calls = collections.Counter()
                        for first in range(1, APPS, 3):
                            apps.all += pool.map(apps.make, range(first, min(first + 3, APPS)))
                            calls += apps.calls(pool, 30, first)
                            time.sleep(0.5)
                        made = round(time.time() - began)
                        run[state] = {"secondsToMake": made, "calls": calls, **rest(fleet, where, samples, REST)}
            finally:
                samples.end()
                fleet.stop()
            began = samples.rows[0]["at"]
            run.setdefault("curve", {})[state] = [[round(r["at"] - began), round(sum(x["VmRSS"] for x in r["nodes"].values()))]
                                                  for r in samples.rows if len(r["nodes"]) == 3]
            shutil.rmtree(where)
        report["runs"].append(run)
        (out / f"memory-{machine}.json").write_text(json.dumps(report, indent=1))


def speed(libs, machine, out):
    wasm = kv(libs, out)
    report = {"machine": machine, "rounds": [], **host()}
    was = Path("/proc/stat").read_text().split("\n")[0].split()[1:]
    for r in range(ROUNDS):
        k = (r + machine) % len(SIDES)
        order = [*SIDES[k:], *SIDES[:k]][:: 1 if r % 2 else -1]
        got = {}
        for side in order:
            print(f"round {r + 1}: {side}", flush=True)
            work = out / f"speed-{r}-{side}"
            fleet = cluster(libs, side, work)
            try:
                pids = ",".join(str(fleet.procs[i].pid) for i in fleet.ids)
                urls = ",".join(fleet.url(i).rstrip("/") for i in fleet.ids)
                to = work / "load.json"
                subprocess.run([str(libs / "one-app"), "--bench", "--urls", urls, "--pids", pids, "--kv", str(wasm), "--out", str(to)],
                               check=True, timeout=600)
                got[side] = json.loads(to.read_text())
                got[side]["residentMB"] = round(sum(resident(fleet.procs[i].pid)["VmRSS"] for i in fleet.ids), 1)
            finally:
                fleet.stop()
            shutil.rmtree(work)
        report["rounds"].append(got)
        now = Path("/proc/stat").read_text().split("\n")[0].split()[1:]
        spent = [int(b) - int(a) for a, b in zip(was, now)]
        report["stealPercent"] = round(100 * spent[7] / max(1, sum(spent[:8])), 2)
        (out / f"speed-{machine}.json").write_text(json.dumps(report, indent=1))


def kv(libs, out):
    out.mkdir(parents=True, exist_ok=True)
    with tarfile.open(libs / "kv.mpk") as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (out / "kv.wasm").write_bytes(tar.extractfile(name).read())
    return out / "kv.wasm"


def host():
    cpu = re.search(r"model name\s*: (.*)", Path("/proc/cpuinfo").read_text())
    return {"cores": os.cpu_count(), "cpu": cpu and cpu[1], "libc": os.confstr("CS_GNU_LIBC_VERSION"),
            "hugePages": Path("/sys/kernel/mm/transparent_hugepage/enabled").read_text().strip()}


def judge(results):
    mem = [json.loads(p.read_text()) for p in sorted(results.rglob("memory-*.json"))]
    fast = [json.loads(p.read_text()) for p in sorted(results.rglob("speed-*.json"))]
    mem = [m for m in mem if len(m["runs"]) == 5]
    print("Machines:", dict(collections.Counter(f"{m['cores']} cores, {m['cpu']}, {m['libc']}" for m in mem + fast)))
    ratio, enough = {}, {s: True for s in SIDES[1:]}  # ratio[state][machine][side]
    for state in STATES:
        judged = state != "made at once"
        print(f"\n### Resident memory at rest, {state}{'' if judged else ' (not judged)'}\n\nThree nodes together, MB; the change is against the mean of the two glibc runs.\n")
        print("| machine | glibc first, last | steady | arenas2 | jemalloc | rust |\n|---|---|---|---|---|---|")
        steady = 0
        for m in mem:
            runs = {r["side"]: r[state]["residentMB"] for r in m["runs"][1:-1]}
            a, b = m["runs"][0][state]["residentMB"], m["runs"][-1][state]["residentMB"]
            base = (a + b) / 2
            ok = abs(a - b) <= STEADY * base
            steady += ok
            if ok:
                ratio.setdefault(state, {})[m["machine"]] = {s: v / base for s, v in runs.items()}
            cells = " | ".join(f"{runs[s]:.0f} ({100 * (runs[s] / base - 1):+.0f} %)" for s in SIDES[1:])
            print(f"| {m['machine']} | {a:.0f}, {b:.0f} | {'yes' if ok else 'no'} | {cells} |")
        if judged:
            for s in enough:
                if steady < 3:
                    enough[s] = None
                elif enough[s] is not None:
                    enough[s] &= all(r[s] <= SAVES for r in ratio[state].values())
    print("\n### Speed, one app\n\nThe median change of the steady machines, then how many are steady, and the worse ones.\n")
    print("| figure | glibc | arenas2 | jemalloc | rust |\n|---|---|---|---|---|")
    unknown = collections.Counter()
    fails, faster = {s: "passes" for s in SIDES[1:]}, {s: [] for s in SIDES[1:]}
    fast = [m for m in fast if len(m["rounds"]) == ROUNDS and m["stealPercent"] <= 2]
    for load in LOADS:
        for figure, higher in (("callsPerSecond", True), ("p50Ms", None), ("p99Ms", False), ("cpuUsPerCall", False)):
            cells, bases = [], []
            for s in SIDES[1:]:
                changes, worse = [], []
                for m in fast:
                    base = [r["glibc"][load][figure] for r in m["rounds"]]
                    side = [r[s][load][figure] for r in m["rounds"]]
                    mid = statistics.median(base)
                    if max(abs(x - mid) for x in base) > (STEADY_P99 if figure == "p99Ms" else STEADY) * mid:
                        continue
                    bases.append(mid)
                    changes.append(statistics.median(side) / mid - 1)
                    bad = (lambda d: d < -0.03) if higher else (lambda d: d >= 0.10)
                    if higher is not None and bad(changes[-1]) and sum(bad(y / x - 1) for x, y in zip(base, side)) >= 4:
                        worse.append(m["machine"])
                if len(changes) < 3:
                    cells.append(f"no verdict ({len(changes)} steady)")
                    if higher is not None:
                        unknown[s] += 1
                    continue
                gain = {"callsPerSecond": 1, "cpuUsPerCall": -1}.get(figure, 0)
                better = sum(gain * c >= GAIN for c in changes)
                if load.startswith("16") and gain and better >= min(4, len(changes)):
                    faster[s].append(f"{figure} of {load} ({better} of {len(changes)} machines)")
                cells.append(f"{100 * statistics.median(changes):+.1f} % ({len(changes)} steady{', worse on ' + str(worse) if worse else ''})")
                if len(worse) > 1:
                    fails[s] = "fails"
                elif worse and fails[s] == "passes":
                    fails[s] = "open"
            print(f"| {load}: {figure} | {f'{statistics.median(bases):.4g}' if bases else ''} | {' | '.join(cells)} |")
    for s in fails:
        if unknown[s]:
            fails[s] += f" on what was steady ({unknown[s]} of {3 * len(LOADS)} figures have no verdict)"
    errors = {s: sum(r[s][k]["errors"] for m in fast for r in m["rounds"] for k in LOADS) for s in SIDES}
    print(f"\nFailed calls: {errors}. Machines kept: {len(mem)} for memory, {len(fast)} for speed.\n\n### Verdict\n\nQuestion 1, memory:\n")
    for s in SIDES[1:]:
        saves = {True: "saves enough", False: "does not save enough", None: "too few steady machines"}[enough[s]]
        print(f"- {s}: {saves}; speed {fails[s]}.")
        if s != "arenas2" and enough[s]:
            beats = all(r[s] <= BEATS * r["arenas2"] for st in STATES[1:] for r in ratio[st].values())
            print(f"  Another 20 % below arenas2 everywhere: {'yes' if beats else 'no'}.")
    print("\nQuestion 2, speed alone:\n")
    for s in ("jemalloc", "rust"):
        known = [list(ratio.get(st, {}).values()) for st in STATES[1:]]
        grows = "unknown" if min(map(len, known)) < 3 else "no" if all(r[s] <= GROWS for k in known for r in k) else "yes"
        passes = faster[s] and not fails[s].startswith("fails") and grows == "no"
        print(f"- {s}: {'worth it' if passes else 'not shown'}; at least 10 % better: {', '.join(faster[s]) or 'nothing'}; "
              f"over 10 % more memory: {grows}; worse elsewhere: {fails[s]}.")


if __name__ == "__main__":
    if sys.argv[1] == "judge":
        judge(Path(sys.argv[2]))
    else:
        {"memory": memory, "speed": speed}[sys.argv[1]](Path(sys.argv[2]).resolve(), int(sys.argv[3]), Path(sys.argv[4]).resolve())
