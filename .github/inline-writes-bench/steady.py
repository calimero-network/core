"""Which machines were steady enough to judge a few percent on: steady.py DIR...
Prints the kept directories; says why on stderr.

Written before the run it is first used in. A machine is kept when the base's calls/s, at every
number of writers, has its highest of the 5 runs at most 15 % over its lowest. Only the base is
looked at, so the change under test cannot decide which machines count. Fewer than three kept
machines of the six: the run is inconclusive. Every machine's table is still published.
Why: in run 51167711080 the base alone differed by 33 to 74 % between its own runs on all three
machines; on the steady ones of runs 51154996083 and 51164376876 it was 1 to 7 %.
"""

import json
import sys
from pathlib import Path

MOST = 1.15

for d in map(Path, sys.argv[1:]):
    seen = {}
    for f in d.glob("base-*-writes*.json"):
        if ".spent" not in f.name:
            for w in json.loads(f.read_text())["writes"]:
                seen.setdefault(w["writers"], []).append(w["callsPerSecond"])
    spread = {n: max(v) / min(v) for n, v in sorted(seen.items())}
    keep = bool(spread) and max(spread.values()) <= MOST
    print(f"- {d.name}: {'kept' if keep else 'NOT STEADY'}; the base alone, highest over lowest: "
          + ", ".join(f"{n} writers {100 * (s - 1):.0f} %" for n, s in spread.items()), file=sys.stderr)
    if keep:
        print(d)
