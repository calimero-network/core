"""Judges the pairs of `drive.py` reports by the rule agreed before the first run.

    compare.py machine DIR SHAPE PAIRS             a table for one machine, and DIR/machine.json
    compare.py verdict SHAPE PAIRS DIR [DIR ...]   the judgement over every machine's machine.json

- A figure is worse on a machine when the change's median over the pairs is over the base's by more
  than its limit, and it is higher in all pairs but one at least. One such machine fails the rule.
- A figure is not decided on a machine whose base runs usually differ by more than the limit, and
  not decided at all with fewer than three machines left. Not decided is not a pass.
- An app nobody writes to gets no new backup, on either side, in any run.
- A machine is discarded when CPU steal averages over 2 % across its runs, or over 5 % in two or
  more, or when a run's newest backups were not all where that side keeps them.
"""

import itertools
import json
import statistics
import sys
from pathlib import Path

SIDES = ("base", "change")
NEW = "new backups"
DISK = "written to disk: MiB a minute"
REST = "backup directories at the end: MiB"
CPU = "CPU: s a minute"
ASKED = "requests outside raft: a minute"
ASKED_EACH = "requests outside raft: for each new state"
# figure: (limit, whether in percent of the base)
LIMITS = {
    "quiet": {NEW: (0, False), DISK: (0.1, False), REST: (5, True), CPU: (0.05, False), ASKED: (5, False)},
    "few-active": {NEW: (5, True), DISK: (10, True), REST: (5, True), ASKED_EACH: (1.2, False)},
}
MACHINES = 3  # fewer kept: nothing is passed


def steal(path):
    """The mean CPU steal of a run, in percent."""
    lines = path.read_text().splitlines()
    names = next(line.split() for line in lines if " us " in f" {line} ")
    rows = [line.split() for line in lines if line.strip()[:1].isdigit()]
    return statistics.mean(float(r[names.index("st")]) for r in rows[1:])  # the first is since boot


def judged(shape, name, base, change):
    """"worse", "ok" or "not decided"; nothing for a figure that is only told."""
    if name not in LIMITS[shape]:
        return ""
    if shape == "quiet" and name == NEW:
        return "not decided" if any(base) else "worse" if any(change) else "ok"
    limit, percent = LIMITS[shape][name]
    middle = statistics.median(base)
    if percent:
        limit = limit * middle / 100
    noise = statistics.median(abs(x - y) for x, y in itertools.combinations(base, 2))
    if noise > limit:
        return "not decided"
    higher = sum(c > b for b, c in zip(base, change))
    return "worse" if statistics.median(change) - middle > limit and higher >= len(base) - 1 else "ok"


def told(d):
    """What `drive.py` tells beside the pairs, if this machine has it."""
    if (at := d / "switch.json").exists():
        print("\nOnly told: a cluster that goes over with its backups, and a node away:\n")
        for step, figures in json.loads(at.read_text()).items():
            print(f"- {step}: {figures}")
    print()


def machine(d, shape, pairs):
    if not pairs:
        return told(d)
    runs = {s: [d / f"{s}-{i}.json" for i in range(1, pairs + 1)] for s in SIDES}
    reports = {s: [json.loads(p.read_text()) for p in runs[s]] for s in SIDES}
    stolen = [steal(p.with_suffix(".vmstat")) for s in SIDES for p in runs[s]]
    count = lambda key: {s: sum(r[key] for r in reports[s]) for s in SIDES}  # noqa: E731
    errors, wrong, elections = count("errors"), count("misplaced"), count("elections")
    kept = statistics.mean(stolen) <= 2 and sum(x > 5 for x in stolen) < 2 and not any(wrong.values())
    exits = [line.split()[0] for line in (d / "exits.txt").read_text().splitlines()]
    crashes = {s: exits.count(s) for s in SIDES}
    rows = {}
    for name in reports["base"][0]["figures"]:
        base, change = ([r["figures"][name] for r in reports[s]] for s in SIDES)
        rows[name] = {"base": base, "change": change, "judged": judged(shape, name, base, change)}
    out = {"machine": d.name, "kept": kept, "errors": errors, "crashes": crashes, "rows": rows}
    (d / "machine.json").write_text(json.dumps(out, indent=1))
    print(f"### {shape}, {d.name}: {'kept' if kept else 'DISCARDED'}\n")
    print(f"Steal {statistics.mean(stolen):.2f} % on average.", end="")
    for name, n in {"Errors": errors, "Crashes": crashes, "Apps with the newest backup elsewhere": wrong,
                    "Elections while measured": elections}.items():
        print(f" {name}: base {n['base']}, change {n['change']}.", end="")
    repeated = sum(r.get("repeated", False) for s in SIDES for r in reports[s])
    print(f" Runs repeated: {repeated}. Cluster versions: {[reports[s][0]['clusterVersion'] for s in SIDES]}.\n")
    print("| figure | base (median) | change (median) | the pairs, base to change | |")
    print("|---|---|---|---|---|")
    for name, r in rows.items():
        each = ", ".join(f"{b:.4g} to {c:.4g}" for b, c in zip(r["base"], r["change"]))
        print(f"| {name} | {statistics.median(r['base']):.4g} | {statistics.median(r['change']):.4g} "
              f"| {each} | {r['judged'] or 'only told'} |")
    for side in SIDES:
        print(f"\nRequests of the last run by route, {side}: {reports[side][-1]['routes']}")
    told(d)


def verdict(shape, pairs, dirs):
    machines = [json.loads((d / "machine.json").read_text()) for d in dirs]
    kept = [m for m in machines if m["kept"]]
    print(f"{len(kept)} of {len(machines)} machines kept, {pairs} pairs on each.\n")
    good = True
    for m in machines:
        if m["errors"]["change"] > m["errors"]["base"] or m["crashes"]["change"] > m["crashes"]["base"]:
            good = False
            print(f"- FAILED: more errors or crashes on {m['machine']}: {m['errors']}, {m['crashes']}")
    for name, (limit, percent) in LIMITS[shape].items():
        each = [m["rows"][name]["judged"] for m in kept]
        if "worse" in each:
            said = "FAILED"
        elif len(each) - each.count("not decided") < MACHINES:
            said = "NOT DECIDED"
        else:
            said = "passed"
        good &= said == "passed"
        print(f"- {said}: {name}, at most +{limit}{' %' if percent else ''}: {', '.join(each) or 'no machine'}")
    sys.exit(not good)


if __name__ == "__main__":
    if sys.argv[1] == "machine":
        machine(Path(sys.argv[2]), sys.argv[3], int(sys.argv[4]))
    else:
        verdict(sys.argv[2], int(sys.argv[3]), [Path(d) for d in sys.argv[4:]])
