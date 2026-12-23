"""Judges the write buffer size of a connection: write_buffer.py RESULTS_DIR

The sides, all from the same source but for that size: `as-is` (32 KiB), `default` (hyper's, 408 KiB), `128k`,
`as-is-again` (the control), and `old`, the release 1.0.0-rc.47, on the same machines.

The rule, written before the run. Each side is compared with `as-is` by the SPEED rule of judge.py: 4 machines, 5 rounds,
paired; better or worse on at least 3 machines, over the limit (10 % for p50 and p99, 5 % for calls a second and CPU per
call), 4 of 5 rounds agreeing, and larger than the control's change.
- CONFIRMED: at 256 KB the p99 of `default` is better than that of `as-is`, and on at least 3 machines it is no more than
  10 % over rc.47's (the median over the rounds of one against the other in the same round).
- IN PART: better, but not that close to rc.47. NOT CONFIRMED: anything else.
- `128k` goes through the same test, for itself.
- Nothing else moves when no figure of any load is worse with that side.
Runs that failed are named; none is repeated.
"""

import sys
from pathlib import Path

from judge import FIGURES, MACHINES, ROUNDS, load, median, pairs, percent, table, row, verdict

LARGE, NEAR = "get 256 KB, 16 clients", 10
SIDES = ("as-is", "default", "128k", "as-is-again", "old")
FIGURES["loadCpuUsPerCall"] = (5, -1, "the load program's CPU us/call")

machines = sorted(Path(sys.argv[1]).glob("write-buffer-*"))
runs = {(m.name, s, t): load(m / f"{s}-{t}.json") for m in machines for s in SIDES for t in range(1, ROUNDS + 1)}
print(f"### Write buffer size of a connection ({len(machines)} of {MACHINES} machines)")
print(f"\nRuns that failed or are missing: {[' '.join(map(str, k)) for k, r in runs.items() if 'failed' in r] or 'none'}")
names = next(list(r["loads"]) for r in runs.values() if "loads" in r)


def of(machine, side, name, get):
    got = [get(r["loads"][name]) for (m, s, _), r in runs.items() if (m, s) == (machine, side) and name in r.get("loads", {})]
    return median(got) if got else float("nan")


table("load", "figure", *SIDES, "default against as-is", "verdict", "128k against as-is", "verdict", "control", "failed calls")
worse = {"default": [], "128k": []}
for name in names:
    for figure, (_, _, label) in FIGURES.items():
        cells = {s: verdict(machines, name, figure, s, "as-is", "as-is-again") for s in worse}
        for s, (v, _, _) in cells.items():
            if v in ("WORSE", "TOO NOISY", "NOT VALID"):
                worse[s].append(f"{name}, {label}: {v}")
        show = lambda cs: ", ".join(f"{c:+.1f}" for c in cs)  # noqa: E731
        row(name, label, *(f"{median([of(m.name, s, name, lambda r: r[figure]) for m in machines]):.2f}" for s in SIDES),
            show(cells["default"][1]), cells["default"][0], show(cells["128k"][1]), cells["128k"][0], show(cells["default"][2]),
            sum(r["loads"][name]["errors"] for r in runs.values() if name in r.get("loads", {})))

print("\nEach machine: p50 / p99 in ms, and the cores in use by nodes + load, of the whole machine")
table("load", "machine", *SIDES)
for name in names:
    for m in machines:
        row(name, m.name, *(f"{of(m.name, s, name, lambda r: r['p50Ms']):.1f} / {of(m.name, s, name, lambda r: r['p99Ms']):.1f}; "
                            + " + ".join(f"{of(m.name, s, name, lambda r: r['cores'][k]):.2f}" for k in ("nodes", "load"))
                            + f", {of(m.name, s, name, lambda r: r['cores']['machine']):.2f}" for s in SIDES))

print()
for side in worse:
    v = verdict(machines, LARGE, "p99Ms", side, "as-is", "as-is-again")[0]
    both = [ps for m in machines if len(ps := pairs(m, LARGE, "p99Ms", side, "old")) >= 4]
    near = [median([percent(a, b) for a, b in ps]) for ps in both]
    close = sum(c <= NEAR for c in near) >= 3
    said = "CONFIRMED" if v == "better" and close else "IN PART" if v == "better" else "NOT CONFIRMED"
    print(f"- `{side}`, p99 at 256 KB: **{said}** ({v} than as-is; against rc.47 {', '.join(f'{c:+.1f} %' for c in near)}). Worse or not judged elsewhere: {worse[side] or 'nothing'}")
