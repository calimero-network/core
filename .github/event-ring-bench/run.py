"""One run of the event ring's bench on three real `merod` processes (rv2.Cluster, the fault
suite's launcher), loaded by `request_latency --event-ring`. compare.py says what is judged.

    run.py cost   --merod BIN --bench BIN --wasm FILE --out FILE
    run.py disk   --merod BIN --bench BIN --wasm FILE --out FILE --kind wiki|chat
    run.py oldring --old-merod BIN --merod BIN --bench BIN --wasm FILE --out FILE

- cost: calls/s, latency and CPU per call with 1, 16 and 64 writers in three states of the ring.
  `fresh`: new apps, about 230 B events, under both limits all along, so nothing is dropped.
  `trims`: a full ring of about 5 kB events under callers' keys, so every call drops the oldest
  (at 10,000 events on the base, at 8 MiB on the branch).
  `held`: the same events without keys, so the ring is over 8 MiB and live receipts hold it all.
- disk: 12,000 calls over 3,000 keys, no keys of the caller's; then ten minutes, until the
  receipts expire, and 1,200 calls more. The disk, the ring and the snapshots at both points.
- oldring: two apps' rings of 10,500 events of about 5 kB filled on the last release, every node
  started again on `--merod`, and once the cluster version is 1.0.3: 60 calls one by one on one
  app, with the ring read after each, its size again after 1,000, and 16 writers for 20 s on the
  other.

followup.py says what the three modes after the first run are for:
- snapshots: 12,000 calls without keys, ten minutes until their receipts expire, and 8,000 calls
  under callers' keys (no receipt holds their events), so every node snapshots after the trim.
- crowd (judged by crowd.py): one case, `--kind trims` or `held`, on a cluster of its own.
- series: one old ring as in `oldring`, then 16 writers for 24 windows of 5 s.
- settled: `trims` and `held` with 1 writer, five times each, a minute after the fills.
"""

import argparse
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "crates/node/tests/fault"))
import rv2  # noqa: E402
from background import Watch  # noqa: E402

QUICK = os.environ.get("QUICK") == "1"  # a smoke test's sizes: never a measurement
LARGE, SMALL = "wiki", "chat"
WRITERS = (1, 16, 64)
RECEIPT_TTL_S = 5 if QUICK else 620


def n(full, quick):
    return quick if QUICK else full


class Cluster(rv2.Cluster):
    lease = True

    def args(self, i):
        extra = ["--metrics-listen", f"127.0.0.1:{self.base_port + 100 + i}"]
        if self.lease:
            extra += ["--sys-read-lease-ms", "50"]
        return super().args(i) + extra

    def stop_gently(self):
        for p in self.procs.values():
            p.send_signal(signal.SIGTERM)
        for i, p in self.procs.items():
            try:
                p.wait(30)
            except subprocess.TimeoutExpired:
                self.kill(i)
            self.procs[i] = None


class Bench:
    def __init__(self, a, merod):
        self.a = a
        self.dir = Path(tempfile.mkdtemp(prefix="ring-", dir=os.environ.get("RUNNER_TEMP")))
        self.c = Cluster(self.dir, base_port=int(os.environ.get("BENCH_PORT", "7600")), binary=merod,
                         cluster="event-ring-bench")
        self.seed = 0

    def __call__(self, mode, **opts):
        self.seed += 1
        pids = ",".join(str(p.pid) for p in self.c.procs.values())
        cmd = [self.a.bench, "--bench", "--event-ring", mode, "--state", str(self.dir / "state.json"),
               "--urls", ",".join(self.c.url(i).rstrip("/") for i in self.c.ids), "--pids", pids,
               "--seed", str(self.seed)]
        for k, v in opts.items():
            cmd += [f"--{k}", str(v)]
        out = subprocess.run(cmd, stdout=subprocess.PIPE, text=True, check=True, timeout=900).stdout
        row = json.loads(out.splitlines()[-1]) if out.strip() else None
        print(mode, opts, {k: v for k, v in (row or {}).items() if k != "calls" or mode == "write"}, flush=True)
        return row

    def close(self):
        self.c.stop()
        shutil.rmtree(self.dir, ignore_errors=True)


