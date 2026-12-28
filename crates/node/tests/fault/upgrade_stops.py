"""A stop across releases: a node on this tree that leads an app whose other replicas run the
pinned release stops on SIGTERM, and one of them leads the app at once, without an election.

    python3 -I crates/node/tests/fault/upgrade_stops.py --from-dir target/upgrade-from \\
        --to-merod target/release/merod
"""

from __future__ import annotations

import argparse
import os
import shutil
import signal
import sys
import tarfile
import time
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rollout  # noqa: E402
import suite  # noqa: E402
from rollout import Fleet, wait  # noqa: E402
from upgrade_snapshots import FROM_RELEASE, TO_RELEASE, put  # noqa: E402

BASE_PORT = 7910
OLD, NEW = [1, 2, 3], 4
AT_ONCE_S = 2.0  # an election after a leader is gone takes about 4 s


def hand_lead(fleet, owner, app, replicas, node):
    """Have `node` lead `app`. While its leader is paused only `node` can be elected: the third replica
    was stopped before the last entry, and nobody votes for one that lacks it."""
    leader = wait("the app is led", lambda: fleet.app_leader(app))
    if leader == node:
        return
    behind = next(i for i in replicas if i not in (leader, node))
    fleet.kill(behind)
    put(owner, app, node, "ahead", "kept")
    fleet.pause(leader)
    try:
        fleet.start_node(behind)
        wait(f"node {node} leads {app}", lambda: (fleet.app_status(node, app) or {}).get("is_leader"))
    finally:
        fleet.resume(leader)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--from-dir", required=True, help="the release's assets, as scripts/fetch-release.sh lays them out")
    ap.add_argument("--to-merod", required=True)
    ap.add_argument("--signal", default="TERM", help="KILL must fail the run")
    ap.add_argument("--workdir", default="target/upgrade-stops")
    args = ap.parse_args()
    frm, wd = Path(args.from_dir).resolve(), Path(args.workdir).resolve()
    shutil.rmtree(wd, ignore_errors=True)
    wd.mkdir(parents=True)
    with tarfile.open(frm / "kv-store-test-fixture.mpk") as tar:
        name = next(n for n in tar.getnames() if n.endswith(".wasm"))
        (wd / "kv.wasm").write_bytes(tar.extractfile(name).read())
    fleet = Fleet(wd, base_port=BASE_PORT + int(os.environ.get("WORKFLOW_PORT_OFFSET", "0")),
                  cluster="upgrade-stops", binary=str(frm / "merod"), meroctl=str(frm / "meroctl"),
                  release=FROM_RELEASE)
    began = time.time()
    try:
        fleet.start()
        owner = suite.Account(fleet, "olga", 0).sign_up()
        fleet.operate("release", TO_RELEASE)
        fleet.join(NEW, str(Path(args.to_merod).resolve()), TO_RELEASE)
        app, replicas = owner.deploy(wd / "kv.wasm", "stops"), [1, 2, NEW]
        fleet.operate("move", app, "--replicas", ",".join(map(str, replicas)))
        wait(f"{app} on {replicas}", lambda: rollout._placed(fleet, app, replicas))
        hand_lead(fleet, owner, app, replicas, NEW)
        put(owner, app, 1, "first", "kept")
        stopping, asked = fleet.procs[NEW], time.time()
        stopping.send_signal(getattr(signal, f"SIG{args.signal}"))
        leader = wait("a replica on the release leads", lambda: next(
            (i for i in (1, 2) if (fleet.app_status(i, app) or {}).get("is_leader")), None), every=0.05)
        took = time.time() - asked
        print(f"   node {NEW} (this tree) stopped; node {leader} (the release) led after {took:.2f} s", flush=True)
        assert took < AT_ONCE_S, f"node {leader} led only after {took:.2f} s: by an election"
        assert stopping.wait(timeout=20) == 0, f"node {NEW} exited with {stopping.returncode}"
        put(owner, app, leader, "second", "kept")
        assert owner.view(app, "get", {"key": "first"}, node=leader)["result"] == "kept"
    finally:
        fleet.stop()
    print(f"DONE in {time.time() - began:.0f}s")
    shutil.rmtree(wd, ignore_errors=True)


if __name__ == "__main__":
    main()
