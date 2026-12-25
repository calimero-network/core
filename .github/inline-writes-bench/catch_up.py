"""A follower that missed the log's cut comes back, on each side of a change:
catch_up.py BASE_MEROD PR_MEROD MEROCTL KV_MPK RECORDS MB OUT_DIR [PAIRS]

Three merod processes, `--backup-dir` on as in production. For each side, once: an app is filled
with MB of `wiki` records and a neighbour app gets a few; a follower of the app stops; the leader
is written to until its log no longer reaches the follower; everything stops and is kept. Then
PAIRS alternating pairs (after one unmeasured run a side) each start from that copy: two nodes
start, one caller a app writes for 15 s, the follower starts, and the callers go on until it has
applied all there was when it started, 15 s at least.

The rule, written before the first run. Judged on each machine by the median of the pairs, with
at least 4 of 5 pairs that way; worse on two of three machines is WORSE:
- the time to catch up may not be more than 10 % longer;
- the write p99 meanwhile (until it has caught up, 15 s at least) may not be more than 10 % higher, on the app or its neighbour.
One more machine compares the base with itself: what it calls WORSE is noise.
Reported, not judged: the most the leader's snapshot directory grew, and each node's disk at rest.
"""

import json
import shutil
import statistics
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
import suite  # noqa: E402
from rollout import Fleet, wait  # noqa: E402

METRICS_PORT = 7890
BESIDE_S = 15
KIND = "wiki"
CHUNK = 1000


class Nodes(Fleet):
    def args(self, i):
        return super().args(i) + ["--metrics-listen", f"127.0.0.1:{METRICS_PORT + i}"]

    def snapshot_index(self, i, group):
        with urllib.request.urlopen(f"http://127.0.0.1:{METRICS_PORT + i}/metrics", timeout=10) as r:
            lines = r.read().decode().splitlines()
        name = f'calimero_group_snapshot_index{{group="{group}"}} '
        return next((int(float(ln[len(name):])) for ln in lines if ln.startswith(name)), 0)


def disk(path):
    """Allocated bytes under `path`; a file that goes meanwhile counts as gone."""
    total = 0
    for p in Path(path).rglob("*"):
        try:
            total += p.lstat().st_blocks * 512
        except FileNotFoundError:
            pass
    return total


def pct(times, p):
    times = sorted(times)
    return round(1000 * times[min(len(times) - 1, int(len(times) * p))], 2) if times else None


class Callers:
    """One caller an app, writing back to back; `take` hands over what it saw since."""

    def __init__(self, owner, apps, node):
        self.stop, self.lock = threading.Event(), threading.Lock()
        self.took, self.errors = {a: [] for a in apps}, 0
        self.threads = [threading.Thread(target=self.run, args=(owner, a, node)) for a in apps]
        for t in self.threads:
            t.start()

    def run(self, owner, app, node):
        n = 0
        while not self.stop.is_set():
            n, t = n + 1, time.time()
            try:
                owner.call(app, "set", {"key": f"beside{n % 100}", "value": f"write {n}"}, node=node)
                with self.lock:
                    self.took[app].append(time.time() - t)
            except Exception:  # noqa: BLE001 -- counted
                self.errors += 1

    def take(self):
        with self.lock:
            out, self.took = self.took, {a: [] for a in self.took}
        return out

    def end(self):
        self.stop.set()
        for t in self.threads:
            t.join()


def applied(fleet, i, app):
    return (fleet.app_status(i, app) or {"applied": 0})["applied"]


def prepare(side, binary, meroctl, wasm, records, mb, work, kept):
    """Fill, stop a follower, cut the log past it, stop. What `measure` needs to go on."""
    work.mkdir()
    fleet = Nodes(work, base_port=7870, cluster="catch-up", binary=binary, meroctl=meroctl, release="2.3.1000")
    try:
        fleet.start()
        owner = suite.Account(fleet, "olga", 0).sign_up()
        app, neighbour = owner.deploy(wasm, "large"), owner.deploy(wasm, "neighbour")
        leader = wait("a leader", lambda: fleet.app_leader(app))

        def fill(chunk):
            lines = subprocess.run([records, KIND, str(chunk * CHUNK), str(CHUNK)],
                                   capture_output=True, text=True, check=True).stdout.splitlines()
            for n, value in enumerate(lines):
                for attempt in range(8):
                    try:
                        r = owner.call(app, "set", {"key": f"{chunk:06}-{n:04}", "value": value}, node=leader)
                        break
                    except Exception:  # noqa: BLE001 -- a loaded node answers 503: again
                        if attempt == 7:
                            raise
                        time.sleep(0.5)
            return sum(map(len, lines)), r["index"]

        written, last, chunk = 0, 0, 0
        with ThreadPoolExecutor(16) as pool:
            while written < mb * 1e6:
                for size, index in pool.map(fill, range(chunk, chunk + 16)):
                    written, last = written + size, max(last, index)
                chunk += 16
            wait("every replica has it", lambda: all(applied(fleet, i, app) >= last for i in fleet.ids), 600)
            time.sleep(70)  # a backup, and whatever is due after the load
            rest = {i: {p.name: disk(p) for p in sorted(fleet.dir(i).iterdir()) if p.is_dir()} for i in fleet.ids}
            behind = next(i for i in fleet.ids if i != fleet.app_leader(app))
            group, had = fleet.app_status(behind, app)["group"], applied(fleet, behind, app)
            fleet.kill(behind)
            leader = wait("a leader", lambda: fleet.app_leader(app))
            small = lambda n: owner.call(app, "set", {"key": f"small{n % 1000}", "value": f"{n}"}, node=leader)  # noqa: E731
            entries = 0
            # Past the snapshot and the 100 entries kept behind it.
            while fleet.snapshot_index(leader, group) <= had + 200:
                assert entries < 200_000, "the log was never cut"
                list(pool.map(small, range(entries, entries + 2000)))
                entries += 2000
            list(pool.map(small, range(500)))
        time.sleep(5)
    finally:
        fleet.stop()
    shutil.copytree(work, kept)
    return {"side": side, "binary": binary, "kept": str(kept), "app": app, "neighbour": neighbour,
            "behind": behind, "group": group, "had": had, "recordBytes": written, "entriesToCut": entries,
            "diskAtRest": rest, "key": owner.key}


