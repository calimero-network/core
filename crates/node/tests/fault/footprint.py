"""What a cluster's data costs: bytes on its disks, in its bucket and in its memory, per byte that is live.

Three `merod run --dev` processes with the real upload program (`bucket.py`) take one large app, many small ones and
files. Each cost is a ratio to the live bytes (the keys and values, or the files' own size), so it does not
depend on how fast the machine is. A ratio over its limit in `LIMITS` fails the run.

    python3 -I crates/node/tests/fault/footprint.py --json target/footprint.json

Ports 7695-7697 (+ WORKFLOW_PORT_OFFSET). merod and meroctl as in `rebuild.py`.
"""

from __future__ import annotations

import argparse
import json
import os
import re
import shutil
import subprocess
import sys
import threading
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rv2  # noqa: E402
import upgrade_deep as deep  # noqa: E402
import upgrade_path as up  # noqa: E402
from bucket import Uploads, bytes_by_kind  # noqa: E402
from rebuild import fleet  # noqa: E402
from rollout import wait  # noqa: E402

BASE_PORT = 7694
MIB = 1 << 20
LARGE_ROWS, LARGE_VALUE = 48_000, 4096  # one app, about 190 MiB
SMALL_APPS, SMALL_ROWS = 60, 150  # each about 0.6 MiB
FILES, FILE_BYTES = 8, 12 * MIB
WRITERS = 32
SETTLE_S = 900
KEY = "k{:07}"
WORDS = Path(__file__).resolve().parents[2] / "benches/english.txt"
# The most each may be, about a quarter over the most that runs on CI's machines showed.
# `disk` is all three nodes together, `memory` one node, over what it takes empty.
LIMITS = {
    "disk, one large app": 4.3,
    "disk, small apps": 12.0,
    "disk, files": 3.2,
    "uploaded, one large app": 0.4,
    "uploaded, small apps": 0.4,
    "uploaded, files": 1.1,
    "memory, after the writes": 5.2,
    "memory, highest after a start": 3.2,
}


def say(s):
    print(f"{time.strftime('%H:%M:%S')} {s}", flush=True)


def disk(nodes, files=False) -> int:
    """The bytes in the nodes' data directories: of apps' files, which the store keeps in `.blob`s, or of all else.
    Neither has the write-ahead log, whose size follows no data."""
    total = 0
    for folder, _, names in (step for i in nodes.ids for step in os.walk(nodes.dir(i))):
        for name in names:
            if not name.endswith(".log") and name.endswith(".blob") == files:
                try:
                    total += os.lstat(os.path.join(folder, name)).st_size
                except FileNotFoundError:  # merod removes files as it goes
                    continue
    return total


def memory(nodes, i) -> int:
    kib = subprocess.run(["ps", "-o", "rss=", "-p", str(nodes.procs[i].pid)], capture_output=True, text=True, check=True).stdout
    return int(kib) * 1024


def live_bytes(rows, size) -> int:
    """The keys and values `fill` stores: counted here, since the nodes sample their own count every 5 minutes."""
    return rows * (len(KEY.format(0)) + size)


def settled(what, read, for_s=40, by=0.01):
    """`read()` once it has not grown or shrunk by more than the share `by` for `for_s` seconds."""
    since, last = time.time(), read()

    def still():
        nonlocal since, last
        now = read()
        if abs(now - last) > last * by:
            since, last = time.time(), now
        return time.time() - since >= for_s and (now or 1)

    return wait(what, still, SETTLE_S, 2)


def text_of(n, size) -> str:
    """English of `size` bytes, other words for each `n`."""
    at = (n * 7919 * 61) % (len(text_of.words) - size - 20)
    return f"{n:08}" + text_of.words[at:at + size - 8]


def fill(person, app, rows, size, pool):
    def one(n):
        person.call(app, "set", {"key": KEY.format(n), "value": text_of(n, size)})

    list(pool.map(one, range(rows)))


def highest_after_start(nodes, i) -> int:
    """The most memory node `i` takes from its start until it has settled."""
    highest, done = 0, threading.Event()
    nodes.stop_orderly(i)
    nodes.start_node(i, wait=False)

    def watch():
        nonlocal highest
        while not done.wait(0.1):
            highest = max(highest, memory(nodes, i))

    watcher = threading.Thread(target=watch)
    watcher.start()
    try:
        nodes.wait_healthy(i, 120)
        settled(f"node {i}'s memory after its start", lambda: memory(nodes, i), 20, 0.05)
    finally:
        done.set()
        watcher.join()
    status = Path(f"/proc/{nodes.procs[i].pid}/status")
    if status.exists():  # Linux keeps the highest itself
        highest = max(highest, int(re.search(r"VmHWM:\s+(\d+)", status.read_text())[1]) * 1024)
    return highest


