"""Judges the event ring's bench. The rules below were committed before the first run, but for
the old ring's: the branch now trims it a small step per write, on purpose, so "at most 8 MiB
within 60 calls" became the two marked "round 2", committed before that round ran.

    compare.py cost DIR [DIR ...]      DIR holds base-1..5.json, pr-1..5.json and their .vmstat
    compare.py oldring DIR [DIR ...]   the same
    compare.py disk DIR [DIR ...]      DIR holds {base,pr}-{wiki,chat}.json, one DIR per run

Machines. One is discarded when CPU steal averages over 2 % over its 10 runs, or over 5 % in two or
more of them. Fewer than two machines left: inconclusive.

What must improve (the reason for the change), app with about 5 kB events, ten minutes after the
burst, median of the three nodes, in each of the 3 runs:
- the event ring at least 50 % smaller, and no larger than 8 MiB;
- the snapshots at least 20 % smaller;
- the node's disk at least 10 % smaller.

What must not get worse:
- cost: on a machine, calls/s over 3 % lower, CPU per call over 3 % higher, or p99 over 10 % higher,
  as the median of the 5 pairs' changes and in at least 4 of the 5 pairs. That on two machines, or
  more request errors on the branch than on the base, fails. On one machine only: open, reported.
- disk: right after the burst, and for the app with about 230 B events at both points, the ring, the
  snapshots and the node's disk not over 5 % larger in at least 2 of the 3 runs.
- old ring: at most 8 MiB of event data after 1,000 calls in every run (round 2); the first 60
  calls together not over 10 % slower, median of the 5 runs, on two machines (round 2); and with
  16 writers in the first 20 s the same limits as cost for calls/s, p99 and CPU per call. The p99 of the first 5 s and
  the slowest call are reported, not judged.
Every figure is printed, also the ones that fail.
"""

import json
import statistics
import sys
from pathlib import Path

PAIRS = range(1, 6)
LIMITS = {"callsPerSecond": -3, "p99Ms": 10, "cpuMsPerCall": 3}
NAMES = {"callsPerSecond": "calls/s", "p50Ms": "p50 ms", "p99Ms": "p99 ms", "cpuMsPerCall": "CPU ms per call",
         "first5sP99Ms": "p99 ms, first 5 s", "maxMs": "slowest call, ms"}
LIMIT_BYTES = 8 * 1024 * 1024
median = statistics.median


def load(d, side, i):
    return json.loads((d / f"{side}-{i}.json").read_text())


def steal(path):
    lines = path.read_text().splitlines()
    names = next(line.split() for line in lines if " us " in f" {line} ")
    rows = [line.split() for line in lines if line.strip()[:1].isdigit()][1:]
    return statistics.mean(float(r[names.index("st")]) for r in rows)


def kept(d):
    s = [steal(d / f"{side}-{i}.vmstat") for side in ("base", "pr") for i in PAIRS]
    ok = statistics.mean(s) <= 2 and sum(x > 5 for x in s) < 2
    print(f"{d.name}: {'kept' if ok else 'DISCARDED'}, CPU steal {statistics.mean(s):.2f} % on average, "
          f"{max(s):.2f} % in the worst run.")
    return ok


def worse(metric, pairs):
    limit = LIMITS.get(metric)
    if limit is None:
        return None
    beyond = [p < limit if limit < 0 else p > limit for p in pairs]
    m = median(pairs)
    return (m < limit if limit < 0 else m > limit) and sum(beyond) >= 4


def table(machines, cells, metrics):
    """`cells(run)` is `{cell: {metric: value}}`. Prints the table; answers the failures."""
    data = {d.name: {s: [cells(load(d, s, i)) for i in PAIRS] for s in ("base", "pr")} for d in machines}
    print("\n| state of the ring | measure | before | after | change | change per machine | |")
    print("|---|---|---|---|---|---|---|")
    failed, opened = [], []
    for cell in next(iter(data.values()))["base"][0]:
        for metric in metrics:
            base, pr, per, bad = [], [], [], 0
            for sides in data.values():
                b, p = ([run[cell][metric] for run in sides[s]] for s in ("base", "pr"))
                pairs = [100 * (y / x - 1) for x, y in zip(b, p)]
                base += b
                pr += p
                per.append(median(pairs))
                bad += bool(worse(metric, pairs))
            flag = "" if metric in LIMITS else "not judged"
            if bad >= 2:
                flag = "WORSE"
                failed.append(f"{cell}: {NAMES[metric]}")
            elif bad == 1:
                flag = "open"
                opened.append(f"{cell}: {NAMES[metric]}")
            print(f"| {cell} | {NAMES[metric]} | {median(base):.2f} | {median(pr):.2f} | "
                  f"{100 * (median(pr) / median(base) - 1):+.1f} % | {', '.join(f'{x:+.1f} %' for x in per)} | {flag} |")
    return failed, opened


def errors(machines, rows):
    out = {s: sum(r["errors"] + r["warmErrors"] for d in machines for i in PAIRS for r in rows(load(d, s, i)))
           for s in ("base", "pr")}
    print(f"\nRequest errors: base {out['base']}, branch {out['pr']}.")
    return ["request errors"] if out["pr"] > out["base"] else []


def verdict(machines, failed, opened):
    if len(machines) < 2:
        return print("\nINCONCLUSIVE: fewer than two machines without heavy steal.")
    print("\n" + ("FAILED: " + "; ".join(failed) if failed else "PASSED") + (f". OPEN: {'; '.join(opened)}" if opened else ""))


