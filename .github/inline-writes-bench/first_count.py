"""How long a large store takes to count itself at its first start on the change, and whether
calls are served meanwhile: first_count.py BASE_MEROD PR_MEROD MEROCTL KV_MPK GB OUT.json

Three merod processes on BASE take GB of realistic text for one app over HTTP and stop. They start
again, each on its own data: first on BASE (what a restart costs without counting), then on the
change. After each start one caller writes and one reads, back to back, for a minute at least and
until every node has logged that it counted the app's state (a purge meanwhile sets the log's size without a line).

Written before the first run: calls must be served while it counts, with no more errors than on
BASE. Its time and the latency beside it are reported, not judged.
"""

import json
import os
import random
import sys
import tarfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1] / "crates/node/tests/fault"))
import suite  # noqa: E402
from rollout import Fleet, wait  # noqa: E402

WORDS = (HERE / "english.txt").read_text().split()
VALUE = 12 * 1024  # within an event's 16 KiB
COUNTED = "state's size was counted"
GIVE_UP_S = int(os.environ.get("GIVE_UP_S", "1500"))
LEAST_S = min(60, GIVE_UP_S)


def text(rng):
    out, size = [], 0
    while size < VALUE:
        w = rng.choice(WORDS)
        out.append(w)
        size += len(w) + 1
    return " ".join(out)


def pct(times, p):
    times = sorted(times)
    return round(1000 * times[min(len(times) - 1, int(len(times) * p))], 2) if times else None


def main():
    base, pr, meroctl, mpk, gb, out = sys.argv[1:]
    wd = Path("first-count").resolve()
    wd.mkdir()
    with tarfile.open(mpk) as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (wd / "kv.wasm").write_bytes(tar.extractfile(name).read())
    fleet = Fleet(wd, base_port=7870, cluster="first-count", binary=base, meroctl=meroctl, release="2.3.1000")
    report = {"gb": float(gb), "starts": {}}
    try:
        fleet.start()
        owner = suite.Account(fleet, "olga", 0).sign_up()
        app = owner.deploy(wd / "kv.wasm", "large")
        leader = wait("a leader", lambda: fleet.app_leader(app))
        keys = int(float(gb) * 1e9 / VALUE)
        began = time.time()

        def put(n, node=leader):
            args = {"key": f"k{n:08}", "value": text(random.Random(n))}
            for attempt in range(5):
                try:
                    return owner.call(app, "set", args, node=node)
                except Exception:  # noqa: BLE001 -- a loaded node answers 503: again
                    if attempt == 4:
                        raise
                    time.sleep(0.5)

        with ThreadPoolExecutor(32) as pool:
            last = max(r["index"] for r in pool.map(put, range(keys)))
        report["fill"] = {"keys": keys, "seconds": round(time.time() - began)}
        wait("every replica has it", lambda: all(
            (fleet.app_status(i, app) or {"applied": 0})["applied"] >= last for i in fleet.ids), 300)

        for side, binary in (("base", base), ("pr", pr)):
            for i in fleet.ids:
                fleet.kill(i)
            sizes = {i: (wd / f"node{i}.log").stat().st_size for i in fleet.ids}
            started = time.time()
            for i in fleet.ids:
                fleet.binaries[i] = binary
                fleet.start_node(i, wait=False)
            leader = wait("a leader", lambda: fleet.app_leader(app), 300, 0.1)
            serving = time.time() - started
            took, stop, errors = {"write": [], "read": []}, threading.Event(), {"write": 0, "read": 0}

            def caller(kind):
                n = 0
                while not stop.is_set():
                    n += 1
                    t = time.time()
                    try:
                        if kind == "write":
                            owner.call(app, "set", {"key": "beside", "value": str(n)}, node=leader)
                        else:
                            owner.view(app, "get", {"key": f"k{n % keys:08}"}, node=leader)
                        took[kind].append(time.time() - t)
                    except Exception:  # noqa: BLE001 -- counted
                        errors[kind] += 1

            threads = [threading.Thread(target=caller, args=(k,)) for k in took]
            for t in threads:
                t.start()
            group = fleet.app_status(leader, app)["group"]

            def counted(i):
                with open(wd / f"node{i}.log", errors="replace") as f:
                    f.seek(sizes[i])
                    return [ln for ln in f if COUNTED in ln and str(group) in ln]

            done, counting = {}, None
            while time.time() - started < (GIVE_UP_S if side == "pr" and len(done) < 3 else LEAST_S):
                for i in fleet.ids:
                    if i not in done and counted(i):
                        done[i] = round(time.time() - started, 1)
                if counting is None and len(done) == 3:
                    counting = {k: list(v) for k, v in took.items()}
                time.sleep(0.25)
            stop.set()
            for t in threads:
                t.join()
            report["starts"][side] = {
                "secondsToALeader": round(serving, 1),
                "secondsUntilCounted": done,
                "calls": {k: {"n": len(v), "p50Ms": pct(v, 0.5), "p99Ms": pct(v, 0.99),
                              "maxMs": pct(v, 1), "errors": errors[k]} for k, v in took.items()},
                "whileCounting": counting and {k: {"n": len(v), "p50Ms": pct(v, 0.5), "p99Ms": pct(v, 0.99)} for k, v in counting.items()},
                "log": [ln.strip()[:300] for ln in counted(leader)],
            }
    finally:
        fleet.stop()
    Path(out).write_text(json.dumps(report, indent=1))
    print("```json\n" + json.dumps(report, indent=1) + "\n```")


main()