def cost(b):
    rounds = n(3, 1)
    b.c.start()
    b("setup", apps=len(WRITERS) * rounds + 2, wasm=b.a.wasm)
    b("write", app=0, kind=SMALL, writers=16, n=n(500, 50))  # warms the processes up, not kept
    out = {}
    for w, calls in zip(WRITERS, (n(1_500, 60), n(7_000, 200), n(8_000, 300))):
        rows = [b("write", app=1 + WRITERS.index(w) * rounds + r, kind=SMALL, writers=w, n=calls)
                for r in range(rounds)]
        out[f"fresh, {w} writers"] = rows
    full = len(WRITERS) * rounds + 1
    b("write", app=full, kind=LARGE, writers=64, n=n(10_500, 2_200), keyed="fill")
    for w in WRITERS:
        out[f"trims, {w} writers"] = [b("write", app=full, kind=LARGE, writers=w, secs=n(12, 2), keyed="k")]
    b("write", app=0, kind=LARGE, writers=64, n=n(2_500, 2_000))
    for w in WRITERS:
        out[f"held, {w} writers"] = [b("write", app=0, kind=LARGE, writers=w, secs=n(12, 2))]
    return out


def du(path):
    if path.is_dir():
        return sum(du(p) for p in path.iterdir())
    return path.stat().st_blocks * 512


def billed(b, app):
    best = 0
    for i in b.c.ids:
        text = urllib.request.urlopen(f"http://127.0.0.1:{b.c.base_port + 100 + i}/metrics").read().decode()
        for line in text.splitlines():
            if line.startswith("calimero_app_state_bytes{") and app in line:
                best = max(best, int(float(line.rsplit(" ", 1)[1])))
    return best


def on_disk(b, app):
    """What each node holds, once its snapshots and compactions settled; the nodes restart."""
    time.sleep(n(75, 3))
    until = time.time() + n(420, 0)
    while not (state := billed(b, app)) and time.time() < until:
        time.sleep(5)
    nodes = [{"total": du(b.c.dir(i)),
              "snapshots": du(b.c.dir(i) / "snapshots") if (b.c.dir(i) / "snapshots").exists() else 0}
             for i in b.c.ids]
    b.c.stop_gently()
    for i, node in zip(b.c.ids, nodes):
        out = subprocess.run([b.a.merod, "inspect", "--data-dir", str(b.c.dir(i))], stdout=subprocess.PIPE,
                             text=True, check=True).stdout
        groups = json.loads(out[out.index("{"):])["groups"]
        ring = max((g["stateByTag"].get("e", [0, 0]) for g in groups.values()), key=lambda t: t[1])
        node["ringEvents"], node["ringBytes"] = ring
        node["stateByTag"] = {t: v for g in groups.values() if g["stateByTag"].get("e") == ring
                              for t, v in g["stateByTag"].items()}
    for i in b.c.ids:
        b.c.start_node(i, wait=False)
    for i in b.c.ids:
        b.c.wait_healthy(i)
    time.sleep(3)
    return {"billed": state, "nodes": nodes}


def disk(b):
    b.c.start()
    b("setup", apps=1, wasm=b.a.wasm)
    app = json.loads((b.dir / "state.json").read_text())["apps"][0]
    b("write", kind=b.a.kind, writers=64, n=n(12_000, 2_500))
    out = {"after the burst": on_disk(b, app)}
    time.sleep(RECEIPT_TTL_S)
    b("write", kind=b.a.kind, writers=16, n=n(1_200, 200))
    out["ten minutes later"] = on_disk(b, app)
    return out


def snapshots(b):
    b.c.start()
    b("setup", apps=1, wasm=b.a.wasm)
    app = json.loads((b.dir / "state.json").read_text())["apps"][0]
    b("write", kind=b.a.kind, writers=64, n=n(12_000, 2_500))
    time.sleep(RECEIPT_TTL_S)
    b("write", kind=b.a.kind, writers=16, n=n(8_000, 1_500), keyed="later")
    return {"after every node's next snapshot": on_disk(b, app)}


