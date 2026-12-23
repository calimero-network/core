"""What the calls beside a large store's first count feel, with and without rests in the count:
first_count.py BASE_MEROD PLAIN_MEROD REST_MEROD MEROCTL KV_MPK GB FIRST(plain|rest) OUT.json

Three merod processes on BASE take GB of realistic text for one app over HTTP and stop. They start
again on that data, each time after a start on BASE, whose writes make the next one count anew:
FIRST, the other, the other, FIRST. After each start one caller writes and one reads, back to back,
for a minute at least and until every node has logged that it counted the app's state.

The rule, written before the first run. What a count adds to a figure is its value while counting
less BASE's, as medians of the starts of one machine. The rests clearly help if they take at least
a third off what is added to the write p50, and to the write p99, each on two of three machines.
More errors than on BASE are a fault. How long a count takes is reported, not judged.
"""

import json
import os
import random
import statistics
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
    base, plain, rest, meroctl, mpk, gb, first, out = sys.argv[1:]
    wd = Path("first-count").resolve()
    wd.mkdir()
    with tarfile.open(mpk) as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (wd / "kv.wasm").write_bytes(tar.extractfile(name).read())
    fleet = Fleet(wd, base_port=7870, cluster="first-count", binary=base, meroctl=meroctl, release="2.3.1000")
    report = {"gb": float(gb), "starts": []}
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

        binaries = {"base": base, "plain": plain, "rest": rest}
        other = "rest" if first == "plain" else "plain"
        for side in ("base", first, "base", other, "base", other, "base", first):
            binary = binaries[side]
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
            while time.time() - started < (GIVE_UP_S if side != "base" and len(done) < 3 else LEAST_S):
                for i in fleet.ids:
                    if i not in done and counted(i):
                        done[i] = round(time.time() - started, 1)
                if counting is None and len(done) == 3:
                    counting = {k: list(v) for k, v in took.items()}
                time.sleep(0.25)
            stop.set()
            for t in threads:
                t.join()
            report["starts"].append({"side": side,
                "secondsToALeader": round(serving, 1),
                "secondsUntilCounted": done,
                "calls": {k: {"n": len(v), "p50Ms": pct(v, 0.5), "p99Ms": pct(v, 0.99),
                              "maxMs": pct(v, 1), "errors": errors[k]} for k, v in took.items()},
                "whileCounting": counting and {k: {"n": len(v), "p50Ms": pct(v, 0.5), "p99Ms": pct(v, 0.99)} for k, v in counting.items()},
                "log": [ln.strip()[:300] for ln in counted(leader)],
            })
    finally:
        fleet.stop()
    Path(out).write_text(json.dumps(report, indent=1))
    print(f"{first} first\n\n| start on | counted after s | write p50, p99 ms | read p50, p99 ms | errors |\n|---|---|---|---|---|")
    seen = {}
    for s in report["starts"]:
        c = s["whileCounting"] or s["calls"]
        for kind in c:
            for p in ("p50Ms", "p99Ms"):
                if c[kind][p] is not None:  # it had counted before the first call
                    seen.setdefault((s["side"], kind, p), []).append(c[kind][p])
        cells = [f"{c[k]['p50Ms']}, {c[k]['p99Ms']}" for k in ("write", "read")]
        print(f"| {s['side']} | {list(s['secondsUntilCounted'].values())} | {' | '.join(cells)} | {sum(v['errors'] for v in s['calls'].values())} |")
    print("\n| figure | base | added, plain | added, with rests | taken off |\n|---|---|---|---|---|")
    for kind in ("write", "read"):
        for p in ("p50Ms", "p99Ms"):
            b, x, y = (statistics.median(seen.get((side, kind, p), [float("nan")])) for side in ("base", "plain", "rest"))
            off = f"{100 * (1 - (y - b) / (x - b)):.0f} %" if x > b else "nothing added"
            print(f"| {kind} {p[:3]} ms | {b:.2f} | {x - b:+.2f} | {y - b:+.2f} | {off} |")


main()
