"""Three questions the first run left open. It FAILED its rules, and that verdict stays.

Round 2 asks them again of the branch that trims a small step per write; the rules below are the
ones written before the follow-up, and compare.py's are the first run's, unchanged. The figure to
beat is `settled`, `trims, 1 writers`: a write on a full ring costs about what it did before.
Two mistakes of the follow-up are corrected: its last calls ran behind live receipts, which held
the ring over the limit, and it divided by a billing gauge that had not sampled yet.

    followup.py snapshots|series|settled DIR [DIR ...]

- snapshots: the first run measured before two of the three nodes had taken a snapshot since the
  trim. Once every node has, are the first run's gains there in every run: ring data at most 8 MiB
  and 50 % smaller, snapshots 20 % smaller, the node's disk 10 % smaller?
- series: 16 writers on an old ring were slower for 20 s after the feature turned on. Does it end?
  It has ended when, over the last 60 s of 120, calls/s are at most 3 % lower and CPU per call at
  most 3 % higher on at least two of the three machines (medians of two runs a side).
- settled: 1 writer's CPU per call swung from 5 to 37 ms on one binary. A minute after the fills,
  is it over 3 % higher in at least 4 of 5 pairs on two machines, `trims` and `held` apart?
"""

import json
import statistics
import sys
from pathlib import Path

KEY = 21  # a ring row's key: `inspect` counts it, the limit does not
LIMIT = 8 * 1024 * 1024
median = statistics.median


def load(d, name):
    return json.loads((d / f"{name}.json").read_text())


def change(base, pr):
    return 100 * (pr / base - 1)


def snapshots(dirs):
    ok = True
    figures = {"ring data": (-50, lambda x: x["ringBytes"] - KEY * x["ringEvents"]),
               "snapshots": (-20, lambda x: x["snapshots"]), "disk": (-10, lambda x: x["total"])}
    print("| when | measure per node | run | before, MB (3 nodes) | after, MB (3 nodes) | change of the median |\n|---|---|---|---|---|---|")
    for d in dirs:
        base, pr = load(d, "base"), load(d, "pr")
        for when in base:
            for name, (must, f) in figures.items():
                b, p = ([f(x) for x in side[when]["nodes"]] for side in (base, pr))
                c = change(median(b), median(p))
                if when.startswith("after every"):
                    ok = ok and c <= must and (name != "ring data" or max(p) <= LIMIT)
                print(f"| {when} | {name} | {d.name} | {', '.join(f'{x / 1e6:.2f}' for x in b)} | "
                      f"{', '.join(f'{x / 1e6:.2f}' for x in p)} | {c:+.1f} % |")
        b, p = (list(side.values())[-1] for side in (base, pr))
        if not (b["billed"] and p["billed"]):
            continue
        ratio = [sum(x["total"] for x in s["nodes"]) / s["billed"] for s in (b, p)]
        print(f"| last | disk of 3 nodes per billed byte | {d.name} | {ratio[0]:.1f} | {ratio[1]:.1f} | {change(*ratio):+.1f} % |")
    print("\nThe gains are there in every run." if ok else "\nNOT every gain is there in every run.")


def series(dirs):
    ended = 0
    print("| machine | seconds | calls/s before | after | change | CPU ms per call before | after | change |\n|---|---|---|---|---|---|---|---|")
    for d in dirs:
        runs = {s: [load(d, f"{s}-{i}") for i in (1, 2)] for s in ("base", "pr")}
        for first, last in [(0, 1), (1, 2), (2, 4), (4, 8), (8, 12), (12, 24)]:
            rate, cpu = [], []
            for s in ("base", "pr"):
                parts = [r[first:last] for r in runs[s]]
                calls = [sum(w["calls"] for w in p) for p in parts]
                rate.append(median(c / sum(w["seconds"] for w in p) for c, p in zip(calls, parts)))
                cpu.append(median(sum(w["cpuMsPerCall"] * w["calls"] for w in p) / c for c, p in zip(calls, parts)))
            print(f"| {d.name} | {first * 5} to {last * 5} | {rate[0]:.0f} | {rate[1]:.0f} | {change(*rate):+.1f} % | "
                  f"{cpu[0]:.2f} | {cpu[1]:.2f} | {change(*cpu):+.1f} % |")
        ended += change(*rate) >= -3 and change(*cpu) <= 3
    print(f"\nThe slowdown has ended on {ended} of {len(dirs)} machines: " + ("it ENDS." if ended >= 2 else "it does NOT end within 120 s."))


def settled(dirs):
    print("| state | machine | CPU ms per call, 5 pairs, before to after | median change | calls/s, median change |\n|---|---|---|---|---|")
    for cell in ("trims, 1 writers", "held, 1 writers"):
        worse = 0
        for d in dirs:
            def of(side, metric):
                return [median(r[metric] for r in load(d, f"{side}-{i}")[cell]) for i in range(1, 6)]
            b, p = of("base", "cpuMsPerCall"), of("pr", "cpuMsPerCall")
            pairs = [change(x, y) for x, y in zip(b, p)]
            worse += median(pairs) > 3 and sum(c > 3 for c in pairs) >= 4
            rate = median(change(x, y) for x, y in zip(of("base", "callsPerSecond"), of("pr", "callsPerSecond")))
            print(f"| {cell} | {d.name} | {', '.join(f'{x:.2f} to {y:.2f}' for x, y in zip(b, p))} | {median(pairs):+.1f} % | {rate:+.1f} % |")
        print(f"\n{cell}: {'WORSE' if worse >= 2 else 'not worse by the rule'} ({worse} of {len(dirs)} machines).\n")


{"snapshots": snapshots, "series": series, "settled": settled}[sys.argv[1]]([Path(p) for p in sys.argv[2:]])