def measure(p, meroctl, work):
    shutil.rmtree(work, ignore_errors=True)
    shutil.copytree(p["kept"], work)
    fleet = Nodes(work, base_port=7870, cluster="catch-up", binary=p["binary"], meroctl=meroctl, release="2.3.1000")
    owner = suite.Account(fleet, "olga", 0)
    owner.key = p["key"]
    app, behind = p["app"], p["behind"]
    up = [i for i in fleet.ids if i != behind]
    callers = None
    try:
        for i in up:
            fleet.start_node(i, wait=False)
        leader = wait("a leader", lambda: fleet.app_leader(app), 120, 0.1)
        wait("it takes writes", lambda: owner.call(app, "set", {"key": "up", "value": "1"}, node=leader))
        wait("the neighbour takes writes", lambda: owner.call(p["neighbour"], "set", {"key": "up", "value": "1"}, node=leader))
        callers = Callers(owner, [app, p["neighbour"]], leader)
        time.sleep(BESIDE_S)
        alone = callers.take()
        snapshots = fleet.dir(leader) / "snapshots"
        before = most = disk(snapshots)
        target, began = applied(fleet, leader, app), time.time()
        fleet.start_node(behind, wait=False)
        done = None
        while done is None or time.time() - began < BESIDE_S:
            most = max(most, disk(snapshots))
            if done is None and applied(fleet, behind, app) >= target:
                done = time.time() - began
            assert time.time() - began < 1200, "it never caught up"
            time.sleep(0.05)
        during = callers.take()
        index = fleet.snapshot_index(behind, p["group"])
    finally:
        if callers:
            callers.end()
        fleet.stop()
    assert index > p["had"], f"it was sent no snapshot: {index}"
    return {"catch-up s": round(done, 2), "extra disk MB": round((most - before) / 1e6, 1),
            **{f"{name} write {what} ms{when}": pct(times[a], q)
               for name, a in (("app", app), ("neighbour", p["neighbour"]))
               for what, q in (("p50", 0.5), ("p99", 0.99))
               for when, times in ((" before", alone), (" meanwhile", during))},
            "writes meanwhile": len(during[app]) + len(during[p["neighbour"]]), "errors": callers.errors}


JUDGED = ("catch-up s", "app write p99 ms meanwhile", "neighbour write p99 ms meanwhile")


def unpacked(mpk, out):
    """The app's component from its package."""
    with tarfile.open(mpk) as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (out / "kv.wasm").write_bytes(tar.extractfile(name).read())
    return out / "kv.wasm"


def table(title, got):
    print(f"### {title}\n\n| figure | base | change |\n|---|---|---|")
    for name in got["base"]:
        print(f"| {name} | {got['base'][name]} | {got['pr'].get(name)} |")


def main():
    base, pr, meroctl, mpk, records, mb, out = sys.argv[1:8]
    pairs = int(sys.argv[8]) if len(sys.argv) > 8 else 5
    out = Path(out).resolve()
    out.mkdir(parents=True)
    wasm = unpacked(mpk, out)
    prepared = {}
    for side, binary in (("base", base), ("pr", pr)):
        prepared[side] = prepare(side, binary, meroctl, wasm, records, float(mb), out / f"fill-{side}", out / f"kept-{side}")
        shutil.rmtree(out / f"fill-{side}")
        print("```json\n" + json.dumps({k: v for k, v in prepared[side].items() if k != "key"}) + "\n```", flush=True)
    for side in prepared:
        measure(prepared[side], meroctl, out / "run")
    got = {"base": [], "pr": []}
    for i in range(pairs):
        for side in ("base", "pr") if i % 2 == 0 else ("pr", "base"):
            got[side].append(measure(prepared[side], meroctl, out / "run"))
    (out / "catch-up.json").write_text(json.dumps({"mb": mb, "prepared": {
        s: {k: v for k, v in p.items() if k != "key"} for s, p in prepared.items()}, "runs": got}, indent=1))
    print(f"### Catch-up, {mb} MB\n\n| figure | base (median) | change (median) | difference | the pairs, base to change | |")
    print("|---|---|---|---|---|---|")
    for name in got["base"][0]:
        b, p = ([r[name] for r in got[s]] for s in ("base", "pr"))
        if None in b + p:
            print(f"| {name} | | | | {b} to {p} | |")
            continue
        mb_, mp = statistics.median(b), statistics.median(p)
        change = 100 * (mp / mb_ - 1) if mb_ else 0.0
        worse = name in JUDGED and change > 10 and sum(y > x for x, y in zip(b, p)) >= min(4, pairs)
        print(f"| {name} | {mb_:.2f} | {mp:.2f} | {change:+.1f} % | "
              f"{', '.join(f'{x} to {y}' for x, y in zip(b, p))} | {'WORSE' if worse else ''} |")
    for d in out.iterdir():
        if d.is_dir() and d.name != "logs":
            shutil.rmtree(d)


if __name__ == "__main__":
    main()
