"""Disk work per write of one client at the leader, two builds in turned pairs: disk.py BIN_DIR PAIRS

The nodes' own counters over the last 8 s of a 12 s load, all three nodes together."""

import json
import os
import statistics
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

PORT = 7640
OPS = {"authorization": "Bearer opsrv2raft0000000000000000000000"}  # the load client's
SECS = 12
WINDOW = 8
NAMES = ("calimero_log_wal_sync_seconds", "calimero_log_synced_write_seconds", "calimero_raft_append_seconds")


def look():
    """Count and seconds of each timing, summed over the nodes; nothing while one does not answer."""
    seen = {f"{name}_{part}": 0.0 for name in NAMES for part in ("count", "sum")}
    try:
        for node in (1, 2, 3):
            page = urllib.request.Request(f"http://127.0.0.1:{PORT + node}/ops/metrics", headers=OPS)
            text = urllib.request.urlopen(page, timeout=2).read().decode()
            for line in text.splitlines():
                key = line.split("{")[0].split(" ")[0]
                if key in seen:
                    seen[key] += float(line.rsplit(" ", 1)[1])
    except OSError:
        return None
    return time.monotonic(), seen


def once(bin_dir, merod):
    with tempfile.TemporaryDirectory() as d:
        out = Path(d) / "out.json"
        args = [bin_dir / "standing-bench", bin_dir / merod, bin_dir / "kv.wasm", d, PORT, SECS, out, 50, "calls"]
        load = subprocess.Popen([str(a) for a in args], env=os.environ | {"ONLY": "write, leader, 1"})
        looks, began = [], time.monotonic()
        while load.poll() is None:
            if time.monotonic() - began > 300:
                load.kill()
                raise SystemExit(f"{merod}: no end after 300 s")
            looks.append(look())
            time.sleep(0.5)
        if load.returncode:
            raise SystemExit(f"{merod}: exit {load.returncode}")
        row = json.loads(out.read_text())["rows"][0]
    looks = [x for x in looks if x]
    if not looks:
        raise SystemExit("the nodes showed no metrics")
    last = looks[-1]
    first = next(x for x in reversed(looks) if last[0] - x[0] >= WINDOW)
    calls = row["rate"] * (last[0] - first[0])
    shown = {"rate": row["rate"], "p50": row["p50"], "p99": row["p99"]}
    for name in NAMES:
        count, spent = (last[1][f"{name}_{part}"] - first[1][f"{name}_{part}"] for part in ("count", "sum"))
        if name == NAMES[0] and not count:
            raise SystemExit("no log sync was counted")
        shown[f"{name} per call"] = count / calls
        shown[f"{name} ms each"] = 1e3 * spent / count if count else 0.0
    return shown


bin_dir, pairs = Path(sys.argv[1]), int(sys.argv[2])
rows = {"base": [], "change": []}
for i in range(pairs):
    for side in ("base", "change") if i % 2 == 0 else ("change", "base"):
        rows[side].append(once(bin_dir, f"merod-{side}"))
        print(i, side, json.dumps(rows[side][-1]), flush=True)
print("median of", pairs, "pairs: base, change, change of the pairs in %")
for key in rows["base"][0]:
    base, change = ([r[key] for r in rows[side]] for side in ("base", "change"))
    moved = [100 * (c / b - 1) for b, c in zip(base, change) if b]
    print(f"{key:48} {statistics.median(base):9.3f} {statistics.median(change):9.3f}", " ".join(f"{m:+.0f}" for m in moved))
