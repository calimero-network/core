"""What a node does in the background while something is measured, seen from outside it: RocksDB's
own event log, its threads' CPU, and the files its snapshots are written to."""

import json
import os
import threading
import time

TICK = os.sysconf("SC_CLK_TCK")


def cpu(path):
    f = open(path).read().rsplit(") ", 1)[1].split()
    return (int(f[11]) + int(f[12])) / TICK


def rocksdb_cpu(pid):
    total = 0
    for t in os.listdir(f"/proc/{pid}/task"):
        try:
            if open(f"/proc/{pid}/task/{t}/comm").read().startswith("rocksdb"):
                total += cpu(f"/proc/{pid}/task/{t}/stat")
        except (FileNotFoundError, ProcessLookupError):
            pass  # a thread that ended
    return total


def rocksdb_events(lines, since, until):
    """Flushes and compactions that ended in [since, until] (Unix seconds)."""
    out = {"flushes": 0, "flushedDeletes": 0, "compactions": 0, "compactionSecs": 0, "compactionCpuSecs": 0,
           "compactedMB": 0}
    for line in lines:
        if "EVENT_LOG_v1 " not in line:
            continue
        e = json.loads(line.split("EVENT_LOG_v1 ", 1)[1])
        if not since <= e["time_micros"] / 1e6 <= until:
            continue
        if e["event"] == "flush_started":
            out["flushes"] += 1
            out["flushedDeletes"] += e["num_deletes"]
        if e["event"] == "compaction_finished":
            out["compactions"] += 1
            out["compactionSecs"] += e["compaction_time_micros"] / 1e6
            out["compactionCpuSecs"] += e["compaction_time_cpu_micros"] / 1e6
            out["compactedMB"] += e["total_output_size"] / 1e6
    return out


class Watch:
    """`with Watch(dirs, pids) as w: ...`, then `w.report()`: the sums over all nodes."""

    def __init__(self, dirs, pids):
        self.dirs, self.pids, self.files, self.stop = dirs, pids, {}, threading.Event()

    def look(self):
        now = time.time()
        for d in self.dirs:
            for f in (d / "snapshots").glob("*.snap"):
                try:
                    size = f.stat().st_size
                except FileNotFoundError:
                    continue
                seen = self.files.setdefault(f, {"from": now, "to": now, "size": size})
                if size != seen["size"]:
                    seen.update(to=now, size=size)

    def run(self):
        while not self.stop.wait(0.05):
            self.look()

    def __enter__(self):
        self.look()
        self.old = set(self.files)  # there before; one still being written counts as not ours
        self.rocks = sum(map(rocksdb_cpu, self.pids))
        self.all = sum(cpu(f"/proc/{p}/stat") for p in self.pids)
        self.since = time.time()
        self.thread = threading.Thread(target=self.run)
        self.thread.start()
        return self

    def __exit__(self, *_):
        self.until = time.time()
        self.rocks = sum(map(rocksdb_cpu, self.pids)) - self.rocks
        self.all = sum(cpu(f"/proc/{p}/stat") for p in self.pids) - self.all
        self.stop.set()
        self.thread.join()

    def report(self):
        logs = [f for d in self.dirs for f in d.rglob("LOG*") if f.is_file()]
        assert len(logs) >= len(self.dirs), f"no RocksDB log under {self.dirs}"
        lines = [line for f in logs for line in f.read_text(errors="replace").splitlines()]
        built = [v for k, v in self.files.items() if k not in self.old]
        return {"secs": self.until - self.since, "cpuSecs": self.all, "rocksdbCpuSecs": self.rocks,
                "snapshots": len(built), "snapshotSecs": sum(v["to"] - v["from"] for v in built),
                "snapshotMB": sum(v["size"] for v in built) / 1e6,
                **rocksdb_events(lines, self.since, self.until)}
