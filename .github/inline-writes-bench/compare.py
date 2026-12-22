"""Compares the pairs of `request_latency --follower-load` reports, or judges all machines.

    compare.py machine DIR             a table for one machine, and DIR/machine.json
    compare.py verdict DIR [DIR ...]   the judgement over every machine's machine.json

The rules, written before any result was seen:

- A machine is discarded when CPU steal averages over 2 % across its 10 measured runs, or over
  5 % in two or more of them. Fewer than two machines left: inconclusive.
- Judged: calls/s and p99 of 16 and of 64 writers spread over the two followers; p99 of a client
  calling through a follower while 16 writers load the leader; p99 of a client calling through a
  follower with nothing else running. The other figures are reported, not judged.
- A judged figure is worse on a machine when its median over the 5 runs is at least 10 % higher
  (p99) or more than 3 % lower (calls/s), and at least 4 of the 5 pairs point that way.
- Worse on at least two machines, or more request errors on the branch than on the base on any
  kept machine: do not merge, find the cause first.
- Worse on one machine only: open, reported with its five pairs.
- Otherwise: the follower path is clear.
"""

import json
import statistics
import sys
from pathlib import Path

PAIRS = range(1, 6)
SIDES = ("base", "pr")
JUDGED = {
    "followers, 16 writers: calls/s": "rate",
    "followers, 16 writers: p99 ms": "p99",
    "followers, 64 writers: calls/s": "rate",
    "followers, 64 writers: p99 ms": "p99",
    "beside a busy leader: p99 ms": "p99",
    "nothing else running: p99 ms": "p99",
}


def vmstat(path):
    """The mean steal of a run and the mean idle of its 25 busiest seconds, in percent."""
    lines = path.read_text().splitlines()
    names = next(line.split() for line in lines if " us " in f" {line} ")
    rows = [line.split() for line in lines if line.strip()[:1].isdigit()]
    rows = rows[1:]  # the first sample is an average since boot
    steal = [float(r[names.index("st")]) for r in rows]
    idle = sorted(float(r[names.index("id")]) for r in rows)[:25]
    return statistics.mean(steal), statistics.mean(idle)


def measures(r):
    out = {}
    for w in r["followerWrites"]:
        name = f"followers, {w['writers']} writers"
        out[f"{name}: calls/s"] = w["callsPerSecond"]
        out[f"{name}: p50 ms"] = w["p50Ms"]
        out[f"{name}: p99 ms"] = w["p99Ms"]
    for name, row in (("beside a busy leader", r["beside"]), ("nothing else running", r["alone"])):
        out[f"{name}: p50 ms"] = row["p50Ms"]
        out[f"{name}: p99 ms"] = row["p99Ms"]
    out["the busy leader's 16 writers: calls/s"] = r["besideWriters"]["callsPerSecond"]
    return out


def errors_of(r):
    return sum(x["errors"] for x in [*r["followerWrites"], r["beside"], r["alone"], r["besideWriters"]])


def worse(name, row):
    kind = JUDGED.get(name)
    if kind == "p99":
        return row["change"] >= 10 and sum(p > 0 for p in row["pairs"]) >= 4
    if kind == "rate":
        return row["change"] < -3 and sum(p < 0 for p in row["pairs"]) >= 4
    return False


def machine(d):
    runs = {s: [json.loads((d / f"{s}-{i}.json").read_text()) for i in PAIRS] for s in SIDES}
    assert all(r["sysReadLeaseMs"] == 50 for s in SIDES for r in runs[s])
    got = {s: [measures(r) for r in runs[s]] for s in SIDES}
    assert JUDGED.keys() <= got["base"][0].keys()
    errors = {s: sum(errors_of(r) for r in runs[s]) for s in SIDES}
    cpu = {f"{s}-{i}": vmstat(d / f"{s}-{i}.vmstat") for s in SIDES for i in PAIRS}
    steal = [c[0] for c in cpu.values()]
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
    out = {"machine": d.name, "kept": kept, "steal": statistics.mean(steal), "errors": errors, "rows": rows}
    (d / "machine.json").write_text(json.dumps(out, indent=1))
    print(f"### {d.name}: {'kept' if kept else 'DISCARDED for CPU steal'}\n")
    print(f"Steal {out['steal']:.2f} % on average, {max(steal):.2f} % in the worst run. "
          f"Idle {statistics.mean(c[1] for c in cpu.values()):.1f} % in the busiest 25 s of a run. "
          f"Errors: base {errors['base']}, branch {errors['pr']}.\n")
    print("| measure | base (median) | branch (median) | change | the 5 pairs, base to branch | |")
    print("|---|---|---|---|---|---|")
    for name, r in rows.items():
        pairs = ", ".join(f"{b:.1f} to {p:.1f}" for b, p in zip(r["base"], r["pr"]))
        flag = "WORSE" if worse(name, r) else "" if name in JUDGED else "not judged"
        print(f"| {name} | {statistics.median(r['base']):.2f} | {statistics.median(r['pr']):.2f} "
              f"| {r['change']:+.1f} % | {pairs} | {flag} |")
    print()


def verdict(dirs):
    all_ = [json.loads((d / "machine.json").read_text()) for d in dirs]
    kept = [m for m in all_ if m["kept"]]
    print(f"{len(kept)} of {len(all_)} machines kept.")
    if len(kept) < 2:
        return print("INCONCLUSIVE: fewer than two machines without heavy steal.")
    where = {n: [m["machine"] for m in kept if worse(n, m["rows"][n])] for n in JUDGED}
    harm = [n for n, on in where.items() if len(on) >= 2]
    harm += [f"request errors on {m['machine']}" for m in kept if m["errors"]["pr"] > m["errors"]["base"]]
    if harm:
        print("DO NOT MERGE, find the cause first: " + "; ".join(harm))
    for name, on in where.items():
        if len(on) == 1:
            print(f"OPEN: {name}, worse on {on[0]} only")
    if not harm and not any(where.values()):
        print("CLEAR: the follower path is not worse.")


if sys.argv[1] == "machine":
    machine(Path(sys.argv[2]))
else:
    verdict([Path(a) for a in sys.argv[2:]])
