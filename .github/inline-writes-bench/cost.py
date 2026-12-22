"""CPU and bytes written to disk per call, from the `writesN` suites of one machine: cost.py DIR

The rule, written before the first run: worse on a machine when the median over the 5 runs is
more than 3 % higher, with at least 4 of the 5 pairs that way. The change is worse when that is so
on two of three machines. A bench process is all three nodes and the client, set-up included.
"""

import json
import statistics
import sys
from pathlib import Path

d = Path(sys.argv[1])
print("| figure | base (median) | change (median) | difference | the 5 pairs, base to change | |")
print("|---|---|---|---|---|---|")
for suite in sorted({p.stem.split("-", 2)[2] for p in d.glob("base-1-writes*.spent.json")}, key=len):
    suite = suite.removesuffix(".spent")
    got = {}
    for side in ("base", "pr"):
        for i in range(1, 6):
            spent = json.loads((d / f"{side}-{i}-{suite}.spent.json").read_text())
            loads = json.loads((d / f"{side}-{i}-{suite}.json").read_text())["writes"]
            calls = sum(w["callsPerSecond"] for w in loads) * 15
            got.setdefault((side, "CPU ms"), []).append(1000 * spent["cpuSeconds"] / calls)
            got.setdefault((side, "KiB written"), []).append(spent["diskBytes"] / 1024 / calls)
    for what in ("CPU ms", "KiB written"):
        base, pr = got["base", what], got["pr", what]
        change = 100 * (statistics.median(pr) / statistics.median(base) - 1)
        worse = change > 3 and sum(p > b for b, p in zip(base, pr)) >= 4
        pairs = ", ".join(f"{b:.2f} to {p:.2f}" for b, p in zip(base, pr))
        print(f"| {suite}: {what} per call | {statistics.median(base):.2f} | {statistics.median(pr):.2f} "
              f"| {change:+.1f} % | {pairs} | {'WORSE' if worse else ''} |")
