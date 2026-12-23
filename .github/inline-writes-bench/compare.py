"""Compares the pairs of `request_latency` reports of one machine, or judges all machines.

    compare.py machine DIR             a table for one machine, and DIR/machine.json
    compare.py verdict DIR [DIR ...]   the judgement over every machine's machine.json

The rules, the same for every comparison and never changed after a result was seen:

- A machine is discarded when CPU steal averages over 2 % across its measured runs, or over 5 %
  in two or more of them. Fewer than two machines left: inconclusive.
- Judged: every calls/s and every p99. A figure is worse on a machine when its median over the 5
  runs is more than 3 % lower (calls/s) or at least 10 % higher (p99), and better when it is at
  least 5 % higher or 10 % lower, each with at least 4 of the 5 pairs that way.
- CPU ms per call (the node processes', where they run apart from the bench) is judged too: worse
  when its median is more than 3 % higher, better when at least 5 % lower, 4 of 5 pairs that way.
- Raft messages per second between the nodes: worse when at least 10 % higher, better when 10 % lower.
- Idle, no writes: the nodes' CPU and Raft messages per second are worse when the change's median is
  above the highest of the base's 5 runs, with no allowance.
- IDLE CPU, 1,000 apps, measured over 90 s (12 s in run 51242735280): met when it is above the
  highest of the base's 5 runs on at most one machine, and the median of the machines' changes is
  at most 2 % up. This decides, not that earlier run; both are reported.
- FIRST WRITE: a write to a sleeping group (every 5 s) must have a p50 at least 40 % lower, in 4 of
  5 pairs, on 4 of 6 machines; else the change is not made.
- WORSE: worse on at least two machines, or more request errors or crashes on the change than on
  the base on any kept machine. Find the cause before a merge.
- OPEN: worse on one machine only. Report it with its five pairs.
- GAIN: better on at least two machines. No line at all: no clear change.
"""

import json
import statistics
import sys
from pathlib import Path

PAIRS = range(1, 6)
SIDES = ("base", "pr")


def vmstat(path):
    """The mean steal of a run and the mean idle of its 25 busiest seconds, in percent."""
    lines = path.read_text().splitlines()
    names = next(line.split() for line in lines if " us " in f" {line} ")
    rows = [line.split() for line in lines if line.strip()[:1].isdigit()]
    rows = rows[1:]  # the first sample is an average since boot
    steal = [float(r[names.index("st")]) for r in rows]
    idle = sorted(float(r[names.index("id")]) for r in rows)[:25]
    return statistics.mean(steal), statistics.mean(idle)


def load(name, w):
    return {f"{name}: calls/s": w["callsPerSecond"], f"{name}: p50 ms": w["p50Ms"], f"{name}: p99 ms": w["p99Ms"]}


def served(name, w):
    cpu = {f"{name}: CPU ms per call": w["cpuMsPerCall"]} if w["cpuMsPerCall"] else {}
    sent = {f"{name}: Raft messages/s": w["raftMessagesPerCall"] * w["callsPerSecond"]} if w.get("raftMessagesPerCall") else {}
    return load(name, w) | cpu | sent


def latency(name, r):
    return {f"{name}: p50 ms": r["p50Ms"], f"{name}: p99 ms": r["p99Ms"]}


def measures(report):
    """Every figure of a report, by name, and its request errors."""
    parts = [(latency, r["kind"], r) for r in report.get("rows", [])]
    parts += [(load, f"leader, {w['writers']} writers", w) for w in report.get("writes", [])]
    parts += [(load, f"followers, {w['writers']} writers", w) for w in report.get("followerWrites", [])]
    parts += [(served, w["name"], w) for w in report.get("loads", [])]
    if "alone" in report:
        parts += [
            (latency, "call (follower), nothing else running", report["alone"]),
            (latency, "call (follower) beside a busy leader", report["beside"]),
            (load, "the busy leader's 16 writers", report["besideWriters"]),
        ]
    out = {}
    if idle := report.get("idle"):
        out |= {
            f"idle, {idle['idleApps']} apps: CPU ms/s": idle["cpuMsPerSecond"],
            f"idle, {idle['idleApps']} apps: Raft messages/s": idle["raftMessagesPerSecond"],
        }
    for shape, name, part in parts:
        out |= shape(name, part)
    return out, sum(part["errors"] for _, _, part in parts)


def change_of(name, row):
    """-1 when `name` is worse, 1 when better, else 0."""
    up = sum(p > 0 for p in row["pairs"]) >= 4
    down = sum(p < 0 for p in row["pairs"]) >= 4
    if name.startswith("idle, "):
        pr = statistics.median(row["pr"])
        return -1 if pr > max(row["base"]) else 1 if pr < min(row["base"]) else 0
    if name.endswith("calls/s"):
        return -1 if row["change"] < -3 and down else 1 if row["change"] >= 5 and up else 0
    if name.endswith(("p99 ms", "Raft messages/s")):
        return -1 if row["change"] >= 10 and up else 1 if row["change"] <= -10 and down else 0
    if name.endswith("CPU ms per call"):
        return -1 if row["change"] > 3 and up else 1 if row["change"] <= -5 and down else 0
    return 0