def restarted(nodes) -> tuple[int, int]:
    """The nodes' disk and the most memory one took, each started again: only then is all they hold in table files."""
    highest = max(highest_after_start(nodes, i) for i in nodes.ids)
    return settled("the disk after a start", lambda: disk(nodes)), highest


@contextmanager
def cluster(args, name):
    """A new cluster with its uploads, and a person in it."""
    nodes = fleet(args.workdir / name, args, BASE_PORT)
    uploads = nodes.uploads = Uploads(nodes, args.workdir / f"{name}-uploads", args.cache)
    try:
        nodes.start()
        uploads.start()
        yield nodes, uploads, deep.person(up.World(nodes, None, {}, say), "ann")
    finally:
        uploads.stop()
        nodes.stop()


def uploaded(uploads) -> Counter:
    """The bytes in the bucket by kind, once none came for two of merod's backup passes and the upload after them."""
    settled("what is uploaded", lambda: sum(size for *_, size in list(uploads.bucket.objects)), 200, 0)
    found = bytes_by_kind(uploads.bucket)
    say(f"in the bucket, MiB: { {k: round(v / MIB, 1) for k, v in found.items()} }")
    return found


def of_large_app(args, pool) -> dict:
    found, live = {}, live_bytes(LARGE_ROWS, LARGE_VALUE)
    with cluster(args, "large") as (nodes, uploads, ann):
        before, _ = restarted(nodes)
        sample = lambda: sum(memory(nodes, i) for i in nodes.ids) / nodes.n  # noqa: E731
        empty = settled("the empty nodes' memory", sample, 15, 0.05)
        app = ann.deploy(args.kv_wasm, "large")
        fill(ann, app, LARGE_ROWS, LARGE_VALUE, pool)
        found["memory, after the writes"] = (settled("the nodes' memory", sample, 15, 0.05) - empty) / live
        after, highest = restarted(nodes)
        found["memory, highest after a start"] = (highest - empty) / live
        found["disk, one large app"] = (after - before) / live
        for _ in range(FILES):
            ann.a.put_file(app, os.urandom(FILE_BYTES))
        # Before the next restart: the leader after it uploads the files again.
        sent = uploaded(uploads)
        found["uploaded, files"] = sent["files"] / (FILES * FILE_BYTES)
        found["uploaded, one large app"] = (sent["packs"] + sent["copies"]) / live
        restarted(nodes)
        found["disk, files"] = disk(nodes, files=True) / (FILES * FILE_BYTES)
    return found


def of_small_apps(args, pool) -> dict:
    found, live = {}, SMALL_APPS * live_bytes(SMALL_ROWS, LARGE_VALUE)
    with cluster(args, "small") as (nodes, uploads, ann):
        before, _ = restarted(nodes)
        for app in [ann.deploy(args.kv_wasm, f"small{n}") for n in range(SMALL_APPS)]:
            fill(ann, app, SMALL_ROWS, LARGE_VALUE, pool)
        sent = uploaded(uploads)
        found["uploaded, small apps"] = (sent["packs"] + sent["copies"]) / live
        found["disk, small apps"] = (restarted(nodes)[0] - before) / live
    return found


def main():
    ap = argparse.ArgumentParser(description="Disk, bucket and memory per live byte")
    ap.add_argument("--merod", default=rv2.MEROD)
    ap.add_argument("--meroctl", default=rv2.CLI)
    ap.add_argument("--kv-wasm", default=str(up.TARGET / "app-components/kv.wasm"))
    ap.add_argument("--workdir", type=Path, default=up.TARGET / "footprint")
    ap.add_argument("--cache", type=Path, default=up.TARGET / "backup-uploader")
    ap.add_argument("--json", type=Path)
    args = ap.parse_args()
    args.workdir, args.cache = args.workdir.resolve(), args.cache.resolve()
    shutil.rmtree(args.workdir, ignore_errors=True)
    text_of.words = " ".join(WORDS.read_text().split())
    with ThreadPoolExecutor(WRITERS) as pool:
        found = {**of_large_app(args, pool), **of_small_apps(args, pool)}
    over = [k for k, v in found.items() if not 0 < v <= LIMITS[k]]  # nothing at all was not measured
    table = ["| Bytes per live byte | Now | Limit |", "| --- | ---: | ---: |",
             *(f"| {k} | {v:.2f}{' **not within**' if k in over else ''} | {LIMITS[k]} |" for k, v in found.items())]
    print("\n".join(table))
    if summary := os.environ.get("GITHUB_STEP_SUMMARY"):
        with open(summary, "a") as out:
            out.write("### Bytes per live byte\n\n" + "\n".join(table) + "\n")
    if args.json:
        args.json.write_text(json.dumps(found, indent=2))
    if not over:
        shutil.rmtree(args.workdir)
    return bool(over)


if __name__ == "__main__":
    sys.exit(main())
