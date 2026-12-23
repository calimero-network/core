"""Compares the pairs of `request_latency` reports of one machine, or judges all machines.

    compare.py machine DIR             a table for one machine, and DIR/machine.json
    compare.py verdict DIR [DIR ...]   the judgement over every machine's machine.json

The rules, the same for every comparison and never changed after a result was seen:

- A machine is discarded when CPU steal averages over 2 % across its measured runs, or over 5 %
  in two or more of them.
- A figure is judged on a machine only when the base was steady there: its 5 runs lie within 15 %
  of their median, from lowest to highest, and within 20 % for a p99. Why 20: where the base's
  calls/s was steady before, its p99 spread was 3 to 10 %, or 60 % and more; 20 is twice the
  largest of the first. This reads the base alone, never the change.
- Fewer than three machines left for a figure: INCONCLUSIVE for it, with no verdict.
- Judged: every calls/s, every p99 and every CPU figure. A figure is worse on a machine when its median over the 5
  runs is more than 3 % lower (calls/s) or at least 10 % higher (p99, CPU), and better when it is at
  least 5 % higher (calls/s), 10 % lower (p99) or 5 % lower (CPU), each with at least 4 of the 5 pairs that way.
- The heavy suite has limits of its own. Worse is: calls/s more than 5 % lower, CPU per call more than
  5 % higher, a p99 at least 10 % higher (5 % was asked for; five pairs cannot tell it from the 20 %
  a steady base's p99 may vary by). Beside heavy apps only the p99 of the light writes and of `me`
  is judged.
- WORSE: worse on at least two machines, or more request errors or crashes on the change than on
  the base on any kept machine. Find the cause before a merge.
- OPEN: worse on one machine only. Report it with its five pairs.
- GAIN: better on at least two machines.
"""

import json
import statistics
import sys
from pathlib import Path

PAIRS = range(1, 6)
STEADY = 15  # percent
STEADY_P99 = 20  # percent
MACHINES = 3  # steady ones a figure needs
SIDES = ("base", "pr")
HEAVY = "heavy suite: "
BESIDE = "beside "
NOTED = {"attempts": "attempts", "attempts cut": "cut", "leader moved": "leaderMoved"}
SIZES = ("cpuMsFor10MFuel", "roundsFor10MFuel", "lingerTimes", "lingerCpuMs", "lingerUnits")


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


def latency(name, r):
    return {f"{name}: p50 ms": r["p50Ms"], f"{name}: p99 ms": r["p99Ms"]}


def costed(name, r):
    if "cpuUsPerCall" in r:
        return load(name, r) | {f"{name}: CPU us": r["cpuUsPerCall"]}
    return latency(name, r) | {f"{name}: CPU ms": r["cpuMs"]}


def heavy(name, r):
    seen = {f"{name}: {what}": r[key] for what, key in NOTED.items()}
    if "light" not in r:
        return load(name, r) | {f"{name}: CPU us": r["cpuUsPerCall"]} | seen
    out = load(f"{name}, light writes", r["light"]) | latency(f"{name}, me (leader)", r["me"])
    if r["others"]:
        out[f"{name}: heavy calls/s, all apps"] = sum(o["callsPerSecond"] for o in r["others"])
    return out | seen


def failed(part):
    nested = [part[k] for k in ("light", "me") if k in part] + part.get("others", [])
    return part.get("errors", 0) + sum(p["errors"] for p in nested)


def measures(report):
    """Every figure of a report, by name, and its request errors."""
    parts = [(latency, r["kind"], r) for r in report.get("rows", [])]
    parts += [(load, f"leader, {w['writers']} writers", w) for w in report.get("writes", [])]
    parts += [(load, f"followers, {w['writers']} writers", w) for w in report.get("followerWrites", [])]
    if "alone" in report:
        parts += [
            (latency, "call (follower), nothing else running", report["alone"]),
            (latency, "call (follower) beside a busy leader", report["beside"]),
            (load, "the busy leader's 16 writers", report["besideWriters"]),
        ]
    parts += [(costed, f"{r['kind']} reads, {r['writers']} clients", r) for r in report.get("reads", [])]
    if "metrics" in report:
        apps, m = f"{report['apps']} apps", report["metrics"]
        parts += [(costed, f"one {kind}, {apps}", m[kind]) for kind in ("scrape", "sample")]
        parts += [
            (load, f"16 writers, {apps}, {'a scrape every 15 s' if w['scraping'] else 'no scrape'}", w)
            for w in m["writes"]
        ]
    if "heavy" in report:
        h = report["heavy"]
        parts += [(heavy, f"{HEAVY}{r['kind']}, {r['writers']} writers", r) for r in h["alone"]]
        parts += [(heavy, f"{HEAVY}{BESIDE}{r['kind']}", r) for r in h["beside"]]
        parts += [(lambda _, r: {f"{HEAVY}{k}": r[k] for k in SIZES}, "", h)]
    out = {}
    for shape, name, part in parts:
        out |= shape(name, part)
    return out, sum(failed(part) for _, _, part in parts)