def machine(d):
    suites = sorted({p.stem.split("-", 2)[2] for p in d.glob("base-1-*.json")})
    assert suites, f"no reports in {d}"
    got, errors = {s: [{} for _ in PAIRS] for s in SIDES}, dict.fromkeys(SIDES, 0)
    cpu = []
    for side in SIDES:
        for i in PAIRS:
            for suite in suites:
                report = json.loads((d / f"{side}-{i}-{suite}.json").read_text())
                assert report["sysReadLeaseMs"] == 50
                figures, failed = measures(report)
                got[side][i - 1] |= figures
                errors[side] += failed
                cpu.append(vmstat(d / f"{side}-{i}-{suite}.vmstat"))
    exits = [line.split()[0] for line in (d / "exits.txt").read_text().splitlines()]
    crashes = {s: exits.count(s) for s in SIDES}
    steal = [c[0] for c in cpu]
    kept = statistics.mean(steal) <= 2 and sum(x > 5 for x in steal) < 2
    rows = {}
    for name in got["base"][0]:
        base, pr = ([m[name] for m in got[s]] for s in SIDES)
        rows[name] = {
            "base": base,
            "pr": pr,
            "change": 100 * (statistics.median(pr) / statistics.median(base) - 1),
            "pairs": [100 * (p / b - 1) for b, p in zip(base, pr)],
        }
    out = {"machine": d.name, "kept": kept, "errors": errors, "crashes": crashes, "rows": rows}
    (d / "machine.json").write_text(json.dumps(out, indent=1))
    print(f"### {d.name}: {'kept' if kept else 'DISCARDED for CPU steal'}\n")
    print(f"Steal {statistics.mean(steal):.2f} % on average, {max(steal):.2f} % in the worst run. "
          f"Idle {statistics.mean(c[1] for c in cpu):.1f} % in the busiest 25 s of a run. "
          f"Errors: base {errors['base']}, change {errors['pr']}. "
          f"Crashes: base {crashes['base']}, change {crashes['pr']}.\n")
    print("| figure | base (median) | change (median) | difference | the 5 pairs, base to change | |")
    print("|---|---|---|---|---|---|")
    for name, r in rows.items():
        pairs = ", ".join(f"{b:.2f} to {p:.2f}" for b, p in zip(r["base"], r["pr"]))
        flag = {-1: "WORSE", 1: "better", 0: ""}[change_of(name, r)]
        print(f"| {name} | {statistics.median(r['base']):.2f} | {statistics.median(r['pr']):.2f} "
              f"| {r['change']:+.1f} % | {pairs} | {flag} |")
    print()


def verdict(dirs):
    all_ = [json.loads((d / "machine.json").read_text()) for d in dirs]
    kept = [m for m in all_ if m["kept"]]
    print(f"{len(kept)} of {len(all_)} machines kept.")
    if len(kept) < 2:
        return print("INCONCLUSIVE: fewer than two machines without heavy steal.")
    for what in ("errors", "crashes"):
        for m in kept:
            if m[what]["pr"] > m[what]["base"]:
                print(f"WORSE: {what} on {m['machine']}: base {m[what]['base']}, change {m[what]['pr']}")
    first = [m["rows"][n] for m in kept for n in m["rows"] if "each written every 5000 ms: p50 ms" in n]
    if first:
        fell = sum(r["change"] <= -40 and sum(p < 0 for p in r["pairs"]) >= 4 for r in first)
        print(f"FIRST WRITE: {'met' if fell >= 4 else 'NOT met'}, p50 at least 40 % lower on {fell} of {len(first)} machines")
    name = "idle, 1000 apps: CPU ms/s"
    if name in kept[0]["rows"]:
        above = [m["machine"] for m in kept if change_of(name, m["rows"][name]) < 0]
        middle = statistics.median(m["rows"][name]["change"] for m in kept)
        met = len(above) <= 1 and middle <= 2
        print(f"IDLE CPU: {'met' if met else 'NOT met'}, above the base's highest run on {len(above)} "
              f"of {len(kept)} machines, median change {middle:+.1f} %")
    for name in kept[0]["rows"]:
        moved = {m["machine"]: change_of(name, m["rows"][name]) for m in kept}
        worse = [m for m, c in moved.items() if c < 0]
        better = [m for m, c in moved.items() if c > 0]
        if len(worse) >= 2:
            print(f"WORSE: {name} on {', '.join(worse)}")
        elif worse:
            print(f"OPEN: {name} on {worse[0]} only")
        if len(better) >= 2:
            print(f"GAIN: {name} on {', '.join(better)}")


if sys.argv[1] == "machine":
    machine(Path(sys.argv[2]))
else:
    verdict([Path(a) for a in sys.argv[2:]])
