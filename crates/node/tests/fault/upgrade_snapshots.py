"""Snapshots across releases: a follower on one release, down while its app's log is cut, comes
back and is sent a snapshot by a leader on the other, in both directions. In between, a node on
this tree that has cut its log goes back to the release.

`upgrade_path.py` rolls whole nodes and never puts an old one behind a new leader's log cut, so
nothing there says whether a snapshot crossed. Here the returning node takes none of its own
(`--snapshot-every` out of reach): a snapshot index past what it had applied is the leader's.

    python3 -I crates/node/tests/fault/upgrade_snapshots.py --from-dir target/upgrade-from \\
        --to-merod target/release/merod
"""

from __future__ import annotations

import argparse
import json
import os
import shutil
import subprocess
import sys
import tarfile
import time
import urllib.request
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rollout  # noqa: E402
import rv2  # noqa: E402
import suite  # noqa: E402
from rollout import Fleet, wait  # noqa: E402
from upgrade_deep import release_key  # noqa: E402

BASE_PORT = 7870
METRICS_PORT = 7890
FROM_RELEASE, TO_RELEASE = "2.3.1000", "2.3.1001"  # what each side attests, as upgrade_path.py's
OLD, NEW = [1, 2, 3], [4, 5]
WRITES = 700  # past 100 entries and past 4 MiB of log, so a leader of any release cuts it
VALUE = "0123456789abcdef" * 768  # 12 KiB, within an event's 16
KEEPS_NO_FILE = "1.0.0-rc.49"  # from it on a follower keeps no snapshot file, and starts without one


class Snapshots(Fleet):
    """A fleet that snapshots every 20 entries, but for the nodes in `none_of_its_own`."""

    none_of_its_own: set[int] = set()

    def args(self, i):
        every = "1000000" if i in self.none_of_its_own else "20"
        return super().args(i) + ["--snapshot-every", every, "--snapshot-scale-bytes", "0",
                                  "--metrics-listen", f"127.0.0.1:{METRICS_PORT + i}"]

    def snapshot_index(self, i, group):
        with urllib.request.urlopen(f"http://127.0.0.1:{METRICS_PORT + i}/metrics", timeout=10) as r:
            lines = r.read().decode().splitlines()
        name = f'calimero_group_snapshot_index{{group="{group}"}} '
        return next((int(float(ln[len(name):])) for ln in lines if ln.startswith(name)), 0)


    def log_entries(self, i, group):
        """What the stopped node's log holds of `group`."""
        out = subprocess.run([self.binaries[i], "inspect", "--data-dir", str(self.dir(i))],
                             capture_output=True, text=True, check=True).stdout
        return json.loads(out)["groups"][str(group)]["logEntries"]


def put(owner, app, node, key, value):
    """A write, sent again as a client does while the app elects a leader (a move ends in one)."""
    deadline = time.time() + 30
    while True:
        try:
            return owner.call(app, "set", {"key": key, "value": value}, node=node)["index"]
        except rv2.HttpError as e:
            if e.status != 503 or time.time() > deadline:
                raise
            time.sleep(0.2)


def snapshot_crosses(fleet, owner, wasm, replicas, behind, writes):
    """An app on `replicas`, whose node `behind` is down while the others write and cut."""
    app = owner.deploy(wasm, f"behind-{behind}")
    fleet.operate("move", app, "--replicas", ",".join(map(str, replicas)))
    wait(f"{app} on {replicas}", lambda: rollout._placed(fleet, app, replicas))
    first = put(owner, app, replicas[1], "first", "kept")
    wait("every replica has it", lambda: all(
        (fleet.app_status(i, app) or {"applied": 0})["applied"] >= first for i in replicas))
    status = fleet.app_status(behind, app)
    group, had = status["group"], status["applied"]
    fleet.kill(behind)
    others = [i for i in replicas if i != behind]
    leader = wait("another replica leads", lambda: fleet.app_leader(app))
    assert leader in others, f"node {leader} leads, not one of {others}"

    with ThreadPoolExecutor(8) as pool:
        last = max(pool.map(lambda n: put(owner, app, leader, f"k{n % 10}", f"{n}{VALUE}"), range(writes)))
    # The leader's own snapshot, after which it cuts.
    time.sleep(3)
    fleet.none_of_its_own = fleet.none_of_its_own | {behind}
    fleet.start_node(behind)
    wait(f"node {behind} has caught up", lambda: fleet.app_status(behind, app)["applied"] >= last)
    at = fleet.snapshot_index(behind, group)
    sides = {i: "the release" if fleet.binaries[i] == fleet.binaries[2] else "this tree" for i in (leader, behind)}
    print(f"   node {behind} ({sides[behind]}) had {had}, caught up to {last} from node {leader} "
          f"({sides[leader]}); its snapshot is at {at}", flush=True)
    assert at > had, f"no snapshot was sent to node {behind}: its own is at {at}, it had applied {had}"
    # Read on the node itself: its own copy, not a relayed answer.
    got = owner.view(app, "get", {"key": "first"}, node=behind, stale=True)
    assert got["result"] == "kept", f"what the snapshot carried: {got}"
    return app, group, leader, last