def cost(dirs):
    machines = [d for d in dirs if kept(d)] or dirs

    def cells(run):
        out = {}
        for cell, rows in run.items():
            calls = sum(r["calls"] for r in rows)
            out[cell] = {
                "callsPerSecond": calls / sum(r["seconds"] for r in rows),
                "p50Ms": median(r["p50Ms"] for r in rows),
                "p99Ms": median(r["p99Ms"] for r in rows),
                "cpuMsPerCall": sum(r["cpuMsPerCall"] * r["calls"] for r in rows) / calls,
            }
        return out

    failed, opened = table(machines, cells, ("callsPerSecond", "p50Ms", "p99Ms", "cpuMsPerCall"))
    failed += errors(machines, lambda run: [r for rows in run.values() for r in rows])
    verdict(machines, failed, opened)


def oldring(dirs):
    machines = [d for d in dirs if kept(d)] or dirs
    print("\n| ms of the first 60 calls / slowest of them / MB after 1,000 | machine by machine, 5 runs each |\n|---|---|")
    failed, first60 = [], {}
    for side in ("base", "pr"):
        cellsOut = []
        for d in machines:
            for i in PAIRS:
                calls = load(d, side, i)["probe"]
                size = load(d, side, i)["after1000"]
                first60.setdefault((d.name, side), []).append(sum(c["ms"] for c in calls))
                cellsOut.append(f"{sum(c['ms'] for c in calls):.0f} / {max(c['ms'] for c in calls):.0f} / {size / 1e6:.1f}")
                if side == "pr" and size > LIMIT_BYTES:
                    failed.append(f"{d.name} run {i}: the ring stayed over 8 MiB")
        print(f"| {side} | {', '.join(cellsOut)} |")
    slower = [100 * (median(first60[d.name, "pr"]) / median(first60[d.name, "base"]) - 1) for d in machines]
    print("\nThe first 60 calls together: " + ", ".join(f"{x:+.1f} %" for x in slower) + " by machine.")
    if sum(x > 10 for x in slower) >= 2:
        failed.append("the first 60 calls on an old ring")
    sizes = [load(d, "pr", 1)["probe"] for d in machines]
    print("\nEvent data in the branch's ring after every sixth of the first 60 calls, MB: "
          + "; ".join(", ".join(f"{c['ringDataBytes'] / 1e6:.1f}" for c in s[::6]) for s in sizes))
    bad, opened = table(machines, lambda run: {"old ring, 16 writers": run["load"]},
                        ("callsPerSecond", "p50Ms", "p99Ms", "cpuMsPerCall", "first5sP99Ms", "maxMs"))
    failed += bad + errors(machines, lambda run: [run["load"]])
    verdict(machines, failed, opened)


def disk(dirs):
    figures = {
        "event ring, MB": lambda p: median(x["ringBytes"] for x in p["nodes"]) / 1e6,
        "events in the ring": lambda p: median(x["ringEvents"] for x in p["nodes"]),
        "snapshots per node, MB": lambda p: median(x["snapshots"] for x in p["nodes"]) / 1e6,
        "disk per node, MB": lambda p: median(x["total"] for x in p["nodes"]) / 1e6,
        "disk of 3 nodes per billed byte": lambda p: sum(x["total"] for x in p["nodes"]) / max(p["billed"], 1),
    }
    must = {"event ring, MB": -50, "snapshots per node, MB": -20, "disk per node, MB": -10}
    print("| events | when | measure | before | after | change | each run | |\n|---|---|---|---|---|---|---|---|")
    failed = []
    for kind, size in (("wiki", "about 5 kB"), ("chat", "about 230 B")):
        runs = [[json.loads((d / f"{s}-{kind}.json").read_text()) for s in ("base", "pr")] for d in dirs]
        for when in runs[0][0]:
            for name, f in figures.items():
                pairs = [(f(b[when]), f(p[when])) for b, p in runs]
                change = [100 * (p / b - 1) for b, p in pairs]
                flag = "not judged"
                if name in must:
                    gain = kind == "wiki" and when == "ten minutes later"
                    ok = all(c <= must[name] for c in change) if gain else sum(c > 5 for c in change) < 2
                    if gain and name.startswith("event ring"):
                        ok = ok and all(p <= LIMIT_BYTES / 1e6 for _, p in pairs)
                    flag = "" if ok else "FAILED"
                    if not ok:
                        failed.append(f"{kind}, {when}: {name}")
                print(f"| {size} | {when} | {name} | {median(b for b, _ in pairs):.2f} | {median(p for _, p in pairs):.2f} | "
                      f"{median(change):+.1f} % | {', '.join(f'{c:+.1f} %' for c in change)} | {flag} |")
        tags = runs[0][1]["ten minutes later"]["nodes"][0]["stateByTag"]
        print(f"\nBranch, {kind}, run 1, node 1, state rows by tag (rows, bytes): {json.dumps(tags)}\n")
        if kind == "wiki":
            print("| events | when | measure | before | after | change | each run | |\n|---|---|---|---|---|---|---|---|")
    print("FAILED: " + "; ".join(failed) if failed else "PASSED")


if __name__ == "__main__":
    {"cost": cost, "disk": disk, "oldring": oldring}[sys.argv[1]]([Path(p) for p in sys.argv[2:]])
