"""What a leader does while a real `merod`, of the pinned release or of this tree, takes long to
install its snapshot, and when that node dies in the middle.

    slow_receivers.py --from-dir DIR --to-merod BIN

The receiver is slowed by pausing its process most of the time from the moment its install
starts, so it still answers now and then, as a loaded node does. Counted from the logs: the
snapshots the leader sent it, and when the install began and ended.
"""

import argparse
import re
import shutil
import signal
import sys
import tarfile
import threading
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
import rollout  # noqa: E402
import suite  # noqa: E402
import upgrade_snapshots as us  # noqa: E402
from rollout import wait  # noqa: E402

LOG = "info,openraft=warn,openraft::replication::snapshot_transmitter=info,openraft::core::sm::worker=info"
KEYS = 10000  # of 12 KiB each
SLOW = 60  # s, past the 30 s after which the leader's request ends


class Fleet(us.Snapshots):
    def start_node(self, i, wait=True):
        self.node_env[i] = {"RUST_LOG": LOG}
        super().start_node(i, wait)

    def lines(self, i, since=0):
        with (self.workdir / f"node{i}.log").open("rb") as f:
            f.seek(since)
            return re.sub(r"\x1b\[[0-9;]*m", "", f.read().decode(errors="replace")).splitlines()

    def end(self, i):
        return (self.workdir / f"node{i}.log").stat().st_size


def slow(proc, until):
    """Let `proc` run 10 ms of each second until `until` is set."""
    while not until.is_set() and proc.poll() is None:
        proc.send_signal(signal.SIGSTOP)
        until.wait(1)
        proc.send_signal(signal.SIGCONT)
        time.sleep(0.01)


def case(fleet, owner, wasm, name, replicas, behind, kill_after=None):
    app = owner.deploy(wasm, name)
    fleet.operate("move", app, "--replicas", ",".join(map(str, replicas)))
    wait(f"{app} on {replicas}", lambda: rollout._placed(fleet, app, replicas))
    others = [i for i in replicas if i != behind]
    first = us.put(owner, app, others[0], "first", "kept")
    wait("every replica has it", lambda: all(
        (fleet.app_status(i, app) or {"applied": 0})["applied"] >= first for i in replicas))
    fleet.kill(behind)
    leader = wait("another replica leads", lambda: fleet.app_leader(app))
    assert leader in others
    with ThreadPoolExecutor(8) as pool:
        last = max(pool.map(lambda n: us.put(owner, app, leader, f"k{n}", f"{n}{us.VALUE}"), range(KEYS)))
    time.sleep(3)
    fleet.none_of_its_own = fleet.none_of_its_own | {behind}
    sent, got = fleet.end(leader), fleet.end(behind)
    fleet.start_node(behind)
    began = done = None
    deadline = time.monotonic() + 120
    while began is None and time.monotonic() < deadline:
        # The app's install, not a system group's: those hold a few rows and end at once.
        if any("Done install" in ln for ln in fleet.lines(behind, got)):
            got = fleet.end(behind)
        elif any("install complete snapshot" in ln for ln in fleet.lines(behind, got)):
            began = time.monotonic()
        time.sleep(0.002)
    assert began, "no install began"
    until = threading.Event()
    slowed = threading.Thread(target=slow, args=(fleet.procs[behind], until))
    slowed.start()
    what = ""
    if kill_after:
        time.sleep(kill_after)
        until.set()
        slowed.join()
        assert not any("Done install" in ln for ln in fleet.lines(behind, got)), "installed before it was killed"
        fleet.kill(behind)
        killed = time.monotonic()
        fleet.start_node(behind)
        what = f"killed after {kill_after} s, "
    else:
        time.sleep(SLOW)
        assert not any("Done install" in ln for ln in fleet.lines(behind, got)), "not slowed enough"
        until.set()
        slowed.join()
        killed = time.monotonic()
    deadline = killed + 700
    while (fleet.app_status(behind, app) or {"applied": 0})["applied"] < last:
        assert time.monotonic() < deadline, "the node never caught up"
        time.sleep(0.2)
    done = time.monotonic() - killed
    lines = [ln for ln in fleet.lines(leader, sent) if "snapshot_transmitter" in ln]
    sends = sum("has read snapshot" in ln for ln in lines)
    side = {i: "rc.47" if "upgrade-from" in fleet.binaries[i] else "this tree" for i in (leader, behind)}
    print(f"RESULT leader {side[leader]}, receiver {side[behind]}: {what or f'slow for {SLOW} s, '}"
          f"sends {sends}, caught up {done:.1f} s after the {'kill' if kill_after else 'slowing'} ended", flush=True)
    for ln in lines:
        print("   leader:", ln[:260], flush=True)
    kept = owner.view(app, "get", {"key": "first"}, node=behind, stale=True)
    assert kept["result"] == "kept", kept


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--from-dir", required=True)
    ap.add_argument("--to-merod", required=True)
    a = ap.parse_args()
    frm, wd = Path(a.from_dir).resolve(), Path("target/slow-receivers").resolve()
    shutil.rmtree(wd, ignore_errors=True)
    wd.mkdir(parents=True)
    with tarfile.open(frm / "kv-store-test-fixture.mpk") as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (wd / "kv.wasm").write_bytes(tar.extractfile(name).read())
    fleet = Fleet(wd, base_port=us.BASE_PORT, cluster="slow-receivers", binary=str(frm / "merod"),
                  meroctl=str(frm / "meroctl"), release=us.FROM_RELEASE)
    failed = []
    try:
        fleet.start()
        owner = suite.Account(fleet, "olga", 0).sign_up()
        fleet.operate("release", us.TO_RELEASE)
        for i in (4, 5, 6):
            fleet.join(i, str(Path(a.to_merod).resolve()), us.TO_RELEASE)
        for name, replicas, behind, kill in (
            ("old-slow", [1, 4, 5], 1, None),
            ("old-killed-early", [1, 4, 5], 1, 5),
            ("old-killed-late", [1, 4, 5], 1, 45),
            ("new-slow", [4, 5, 6], 6, None),
            ("new-killed-early", [4, 5, 6], 6, 5),
            ("new-killed-late", [4, 5, 6], 6, 45),
            ("old-leader", [2, 3, 6], 6, None),
        ):
            print(f"== {name}", flush=True)
            try:
                case(fleet, owner, wd / "kv.wasm", name, replicas, behind, kill)
            except Exception as e:  # noqa: BLE001 - the other cases still tell something
                failed.append(name)
                print(f"RESULT {name}: FAILED {type(e).__name__}: {str(e)[:400]}", flush=True)
                if fleet.procs.get(behind) is None:
                    fleet.start_node(behind)
    finally:
        fleet.stop()
    sys.exit(f"failed: {failed}" if failed else 0)


main()
