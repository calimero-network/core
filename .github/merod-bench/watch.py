"""Prints, while a bench runs, what a later shutdown of the runner would lose: each node's memory
every second, and as they happen each snapshot file written or received and each line openraft logs
about a snapshot it sends (`RUST_LOG` must turn those on)."""

import re
import subprocess
import sys
import time
import urllib.request
from pathlib import Path

binary, seen, read, last = sys.argv[1], {}, {}, {}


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


def raft(i):
    """Node `i`'s seconds since a quorum of the bench's app answered its leader, and per second the
    count and the mean ms of its log flushes and of the appends it sent."""
    try:
        with urllib.request.urlopen(f"http://127.0.0.1:{7690 + i}/metrics", timeout=2) as r:
            text = r.read().decode()
    except OSError:
        return "-"
    quorum = re.search(r'^calimero_group_quorum_ack_age_seconds\{group="1099511627777"\} (\S+)', text, re.M)
    out = [quorum[1] if quorum else "-"]
    for name in ("calimero_log_wal_sync_seconds", "calimero_raft_append_seconds"):
        now = [sum(float(v) for v in re.findall(rf"^{name}_{k}(?:\{{.*?\}})? (\S+)", text, re.M)) for k in ("count", "sum")]
        old = last.get((i, name), now)
        last[i, name] = now
        n = now[0] - old[0]
        out.append(f"{n:.0f}x{(now[1] - old[1]) / n * 1000:.1f}" if n > 0 else "0")
    return "/".join(out)


def since(key, now):
    """What each counter of `now` grew by since the last look."""
    old, last[key] = last.get(key, now), now
    return [b - a for a, b in zip(old, now)]


def machine():
    """Swap used MB, pages swapped in and out, major faults; disk reads, writes and flushes with ms."""
    mem = dict(re.findall(r"^(\w+): +(\d+)", Path("/proc/meminfo").read_text(), re.M))
    vm = dict(line.split() for line in Path("/proc/vmstat").read_text().splitlines())
    paging = since("vm", [int(vm[k]) for k in ("pswpin", "pswpout", "pgmajfault")])
    disks = [d.split() for d in Path("/proc/diskstats").read_text().splitlines()]
    whole = [d for d in disks if re.fullmatch(r"sd[a-z]|nvme\d+n\d+|vd[a-z]", d[2])]
    disk = since("disk", [sum(int(d[k]) for d in whole) for k in (3, 5, 6, 7, 9, 10, 12, 18, 19)])
    return "swap MB", (int(mem["SwapTotal"]) - int(mem["SwapFree"])) // 1024, "in out majfault", *paging, \
        "disk reads MB ms", disk[0], disk[1] // 2048, disk[2], "writes MB ms", disk[3], disk[4] // 2048, disk[5], \
        "busy ms", disk[6], "flushes ms", disk[7], disk[8]


def processes():
    """Each merod's CPU ms, major faults and MB read and written since the last look."""
    out = []
    for pid in subprocess.run(["pgrep", "-x", binary], capture_output=True, text=True).stdout.split():
        try:
            stat = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
            io = dict(re.findall(r"^(\w+): (\d+)", Path(f"/proc/{pid}/io").read_text(), re.M))
        except OSError:
            continue
        cpu, faults, got, put = since(pid, [int(stat[11]) + int(stat[12]), int(stat[9]), int(io["read_bytes"]), int(io["write_bytes"])])
        out.append(f"{cpu * 10}/{faults}/{got >> 20}/{put >> 20}")
    return out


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
            if "snapshot_transmitter" in line or "transfer_leader" in line or "step_down_watcher" in line or "hosting app group" in line:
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
    try:
        print("disk", f"{time.time():.1f}", *machine(), flush=True)
        print("procs cpu ms/majfaults/read MB/written MB", *processes(), flush=True)
        print("raft quorum age/flushes x ms/appends x ms", *(raft(i) for i in range(1, 5)), flush=True)
    except (KeyError, IndexError, ValueError, OSError) as e:
        print("not read:", repr(e), flush=True)
    time.sleep(1)
