"""Resident memory of one restarted `merod` per byte of app state it holds, and the restart's time.

    memory.py --merod BIN --kv COMPONENT --value-bytes N --mb 100,1000 --out FILE.json

One node, one app. Before the first write and at each size the node is killed and started twice:
the first start replays the write-ahead log, so only the second is reported. The page cache is
dropped before it. The state's size is what the node bills (`GET /apps/{app}/storage`).
"""

import argparse
import json
import os
import subprocess
import sys
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
import rv2  # noqa: E402
import suite  # noqa: E402

PROC = Path("/proc")


def memory(pid):
    """MB: resident, of it anonymous (heap, not mapped files), and the peak since the start."""
    if not PROC.exists():
        return {"rss": int(subprocess.check_output(["ps", "-o", "rss=", "-p", str(pid)])) / 1024}
    status = dict(line.split(":\t", 1) for line in (PROC / str(pid) / "status").read_text().splitlines())
    return {name: int(status[field].split()[0]) * 1024 / 1e6
            for name, field in (("rss", "VmRSS"), ("anon", "RssAnon"), ("peak", "VmHWM"))}


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--merod", required=True)
    a.add_argument("--kv", required=True, type=Path)
    a.add_argument("--value-bytes", type=int, required=True)
    a.add_argument("--mb", default="100,1000")
    a.add_argument("--out", type=Path, required=True)
    a = a.parse_args()
    cl = rv2.Cluster(Path(tempfile.mkdtemp(prefix="merod-memory-")), binary=a.merod, n=1)
    cl.start()
    alice = suite.Account(cl, "alice", 0).sign_up()
    app = alice.deploy(a.kv, "memory")
    alice.call(app, "set", {"key": "first", "value": "x"})

    def restarted():
        """The node's figures once it answers a view of the app again, after the second restart."""
        for _ in range(2):
            cl.kill(1)
            if PROC.exists():
                subprocess.run("sync; echo 3 | sudo tee /proc/sys/vm/drop_caches", shell=True, check=True,
                               stdout=subprocess.DEVNULL)
            since, healthy = time.monotonic(), None
            cl.start_node(1, wait=False)
            while True:
                assert time.monotonic() - since < 900, "the app never answered again"
                if healthy is None and cl.health(1):
                    healthy = time.monotonic() - since
                try:
                    alice.view(app, "get", {"key": "first"}, node=1, stale=True)
                    break
                except Exception:  # noqa: BLE001
                    time.sleep(0.02)
            answered = time.monotonic() - since
        time.sleep(10)
        pid = cl.procs[1].pid
        first = memory(pid)
        held = alice.raw("get", f"apps/{app}/storage")
        return {"keys": held["keys"], "state MB": held["bytes"] / 1e6, "health, s": healthy,
                "first view, s": answered, **{f"{k} MB": v for k, v in first.items()}}

    rows, written = [restarted()], 0
    print(json.dumps(rows[-1]), flush=True)
    batch = max(1, min(4900, 700_000 // (a.value_bytes + 60)))
    for mb in map(int, a.mb.split(",")):
        since = time.monotonic()
        with ThreadPoolExecutor(8) as pool:
            while (size := alice.raw("get", f"apps/{app}/storage")["bytes"]) < mb * 1_000_000:
                per_key = size / written if written else a.value_bytes + 60
                calls = max(1, min(200, int((mb * 1_000_000 - size) / per_key / batch)))
                starts = range(written, written + calls * batch, batch)
                list(pool.map(lambda at: alice.call(app, "fillAt", {"from": str(at), "n": batch, "size": a.value_bytes},
                                                    timeout=120), starts))
                written += calls * batch
        print(f"filled to {mb} MB in {time.monotonic() - since:.0f} s, {batch} keys a call", flush=True)
        rows.append({"before the restart": memory(cl.procs[1].pid)} | restarted())
        print(json.dumps(rows[-1]), flush=True)
    a.out.write_text(json.dumps(rows, indent=1))
    empty = rows[0]
    print("\n| state MB | keys | bytes a key | resident MB | over an empty node | per byte of state | peak MB | to the first view, s |\n|" + "---|" * 8)
    for r in rows:
        more = r["rss MB"] - empty["rss MB"]
        print(f"| {r['state MB']:.1f} | {r['keys']} | {r['state MB'] * 1e6 / max(1, r['keys']):.0f} | {r['rss MB']:.0f} | "
              f"{more:.0f} | {more / r['state MB'] if r['keys'] > 100 else 0:.2f} | {r.get('peak MB', 0):.0f} | {r['first view, s']:.1f} |")
    cl.stop()


main()
