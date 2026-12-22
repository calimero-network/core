"""A small app under small writes, on each side of a change:
small_state.py run BASE_MEROD PR_MEROD MEROCTL KV_MPK RECORDS OUT_DIR [PAIRS]
small_state.py verdict DIR...

Three merod processes with their default snapshot settings and `--backup-dir`, a new cluster for
each run: 500 keys are written once, then one writer and then 16 overwrite them for 20 s each,
with `iot` records of the storage benches' generator. Then a follower restarts. After an
unmeasured run a side, PAIRS alternating pairs.

The rules, written before the first run. A machine counts when the base's own calls/s, with one
writer and with 16, has its highest run at most 15 % over its lowest; fewer than three such
machines of six: inconclusive. A figure moves on a machine by the median of the pairs, with at
least 4 of 5 pairs that way.
- What must improve: CPU per write with one writer at least 5 % lower, on at least two thirds of
  the machines that count. If not, the change is dropped.
- WORSE, on two or more of them: calls/s more than 3 % lower; p99 10 % higher; CPU or bytes
  written per write more than 3 % higher; the restart 10 % and 0.2 s longer; any more errors.
Reported, not judged: snapshot files sealed, and the log and state left.
"""

import json
import shutil
import statistics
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
import suite  # noqa: E402
from catch_up import applied, pct  # noqa: E402
from many_groups import Sealed, spent  # noqa: E402
from rollout import Fleet, wait  # noqa: E402

KEYS, SECONDS = 500, 20


def one(binary, meroctl, wasm, records, work):
    shutil.rmtree(work, ignore_errors=True)
    work.mkdir()
    fleet = Fleet(work, base_port=7870, cluster="small-state", binary=binary, meroctl=meroctl, release="2.3.1000")
    out, errors = {}, 0
    try:
        fleet.start()
        owner = suite.Account(fleet, "olga", 0).sign_up()
        app = owner.deploy(wasm, "small")
        leader = wait("a leader", lambda: fleet.app_leader(app))
        wait("it takes writes", lambda: owner.call(app, "set", {"key": "up", "value": "1"}, node=leader))
        with ThreadPoolExecutor(16) as pool:
            list(pool.map(lambda n: owner.call(app, "set", {"key": f"k{n}", "value": records[n]}, node=leader), range(KEYS)))
        for writers in (1, 16):
            time.sleep(2)
            stop, took, failed, lock = time.time() + SECONDS, [], [0], threading.Lock()

            def write(w):
                n = w
                while time.time() < stop:
                    n, t = n + writers, time.time()
                    try:
                        owner.call(app, "set", {"key": f"k{n % KEYS}", "value": records[n % len(records)]}, node=leader)
                        with lock:
                            took.append(time.time() - t)
                    except Exception:  # noqa: BLE001 -- counted
                        failed[0] += 1

            watch, was, began = Sealed([fleet.dir(i) / "snapshots" for i in fleet.ids]), spent(fleet), time.time()
            threads = [threading.Thread(target=write, args=(w,)) for w in range(writers)]
            for t in threads:
                t.start()
            for t in threads:
                t.join()
            seconds, now, sealed = time.time() - began, spent(fleet), watch.end()
            errors += failed[0]
            at = f"{writers} writer{'s' if writers > 1 else ''}: "
            out |= {at + "calls/s": len(took) / seconds, at + "p99 ms": pct(took, 0.99),
                    at + "CPU ms per write": 1000 * (now["cpuSeconds"] - was["cpuSeconds"]) / len(took),
                    at + "KiB written per write": 1e6 / 1024 * (now["writtenMB"] - was["writtenMB"]) / len(took),
                    at + "files sealed": sealed["files"] if sealed else 0}
        last = max(applied(fleet, i, app) for i in fleet.ids)
        behind = next(i for i in fleet.ids if i != fleet.app_leader(app))
        wait("every replica has it", lambda: applied(fleet, behind, app) >= last)
        group = fleet.app_status(behind, app)["group"]
        fleet.kill(behind)
        began = time.time()
        fleet.start_node(behind, wait=False)
        wait("the follower is back", lambda: applied(fleet, behind, app) >= last, 120, 0.01)
        out["restart s"] = time.time() - began
        fleet.kill(behind)
        held = json.loads(subprocess.run([binary, "inspect", "--data-dir", str(fleet.dir(behind))],
                                         capture_output=True, text=True, check=True).stdout)["groups"][str(group)]
        out |= {"log MB left": held["logBytes"] / 1e6, "log entries left": held["logEntries"], "state MB": held["stateBytes"] / 1e6}
    finally:
        fleet.stop()
    return {**{k: round(v, 3) for k, v in out.items()}, "errors": errors}


