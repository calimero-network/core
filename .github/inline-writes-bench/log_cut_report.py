"""Reads what log_cut.py wrote, and judges it:
log_cut_report.py machine DIR           one machine's table, and DIR/machine.json
log_cut_report.py verdict DIR [DIR ..]  every case over its machines; ends with 1 on a WORSE or a gap

The rule, written before the first run:

- Five pairs a case on each machine, at least two machines kept. A machine is kept if CPU steal
  is at most 2 % on average over its runs, and above 5 % in at most one.
- Limits: writes/s, 3 % fewer; CPU a write, 3 % more; p99, 10 % higher. A figure is worse on a
  machine when at least four of its five pairs are past the limit.
- Such a figure counts only if it is steady: of the five pairs' differences the middle three lie
  within twice its limit of each other (6, 6 and 20 points). One that is not is shown as such,
  and is neither passed nor failed.
- WORSE: worse on two machines, or more failed writes on the change than on the base on two.
  OPEN: worse on one, or steady on fewer than two. Otherwise WITHIN THE LIMIT.
- Every other figure has no limit. It is reported as CLEAR when at least four of five pairs go
  one way and the two sides' ranges do not meet, on two machines; else NOT CLEAR.
- INCOMPLETE: fewer than five pairs, or fewer than two machines kept. Run it again.
"""

import json
import statistics
import sys
from pathlib import Path

PAIRS, MACHINES = 5, 2
CASES = ("rest", "rest-large", "away", "load", "transfer", "due", "disk")
# What a figure's name holds: its limit in percent, and which way is worse.
LIMITS = {"writes/s": (3, -1), "CPU ms a write": (3, 1), "p99 ms": (10, 1)}


def limit_of(name):
    return next((limit for part, limit in LIMITS.items() if part in name), None)


def change(a, b):
    return 100 * (b / a - 1) if a else 0.0 if a == b else float("inf")


def judge(name, base, pr):
    """A figure on one machine, in a word."""
    pairs = [change(b, p) for b, p in zip(base, pr)]
    most = max(1, len(pairs) - 1)
    if limit := limit_of(name):
        percent, bad = limit
        past = sum(bad * p > percent for p in pairs)
        if len(pairs) >= PAIRS and sorted(pairs)[-2] - sorted(pairs)[1] > 2 * percent:
            return f"not steady, {past} of {len(pairs)} past the limit"
        return "worse" if past >= most else "within"
    if max(sum(p > 0 for p in pairs), sum(p < 0 for p in pairs)) >= most:
        if min(pr) > max(base):
            return "more"
        if max(pr) < min(base):
            return "less"
    return "not clear"


def shown(x):
    return f"{x:.0f}" if abs(x) >= 1000 else f"{x:.3g}"


def machine(d):
    got = json.loads((d / "runs.json").read_text())
    sides = {s: sorted((r for r in got["runs"] if r["side"] == s), key=lambda r: r["pair"]) for s in ("base", "pr")}
    pairs = min(map(len, sides.values()))
    steal = [r["steal"] for r in got["runs"]]
    kept = statistics.mean(steal) <= 2 and sum(s > 5 for s in steal) < 2
    rows = {}
    for name in sides["base"][0]["figures"]:
        base, pr = ([r["figures"][name] for r in sides[s][:pairs]] for s in ("base", "pr"))
        rows[name] = {"base": base, "pr": pr, "is": judge(name, base, pr)}
    (d / "machine.json").write_text(json.dumps({"case": got["case"], "machine": d.name, "kept": kept, "pairs": pairs, "rows": rows}, indent=1))
    print(f"### {got['case']}, {d.name}: {pairs} pairs, {'kept' if kept else 'DISCARDED for CPU steal'}\n")
    print(f"CPU steal {statistics.mean(steal):.2f} % on average, {max(steal):.2f} % in the worst run.\n")
    print("| figure | base: median (range) | change: median (range) | difference | the pairs | limit | |\n|---|---|---|---|---|---|---|")
    for name, r in rows.items():
        sides_ = [f"{shown(statistics.median(v))} ({shown(min(v))} to {shown(max(v))})" for v in (r["base"], r["pr"])]
        limit = limit_of(name)
        print(f"| {name} | {sides_[0]} | {sides_[1]} | {change(statistics.median(r['base']), statistics.median(r['pr'])):+.1f} % | "
              f"{', '.join(f'{change(b, p):+.0f}' for b, p in zip(r['base'], r['pr']))} | "
              f"{f'{limit[0] * limit[1]:+d} %' if limit else ''} | {r['is'].upper() if r['is'] == 'worse' else r['is']} |")
    print()


def verdict(dirs):
    cases, bad = {c: [] for c in CASES}, False
    for report in (d / "machine.json" for d in dirs):
        if report.exists():  # else its job failed, and it does not count
            m = json.loads(report.read_text())
            cases[m["case"]].append(m)
    for case, machines in cases.items():
        kept = [m for m in machines if m["kept"] and m["pairs"] >= PAIRS]
        print(f"### {case}: {len(kept)} of {len(machines)} machines count\n")
        if len(kept) < MACHINES:
            bad = True
            print("INCOMPLETE: run it again.\n")
            continue
        print("| figure | base: medians | change: medians | verdict |\n|---|---|---|---|")
        for name in kept[0]["rows"]:
            rows = [m["rows"][name] for m in kept]
            said = [r["is"] for r in rows]
            failed = name == "errors" and sum(sum(r["pr"]) > sum(r["base"]) for r in rows) >= MACHINES
            if failed or said.count("worse") >= MACHINES:
                bad, word = True, "**WORSE**"
            elif limit_of(name):
                fine = "worse" not in said and said.count("within") >= MACHINES
                word = "within the limit" if fine else f"OPEN ({'; '.join(said)})"
            else:
                word = next((f"clear: {w}" for w in ("more", "less") if said.count(w) >= MACHINES), "not clear")
            medians = [", ".join(shown(statistics.median(r[s])) for r in rows) for s in ("base", "pr")]
            print(f"| {name} | {medians[0]} | {medians[1]} | {word} |")
        print()
    return bad


if sys.argv[1] == "machine":
    machine(Path(sys.argv[2]))
else:
    sys.exit(verdict([Path(a) for a in sys.argv[2:]]))
