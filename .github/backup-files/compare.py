"""Judges the pairs of `drive.py` reports by the rule agreed before the first run.

    compare.py machine DIR             a table for one machine, and DIR/machine.json
    compare.py verdict DIR [DIR ...]   the judgement over every machine's machine.json

- A figure is worse on a machine when the change's median over the pairs is over the base's by more
  than its limit, and at least 4 of the 5 pairs are higher.
- A figure that ends in "not judged" is only told.
- A machine is discarded when CPU steal averages over 2 % across its runs, or over 5 % in two or more.
- A p99 is judged over all machines together: the median of the differences within each pair. The
  noise is the median difference, up or down, between any two base runs of one machine; where it is
  over the limit too, the p99 is not decided.
"""

import itertools
import json
import statistics
import sys
from pathlib import Path

SIDES = ("base", "pr")
# figure: (limit, whether in percent of the base, on how many machines it must be worse to fail)
LIMITS = {
    "idle round: CPU s": (0.005, False, 1),
    "average minute: CPU s": (0.01, False, 1),
    "16 writers beside the backup: p99 ms": (20, True, 2),
    "16 writers beside the backup: node CPU ms/call": (10, True, 2),
    "leader's peak memory: MiB": (64, False, 2),
}
MACHINES = 3  # fewer kept: nothing is passed


def steal(path):
    """The mean CPU steal of a run, in percent."""
    lines = path.read_text().splitlines()
    names = next(line.split() for line in lines if " us " in f" {line} ")
    rows = [line.split() for line in lines if line.strip()[:1].isdigit()]
    return statistics.mean(float(r[names.index("st")]) for r in rows[1:])  # the first is since boot


def judged(name, base, pr):
    """"worse", "ok", or nothing for a figure only told or judged over all machines."""
    if name not in LIMITS or "p99" in name:
        return ""
    limit, percent, _ = LIMITS[name]
    middle = statistics.median(base)
    more = statistics.median(pr) - middle
    more = 100 * more / middle if percent else more
    higher = sum(p > b for b, p in zip(base, pr))
    return "worse" if more > limit and higher >= 4 else "ok"


def together(name, kept):
    """Judges a figure over the pairs of every machine: "FAILED", "passed" or "NOT DECIDED"."""
    limit = LIMITS[name][0]
    rows = [m["rows"][name] for m in kept]
    pairs = [100 * (p / b - 1) for r in rows for b, p in zip(r["base"], r["pr"])]
    noise = statistics.median(
        abs(100 * (b / a - 1)) for r in rows for a, b in itertools.combinations(r["base"], 2))
    middle = statistics.median(pairs)
    if len(kept) < MACHINES or noise > limit:
        said = "NOT DECIDED"
    else:
        said = "FAILED" if middle > limit else "passed"
    shown = ", ".join(f"{x:+.0f}" for x in pairs)
    return said, f"{middle:+.1f} % in the middle, base against base {noise:.1f} %; all pairs in %: {shown}"


def machine(d):
    runs = {s: sorted(d.glob(f"{s}-*-backups.json")) for s in SIDES}
    assert len(runs["base"]) == len(runs["pr"]) == 5, f"not five pairs in {d}"
    reports = {s: [json.loads(p.read_text()) for p in runs[s]] for s in SIDES}
    stolen = [steal(p.with_suffix(".vmstat")) for s in SIDES for p in runs[s]]
    kept = statistics.mean(stolen) <= 2 and sum(x > 5 for x in stolen) < 2
    errors = {s: sum(r["errors"] for r in reports[s]) for s in SIDES}
    exits = [line.split()[0] for line in (d / "exits.txt").read_text().splitlines()]
    crashes = {s: exits.count(s) for s in SIDES}
    rows = {}
    for name in reports["base"][0]["figures"]:
        base, pr = ([r["figures"][name] for r in reports[s]] for s in SIDES)
        rows[name] = {"base": base, "pr": pr, "judged": judged(name, base, pr)}
    out = {"machine": d.name, "kept": kept, "errors": errors, "crashes": crashes, "rows": rows}
    (d / "machine.json").write_text(json.dumps(out, indent=1))
    print(f"### {d.name}: {'kept' if kept else 'DISCARDED for CPU steal'}\n")
    print(f"Steal {statistics.mean(stolen):.2f} % on average. Errors: base {errors['base']}, change {errors['pr']}. "
          f"Crashes: base {crashes['base']}, change {crashes['pr']}.\n")
    print("| figure | base (median) | change (median) | the 5 pairs, base to change | |")
    print("|---|---|---|---|---|")
    for name, r in rows.items():
        pairs = ", ".join(f"{b:.4g} to {p:.4g}" for b, p in zip(r["base"], r["pr"]))
        print(f"| {name} | {statistics.median(r['base']):.4g} | {statistics.median(r['pr']):.4g} | {pairs} | {r['judged']} |")
    print()


def verdict(dirs):
    machines = [json.loads((d / "machine.json").read_text()) for d in dirs]
    kept = [m for m in machines if m["kept"]]
    print(f"{len(kept)} of {len(machines)} machines kept.\n")
    failed = False
    for m in kept:
        if m["errors"]["pr"] > m["errors"]["base"] or m["crashes"]["pr"] > m["crashes"]["base"]:
            failed = True
            print(f"- FAILED: more errors or crashes on {m['machine']}: {m['errors']}, {m['crashes']}")
    for name in kept[0]["rows"] if kept else []:
        if name not in LIMITS:
            continue
        limit, percent, needed = LIMITS[name]
        if "p99" in name:
            said, why = together(name, kept)
            failed |= said == "FAILED"
            print(f"- {said}: {name}, at most +{limit} %: {why}")
            continue
        each = [m["rows"][name]["judged"] for m in kept]
        if each.count("worse") >= needed:
            said, failed = "FAILED", True
        else:
            said = "passed" if len(each) >= MACHINES else f"NOT DECIDED, {len(each)} machines of {MACHINES}"
        print(f"- {said}: {name}, at most +{limit}{' %' if percent else ''}: {', '.join(each)}")
    sys.exit(failed)


if __name__ == "__main__":
    dirs = [Path(a) for a in sys.argv[2:]]
    machine(dirs[0]) if sys.argv[1] == "machine" else verdict(dirs)
