"""The table over `drive.py --swaps`: how long an ordinary move of a three-copy app holds its writes."""

import json
import statistics as st
import sys
from pathlib import Path

root = Path(sys.argv[1])


def held(r):
    return '' if r.get('swaps') else f" ({r['raise, s']:.1f} s, held {r['writes held, ms']} ms)"


print("| app | leader | moves | writes held, ms: median | longest | move, s: median | longest | sent again |\n|" + "---|" * 8)
for mb in (5, 1000):
    swaps = [s for p in sorted(root.glob(f"*/swap-{mb}*.json")) for s in json.loads(p.read_text())["swaps"]]
    for name, some in (("any", swaps), ("stays", [s for s in swaps if not s["leader left"]]),
                       ("leaves", [s for s in swaps if s["leader left"]])):
        if some:
            print(f"| {mb} MB | {name} | {len(some)} | {st.median(s['held'] for s in some):.0f} | "
                  f"{max(s['held'] for s in some)} | {st.median(s['s'] for s in some):.1f} | "
                  f"{max(s['s'] for s in some):.1f} | {sum(len(s['answers']) > 1 for s in some)} |")
print("\n| machine, app | " + " | ".join(f"{w}: writes/s, p99, slowest ms, failed" for w in ("before", "during", "after"))
      + " |\n|" + "---|" * 4)
for p in sorted(root.glob("*/*.json")):
    r = json.loads(p.read_text())
    print(f"| {p.parent.name}, {p.stem}{held(r)} | " + " | ".join(
        f"{r[w]['writesPerSecond']:.0f}, {r[w]['p99Ms']:.0f}, {r[w]['maxMs']:.0f}, {r[w]['errors']}"
        for w in ("before", "during", "after")) + " |")
