"""The last run for one question: do 64 writers on a full ring pay more? Committed before it ran,
and not changed after.

    crowd.py CASE DIR [DIR ...]     DIR holds base-1..5.json, pr-1..5.json and their .vmstat

Two cases, `trims` (every write drops the oldest event) and `held` (live receipts hold a ring over
8 MiB). Every run has a fresh cluster, filled, left alone for a minute, then 64 writers for 60 s.
Six machines a case, five pairs each, in alternating order.

- A machine is discarded when CPU steal averages over 2 % over its 10 runs, or over 5 % in two or
  more of them (the shared bench's rule). Fewer than three left: INCONCLUSIVE, not passed.
- A machine is worse when calls/s are over 3 % lower, CPU per call over 3 % higher or p99 over 10 %
  higher, as the median of its 5 pairs and in at least 4 of them (compare.py, unchanged).
- Two machines worse on one figure, or more request errors on the branch: FAIL. One: open.

The explanation to test is that round 2's extra CPU was background work of the phases before. It
HOLDS for a case when the case passes and the branch's background work per call (CPU of RocksDB's
threads, and seconds spent writing snapshots) is not over 3 % above the base's, as the median over
the kept machines. A case that passes without that passes, and its explanation is NOT CONFIRMED.
"""

import statistics
import sys
from pathlib import Path

from compare import NAMES, PAIRS, errors, kept, load, table

median = statistics.median
BACKGROUND = {
    "cpuSecs": "CPU, all threads, ms", "rocksdbCpuSecs": "CPU, RocksDB's threads, ms",
    "snapshotSecs": "time writing snapshots, ms", "compactionSecs": "time in compactions, ms",
    "compactionCpuSecs": "CPU in compactions, ms",
}
COUNTS = {
    "snapshots": "snapshots", "snapshotMB": "snapshots, MB", "flushes": "flushes", "flushedDeletes": "deletes flushed",
    "compactions": "compactions", "compactedMB": "compactions, MB written", "trimmed": "events trimmed", "calls": "calls",
}


def judge(case, dirs):
    machines = [d for d in dirs if kept(d)]
    if len(machines) < 3:
        print(f"\n{case}: INCONCLUSIVE, {len(machines)} steady machines.")
        machines = machines or dirs
        steady = False
    else:
        steady = True
    failed, opened = table(machines, lambda run: {f"{case}, 64 writers": run["load"]},
                           ("callsPerSecond", "p50Ms", "p99Ms", "cpuMsPerCall"))
    failed += errors(machines, lambda run: [run["load"]])

    def of(d, side, f):
        return median(f(load(d, side, i)) for i in PAIRS)

    print("\n| in the background, all three nodes, 60 s | before | after | change | change per machine |\n|---|---|---|---|---|")
    change = {}
    for key, name in {**BACKGROUND, **COUNTS}.items():
        def f(run, key=key):
            whole = {**run["background"], "trimmed": run["trimmed"], "calls": run["load"]["calls"]}
            return whole[key] * (1e3 / whole["calls"] if key in BACKGROUND else 1)
        b, p = [of(d, "base", f) for d in machines], [of(d, "pr", f) for d in machines]
        per = [100 * (y / x - 1) if x else 0.0 for x, y in zip(b, p)]
        change[key] = median(per)
        print(f"| {name}{' per call' if key in BACKGROUND else ''} | {median(b):.3g} | {median(p):.3g} | {median(per):+.1f} % | "
              f"{', '.join(f'{x:+.1f} %' for x in per)} |")
    if not steady:
        return
    print(f"\n{case}: " + ("FAIL: " + "; ".join(failed) if failed else "PASS") + (f". OPEN: {'; '.join(opened)}" if opened else ""))
    if not failed:
        holds = all(change[k] <= 3 for k in ("rocksdbCpuSecs", "snapshotSecs"))
        print("The explanation " + ("HOLDS." if holds else "is NOT CONFIRMED: the branch does more in the background."))


if __name__ == "__main__":
    judge(sys.argv[1], [Path(p) for p in sys.argv[2:]])
