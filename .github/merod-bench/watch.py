"""Prints, while a bench runs, what a later shutdown of the runner would lose: each node's memory
every second, and as they happen each snapshot file written or received and each line openraft logs
about a snapshot it sends (`RUST_LOG` must turn those on)."""

import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

binary, seen, read = sys.argv[1], {}, {}


def broken(i):
    """How often node `i` cut a log past what a follower still needed; the base has no such count."""
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{7690 + i}/metrics", timeout=2) as r:
            text = r.read().decode()
    except OSError:
        return "-"
    counts = re.findall(r"^calimero_group_log_holds_broken_total\{.*?\} (\d+)", text, re.M)
    return sum(map(int, counts)) if counts else "-"


def leads(i):
    """Whether node `i` leads the bench's app."""
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{7690 + i}/metrics", timeout=2) as r:
            return 'calimero_group_leader{group="1099511627777"} 1' in r.read().decode()
    except OSError:
        return False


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
        if size != seen.get(key):
            print(now, "snapshot size MB", *key[1:3], size // 1_000_000, f.name[-12:], flush=True)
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
            elif "openraft::engine" in line and "startup" not in line:
                print("vote", f.parts[2][12:], f.stem, line[:330], flush=True)
    rss = subprocess.run(["ps", "-C", binary, "-o", "rss=", "--sort=pid"], capture_output=True, text=True).stdout.split()
    free = re.search(r"MemAvailable: +(\d+)", Path("/proc/meminfo").read_text())[1]
    busy = [re.search(r"avg10=([\d.]+)", Path(f"/proc/pressure/{k}").read_text())[1] for k in ("cpu", "io", "memory")]
    print(now, "waiting % cpu io memory", *busy, flush=True)
    print(now, "available MB", int(free) // 1024, "merod MB", *(int(r) // 1024 for r in rss),
          "holds broken", *(broken(i) for i in range(1, 5)), flush=True)
    print("leader", f"{time.time():.1f}", *[i for i in range(1, 5) if leads(i)], flush=True)
    time.sleep(1)