def rolls_back(fleet, owner, app, group, leader, last, binary, makes_file):
    """A follower on this tree has cut its log and holds no snapshot file: the release starts on
    its data, makes its own snapshot where it needs one (`makes_file`), and goes on."""
    node = next(i for i in NEW if i != leader)
    files = lambda: list((fleet.dir(node) / "snapshots").glob(f"g{group}-*.snap"))  # noqa: E731
    wait(f"node {node} applied it all and keeps no file", lambda: not files() and
         fleet.app_status(node, app)["applied"] >= last and fleet.snapshot_index(node, group) > WRITES / 2)
    at = fleet.snapshot_index(node, group)
    fleet.kill(node)
    entries = fleet.log_entries(node, group)
    assert entries < last / 2, f"node {node} holds {entries} of {last} log entries: its log was not cut"
    fleet.none_of_its_own = fleet.none_of_its_own | {node}
    fleet.binaries[node] = binary
    fleet.start_node(node)
    wait(f"the release on node {node}'s data", lambda: (files() or not makes_file) and
         fleet.app_status(node, app)["applied"] >= last)
    kept = fleet.snapshot_index(node, group)
    assert kept >= at, f"node {node} had its snapshot at {at}, and at {kept} on the release"
    after = put(owner, app, leader, "after", "rollback")
    wait(f"node {node} goes on applying", lambda: fleet.app_status(node, app)["applied"] >= after)
    for key in ("first", *(f"k{n}" for n in range(10)), "after"):
        here, there = (owner.view(app, "get", {"key": key}, node=i, stale=True)["result"] for i in (node, leader))
        assert here is not None and here == there, f"{key} on node {node}: {str(here)[:60]}, on the leader: {str(there)[:60]}"
    made = [f.name for f in files()]
    assert bool(made) == makes_file, f"the release made {made}"
    print(f"   node {node} had its snapshot at {at}, {entries} of {last} log entries and no file; the release made {made}", flush=True)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--from-dir", required=True, help="the release's assets, as scripts/fetch-release.sh lays them out")
    ap.add_argument("--to-merod", required=True)
    ap.add_argument("--writes", type=int, default=WRITES, help="fewer than a log cut needs must fail the run")
    ap.add_argument("--workdir", default="target/upgrade-snapshots")
    args = ap.parse_args()
    frm, wd = Path(args.from_dir).resolve(), Path(args.workdir).resolve()
    shutil.rmtree(wd, ignore_errors=True)
    wd.mkdir(parents=True)
    with tarfile.open(frm / "kv-store-test-fixture.mpk") as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (wd / "kv.wasm").write_bytes(tar.extractfile(name).read())
    fleet = Snapshots(wd, base_port=BASE_PORT + int(os.environ.get("WORKFLOW_PORT_OFFSET", "0")),
                      cluster="upgrade-snapshots", binary=str(frm / "merod"), meroctl=str(frm / "meroctl"),
                      release=FROM_RELEASE)
    makes_file = release_key((frm / "VERSION").read_text().strip()) < release_key(KEEPS_NO_FILE)
    began = time.time()
    try:
        fleet.start()
        owner = suite.Account(fleet, "olga", 0).sign_up()
        fleet.operate("release", TO_RELEASE)
        for i in NEW:
            fleet.join(i, str(Path(args.to_merod).resolve()), TO_RELEASE)
        print("== a leader on this tree, a follower on the release", flush=True)
        done = snapshot_crosses(fleet, owner, wd / "kv.wasm", [1, 4, 5], 1, args.writes)
        print("== a node goes back to the release after it cut its log", flush=True)
        rolls_back(fleet, owner, *done, str(frm / "merod"), makes_file)
        print("== a leader on the release, a follower on this tree", flush=True)
        behind = next(i for i in NEW if fleet.binaries[i] != str(frm / "merod"))
        snapshot_crosses(fleet, owner, wd / "kv.wasm", [2, 3, behind], behind, args.writes)
    finally:
        fleet.stop()
    print(f"DONE in {time.time() - began:.0f}s")
    shutil.rmtree(wd, ignore_errors=True)


if __name__ == "__main__":
    main()