def spread(row):
    """How far the base's own runs lie apart, in percent of their median."""
    base = row["base"]
    return 100 * (max(base) - min(base)) / statistics.median(base) if statistics.median(base) else 0


def steady(name, row):
    return spread(row) <= (STEADY_P99 if name.endswith("p99 ms") else STEADY)


def judged(name):
    if name.startswith(HEAVY + BESIDE):
        return name.endswith("p99 ms")
    return name.endswith(("calls/s", "p99 ms", ": CPU us", ": CPU ms"))


def change_of(name, row):
    """-1 when `name` is worse, 1 when better, else 0."""
    up = sum(p > 0 for p in row["pairs"]) >= 4
    down = sum(p < 0 for p in row["pairs"]) >= 4
    if not judged(name):
        return 0
    lost, dearer = (-5, 5) if name.startswith(HEAVY) else (-3, 10)
    if name.endswith("calls/s"):
        return -1 if row["change"] < lost and down else 1 if row["change"] >= 5 and up else 0
    if name.endswith("p99 ms"):
        return -1 if row["change"] >= 10 and up else 1 if row["change"] <= -10 and down else 0
    if name.endswith((": CPU us", ": CPU ms")):
        worse = row["change"] > dearer if dearer == 5 else row["change"] >= dearer
        return -1 if worse and up else 1 if row["change"] <= -5 and down else 0
    return 0


def percent(base, change):
    """How much higher `change` is; a cost too small to show in `base` counts as any rise."""
    return 100 * (change / base - 1) if base else 1e9 if change else 0.0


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
            "change": percent(statistics.median(base), statistics.median(pr)),
            "pairs": [percent(b, p) for b, p in zip(base, pr)],
        }
    out = {"machine": d.name, "kept": kept, "errors": errors, "crashes": crashes, "rows": rows}
    (d / "machine.json").write_text(json.dumps(out, indent=1))
    print(f"### {d.name}: {'kept' if kept else 'DISCARDED for CPU steal'}\n")
    print(f"Steal {statistics.mean(steal):.2f} % on average, {max(steal):.2f} % in the worst run. "
          f"Idle {statistics.mean(c[1] for c in cpu):.1f} % in the busiest 25 s of a run. "
          f"Errors: base {errors['base']}, change {errors['pr']}. "
          f"Crashes: base {crashes['base']}, change {crashes['pr']}.\n")
    print("| figure | base (median) | change (median) | difference | base's spread | the 5 pairs, base to change | |")
    print("|---|---|---|---|---|---|---|")
    for name, r in rows.items():
        pairs = ", ".join(f"{b:.2f} to {p:.2f}" for b, p in zip(r["base"], r["pr"]))
        flag = {-1: "WORSE", 1: "better", 0: ""}[change_of(name, r)]
        if judged(name) and not steady(name, r):
            flag = "base not steady"
        print(f"| {name} | {statistics.median(r['base']):.2f} | {statistics.median(r['pr']):.2f} "
              f"| {'-' if r['change'] == 1e9 else format(r['change'], '+.1f') + ' %'} | {spread(r):.0f} % | {pairs} | {flag} |")
    print()


def verdict(dirs):
    all_ = [json.loads((d / "machine.json").read_text()) for d in dirs]
    kept = [m for m in all_ if m["kept"]]
    print(f"{len(kept)} of {len(all_)} machines kept.")
    for what in ("errors", "crashes"):
        for m in kept:
            if m[what]["pr"] > m[what]["base"]:
                print(f"WORSE: {what} on {m['machine']}: base {m[what]['base']}, change {m[what]['pr']}")
    for name in kept[0]["rows"]:
        if not judged(name):
            continue
        spreads = ", ".join(f"{spread(m['rows'][name]):.0f} %" for m in kept)
        usable = [m for m in kept if steady(name, m["rows"][name])]
        if len(usable) < MACHINES:
            print(f"INCONCLUSIVE: {name}: base steady on {len(usable)} machines (its spread: {spreads})")
            continue
        moved = {m["machine"]: change_of(name, m["rows"][name]) for m in usable}
        worse = [m for m, c in moved.items() if c < 0]
        better = [m for m, c in moved.items() if c > 0]
        if len(worse) >= 2:
            print(f"WORSE: {name} on {', '.join(worse)} (base's spread: {spreads})")
        elif worse:
            print(f"OPEN: {name} on {worse[0]} only (base's spread: {spreads})")
        if len(better) >= 2:
            print(f"GAIN: {name} on {', '.join(better)} (base's spread: {spreads})")
        if not worse and len(better) < 2:
            print(f"no clear change: {name} (base's spread: {spreads})")


if sys.argv[1] == "machine":
    machine(Path(sys.argv[2]))
else:
    verdict([Path(a) for a in sys.argv[2:]])
