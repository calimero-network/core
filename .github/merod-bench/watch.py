"""Prints, while a bench runs, what a later shutdown of the runner would lose: each node's memory
every 5 s, and as they happen each snapshot file written or received and each line openraft logs
about a snapshot it sends (`RUST_LOG` must turn those on)."""

import re
import subprocess
import sys
import time
from pathlib import Path

binary, seen, read = sys.argv[1], {}, {}
while True:
    now = time.strftime("%T")
    for f in Path("/tmp").glob("merod-bench-*/node*/snapshots/g1099511627777-*.snap"):
        kind = "received" if "-recv-" in f.name else "written"
        try:
            size = f.stat().st_size
        except FileNotFoundError:
            continue
        key = (f.parts[2][12:], f.parts[3], kind, f.name)
        if key not in seen:
            print(now, "snapshot file", *key, flush=True)
        seen[key] = size
    for f in Path("/tmp").glob("merod-bench-*/node*.log"):
        with f.open("rb") as log:
            log.seek(read.get(f, 0))
            new = log.read()
        end = new.rfind(b"\n") + 1
        read[f] = read.get(f, 0) + end
        for line in re.sub(r"\x1b\[[0-9;]*m", "", new[:end].decode(errors="replace")).splitlines():
            if "snapshot_transmitter" in line:
                print("send", f.parts[2][12:], f.stem, line[:330], flush=True)
    rss = subprocess.run(["ps", "-C", binary, "-o", "rss=", "--sort=pid"], capture_output=True, text=True).stdout.split()
    free = re.search(r"MemAvailable: +(\d+)", Path("/proc/meminfo").read_text())[1]
    print(now, "available MB", int(free) // 1024, "merod MB", *(int(r) // 1024 for r in rss), flush=True)
    time.sleep(5)
