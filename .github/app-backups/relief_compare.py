"""Judges the pairs of `relief.py` by the plan below, written before the counted run.

    relief_compare.py machine DIR SHAPE PAIRS          a table for one machine, and DIR/machine.json
    relief_compare.py verdict PAIRS DIR [DIR ...]      the judgement over every machine

The question: does a follower that writes the backups help the node that leads, and is the work
moved or added?

- GAIN: `one-node`, the leader's CPU is at least 15 % lower and its bytes to disk at least 10 %.
  One of these at least is better for the clients too: the p99 of writes in a backup pass by 15 %,
  or the writes a second back to back by 15 %. Each on all three machines.
- LIMITS, in both shapes: over all nodes CPU at most +15 %, bytes to disk at most +10 %, requests
  between nodes for backups (all but raft's and those that admit a caller, whose number depends on
  where the system's leader is) at most +1.2 for each new state, the p99 of all writes at most +15 %,
  the writes a second back to back at most -15 %. A follower's own figures are told, with no limit.
- MOVED: the leader's gain is clear and the totals are within their limits. ADDED: a total is over.
- A figure is better or worse on a machine when the change's median over the pairs is beyond the
  base's by more than its threshold, and in all pairs but one at least in that direction. It is not
  decided where the base runs usually differ by more than the threshold. Not decided is neither a
  gain nor a pass. The base runs of the run before were up to 13.7 % apart in CPU: hence 15 %.
- More errors or crashes with the change fail it. A machine is discarded when CPU steal averages
  over 2 % across its runs, or over 5 % in two or more. With fewer than three machines left in a
  shape nothing is decided.
"""

import itertools
import json
import statistics
import sys
from pathlib import Path

from compare import SIDES, steal

LEADER_CPU, LEADER_DISK = "leader, CPU: s a minute", "leader, written to disk: MiB a minute"
IN_PASS, FULL = "write p99, in a pass: ms", "back to back: writes a second"
# figure: (threshold, whether in percent of the base, whether more is better)
JUDGED = {
    LEADER_CPU: (15, True, False),
    LEADER_DISK: (10, True, False),
    IN_PASS: (15, True, False),
    FULL: (15, True, True),
    "all nodes, CPU: s a minute": (15, True, False),
    "all nodes, written to disk: MiB a minute": (10, True, False),
    "requests for backups: for each new state": (1.2, False, False),
    "write p99, all: ms": (15, True, False),
}
LIMITS = [name for name in JUDGED if name not in (LEADER_CPU, LEADER_DISK, IN_PASS)]
MACHINES = 3


def judged(name, base, change):
    """"better", "worse", "within" or "not decided"; nothing for a figure that is only told."""
    if name not in JUDGED or len(base) < 2:  # one pair is a trial
        return ""
    limit, percent, more_is_better = JUDGED[name]
    middle = statistics.median(base)
    if percent:
        limit = limit * middle / 100
    if statistics.median(abs(x - y) for x, y in itertools.combinations(base, 2)) > limit:
        return "not decided"
    off = statistics.median(change) - middle
    up = sum(c > b for b, c in zip(base, change))
    if off > limit and up >= len(base) - 1:
        return "better" if more_is_better else "worse"
    down = sum(c < b for b, c in zip(base, change))
    if -off > limit and down >= len(base) - 1:
        return "worse" if more_is_better else "better"
    return "within"


def machine(d, shape, pairs):
    reports = {s: [json.loads((d / f"{s}-{i}.json").read_text()) for i in range(1, pairs + 1)] for s in SIDES}
    stolen = [steal(d / f"{s}-{i}.vmstat") for s in SIDES for i in range(1, pairs + 1)]
    kept = statistics.mean(stolen) <= 2 and sum(x > 5 for x in stolen) < 2
    kept = kept and not any(r["misplaced"] for s in SIDES for r in reports[s])
    exits = [line.split()[0] for line in (d / "exits.txt").read_text().splitlines()]
    crashes, errors = {s: exits.count(s) for s in SIDES}, {s: sum(r["errors"] for r in reports[s]) for s in SIDES}
    rows = {}
    for name in reports["base"][0]["figures"]:
        base, change = ([r["figures"][name] for r in reports[s]] for s in SIDES)
        rows[name] = {"base": base, "change": change, "judged": judged(name, base, change)}
    out = {"machine": d.name, "shape": shape, "kept": kept, "errors": errors, "crashes": crashes, "rows": rows}
    (d / "machine.json").write_text(json.dumps(out, indent=1))
    print(f"### {shape}, {d.name}: {'kept' if kept else 'DISCARDED'}\n")
    print(f"Steal {statistics.mean(stolen):.2f} % on average. Errors: {errors}. Crashes: {crashes}. "
          f"Elections: {sum(r['elections'] for s in SIDES for r in reports[s])}. "
          f"Runs repeated: {sum(r.get('repeated', False) for s in SIDES for r in reports[s])}.\n")
    print("| figure | base (median) | change (median) | difference | the pairs, base to change | |")
    print("|---|---|---|---|---|---|")
    for name, r in rows.items():
        b, c = statistics.median(r["base"]), statistics.median(r["change"])
        each = ", ".join(f"{x:.4g} to {y:.4g}" for x, y in zip(r["base"], r["change"]))
        off = f"{(c / b - 1) * 100:+.1f} %" if b else ""
        print(f"| {name} | {b:.4g} | {c:.4g} | {off} | {each} | {r['judged'] or 'only told'} |")
    for side in SIDES:
        last = reports[side][-1]
        print(f"\nThe last run's nodes, {side}, node {last['leader']} the leader: {json.dumps(last['nodes'])}")


def verdict(pairs, dirs):
    machines = [json.loads((d / "machine.json").read_text()) for d in dirs]
    said = lambda shape, name: [m["rows"][name]["judged"] for m in machines if m["kept"] and m["shape"] == shape]  # noqa: E731
    clear = lambda name: said("one-node", name) == ["better"] * MACHINES  # noqa: E731
    print(f"{pairs} pairs on each machine.\n")
    bad = [m for m in machines if any(m[k]["change"] > m[k]["base"] for k in ("errors", "crashes"))]
    for m in bad:
        print(f"- FAILED: more errors or crashes, {m['shape']}, {m['machine']}: {m['errors']}, {m['crashes']}")
    within = not bad
    for shape, name in itertools.product(("one-node", "even"), LIMITS):
        each = said(shape, name)
        word = ("MISSED" if "worse" in each else
                "NOT DECIDED" if len(each) - each.count("not decided") < MACHINES else "kept")
        within &= word == "kept"
        print(f"- limit {word}: {shape}, {name}: {', '.join(each) or 'no machine'}")
    leader, clients = clear(LEADER_CPU) and clear(LEADER_DISK), clear(IN_PASS) or clear(FULL)
    for name in (LEADER_CPU, LEADER_DISK, IN_PASS, FULL):
        print(f"- gain {'CLEAR' if clear(name) else 'NOT CLEAR'}: one-node, {name}: {', '.join(said('one-node', name)) or 'no machine'}")
    print(f"\nThe leader's gain is {'clear' if leader else 'NOT clear'}, the clients' is {'clear' if clients else 'NOT clear'}, "
          f"and the limits are {'kept' if within else 'NOT all kept'}.")
    sys.exit(not (leader and clients and within))


if __name__ == "__main__":
    if sys.argv[1] == "machine":
        machine(Path(sys.argv[2]), sys.argv[3], int(sys.argv[4]))
    else:
        verdict(int(sys.argv[2]), [Path(d) for d in sys.argv[3:]])