def settled(b):
    b.c.start()
    b("setup", apps=2, wasm=b.a.wasm)
    b("write", app=0, kind=LARGE, writers=64, n=n(10_500, 2_200), keyed="fill")
    b("write", app=1, kind=LARGE, writers=64, n=n(2_500, 2_000))
    time.sleep(n(60, 1))
    out = {"trims, 1 writers": [], "held, 1 writers": []}
    for _ in range(n(5, 1)):
        out["trims, 1 writers"].append(b("write", app=0, kind=LARGE, writers=1, secs=n(10, 2), keyed="k"))
        out["held, 1 writers"].append(b("write", app=1, kind=LARGE, writers=1, secs=n(10, 2)))
    return out


def crowd(b):
    key = {} if b.a.kind == "held" else {"keyed": "k"}
    b.c.start()
    b("setup", apps=1, wasm=b.a.wasm)
    b("write", kind=LARGE, writers=64, n=n(10_500, 2_200), **key)
    time.sleep(n(60, 1))
    with Watch([b.c.dir(i) for i in b.c.ids], [p.pid for p in b.c.procs.values()]) as w:
        load = b("write", kind=LARGE, writers=64, secs=n(60, 3), **key)
    ring = b("probe", kind=LARGE, n=1)["calls"][0]
    # Full all along, by count or by bytes: so each call, the 3 a writer makes first too, dropped one.
    full = ring["ringEvents"] >= 10_000 or 7_500_000 < ring["ringDataBytes"] <= 8 * 1024 * 1024
    assert full or QUICK, f"the ring was not full: {ring}"
    background = w.report()
    seen = [background[k] for k in ("rocksdbCpuSecs", "snapshots", "compactions")]
    assert all(seen) or QUICK, f"the background was not recorded: {background}"
    return {"load": load, "background": background, "ring": ring, "trimmed": load["calls"] + 3 * 64}


def series(b):
    upgraded(b, apps=1)
    return [b("write", app=0, kind=LARGE, writers=16, secs=n(5, 1)) for _ in range(n(24, 2))]


def upgraded(b, apps):
    b.c.lease = False  # the last release's own default
    b.c.binaries = {i: b.a.old_merod for i in b.c.ids}
    b.c.start()
    b("setup", apps=apps, wasm=b.a.wasm)
    for app in range(apps):
        b("write", app=app, kind=LARGE, writers=64, n=n(10_500, 2_500))
    b.c.stop_gently()
    b.c.lease = True
    b.c.binaries = {i: b.a.merod for i in b.c.ids}
    b.c.start()
    ops = {"authorization": f"Bearer {b.c.ops_token}"}
    deadline = time.time() + 120
    while True:
        version = rv2.http("GET", b.c.url(1) + "ops/placement", headers=ops, timeout=5).get("clusterVersion")
        if version and [int(x) for x in re.findall(r"\d+", version)[:3]] >= [1, 0, 3]:
            break
        assert time.time() < deadline, f"the cluster version is still {version}"
        time.sleep(0.5)


def oldring(b):
    upgraded(b, apps=2)
    probe = b("probe", app=0, kind=LARGE, n=n(60, 30))["calls"]
    b("write", app=0, kind=LARGE, writers=1, n=n(939, 30))
    return {"probe": probe, "after1000": b("probe", app=0, kind=LARGE, n=1)["calls"][0]["ringDataBytes"],
            "load": b("write", app=1, kind=LARGE, writers=16, secs=n(20, 3))}


ap = argparse.ArgumentParser()
ap.add_argument("mode", choices=("cost", "disk", "oldring", "snapshots", "series", "settled", "crowd"))
for flag in ("--merod", "--bench", "--wasm", "--out"):
    ap.add_argument(flag, required=True)
ap.add_argument("--old-merod")
ap.add_argument("--kind", default=LARGE)
a = ap.parse_args()
bench = Bench(a, a.merod)
try:
    result = {"cost": cost, "disk": disk, "oldring": oldring, "snapshots": snapshots, "series": series,
              "settled": settled, "crowd": crowd}[a.mode](bench)
    Path(a.out).write_text(json.dumps(result, indent=1))
except BaseException:
    for log in bench.dir.glob("node*.log"):
        print(f"== {log.name}\n" + log.read_text(errors="replace")[-3000:], file=sys.stderr)
    raise
finally:
    bench.close()