def moved(name, base, pr):
    """-1 worse, 1 better by its limit, else 0."""
    b, p = statistics.median(base), statistics.median(pr)
    change = 100 * (p / b - 1) if b else 0.0
    up, down = (sum(s * (y - x) > 0 for x, y in zip(base, pr)) >= 4 for s in (1, -1))
    if name.endswith("calls/s"):
        return -1 if change < -3 and down else 0
    if name.endswith("p99 ms"):
        return -1 if change >= 10 and up else 0
    if name == "restart s":
        return -1 if change >= 10 and p - b >= 0.2 and up else 0
    if name.endswith("per write"):
        return -1 if change > 3 and up else 1 if change <= -5 and down else 0
    return 0


def run():
    base, pr, meroctl, mpk, records, out = sys.argv[2:8]
    pairs = int(sys.argv[8]) if len(sys.argv) > 8 else 5
    out = Path(out).resolve()
    out.mkdir(parents=True)
    with tarfile.open(mpk) as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (out / "kv.wasm").write_bytes(tar.extractfile(name).read())
    values = subprocess.run([records, "iot", "0", "20000"], capture_output=True, text=True, check=True).stdout.splitlines()
    print(f"Records of {sum(map(len, values)) // len(values)} bytes on average.\n")
    side = {"base": base, "pr": pr}
    for s in side:
        one(side[s], meroctl, out / "kv.wasm", values, out / "run")
    got = {"base": [], "pr": []}
    for i in range(pairs):
        for s in ("base", "pr") if i % 2 == 0 else ("pr", "base"):
            got[s].append(one(side[s], meroctl, out / "kv.wasm", values, out / "run"))
    (out / "small-state.json").write_text(json.dumps(got, indent=1))
    print("| figure | base (median) | change (median) | difference | the pairs, base to change | |\n|---|---|---|---|---|---|")
    for name in got["base"][0]:
        b, p = ([r[name] for r in got[s]] for s in ("base", "pr"))
        mb, mp = statistics.median(b), statistics.median(p)
        flag = {-1: "WORSE", 1: "better", 0: ""}[moved(name, b, p)]
        print(f"| {name} | {mb:.2f} | {mp:.2f} | {100 * (mp / mb - 1) if mb else 0:+.1f} % | "
              f"{', '.join(f'{x} to {y}' for x, y in zip(b, p))} | {flag} |")


def verdict():
    kept = {}
    for d in sorted(sys.argv[2:]):
        got = json.loads(Path(d, "small-state.json").read_text())
        spread = {n: max(v) / min(v) for n in got["base"][0] if n.endswith("calls/s") for v in [[r[n] for r in got["base"]]]}
        keep = max(spread.values()) <= 1.15
        print(f"- {d}: {'kept' if keep else 'NOT STEADY'}; the base alone, highest over lowest: "
              + ", ".join(f"{n[:-9]} {100 * (s - 1):.0f} %" for n, s in spread.items()))
        if keep:
            kept[d] = got
    if len(kept) < 3:
        return print(f"\nINCONCLUSIVE: {len(kept)} steady machines")
    moves = {n: [moved(n, [r[n] for r in g["base"]], [r[n] for r in g["pr"]]) for g in kept.values()]
             for n in next(iter(kept.values()))["base"][0]}
    better = sum(m > 0 for m in moves["1 writer: CPU ms per write"])
    print(f"\n{'IMPROVED' if 3 * better >= 2 * len(kept) else 'NOT IMPROVED'}: CPU per write with one writer, on {better} of {len(kept)}")
    for n, m in moves.items():
        if (worse := sum(x < 0 for x in m)):
            print(f"{'WORSE' if worse >= 2 else 'OPEN'}: {n} on {worse} of {len(kept)}")
    for d, g in kept.items():
        if sum(r["errors"] for r in g["pr"]) > sum(r["errors"] for r in g["base"]):
            print(f"WORSE: errors on {d}")


if __name__ == "__main__":
    verdict() if sys.argv[1] == "verdict" else run()
