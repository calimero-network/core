"""Runs `request_latency` against `merod` processes, one per node, with the default 50 ms access
lease: processes.py --merod FILE --bench FILE --app FILE --out FILE [--nodes 3] -- BENCH_ARGS"""

import argparse
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
from rv2 import Cluster  # noqa: E402

LEASE_MS = "50"


class Nodes(Cluster):
    def args(self, i):
        return [*super().args(i), "--sys-read-lease-ms", LEASE_MS]


p = argparse.ArgumentParser()
for flag in ("--merod", "--bench", "--app", "--out"):
    p.add_argument(flag, required=True, type=lambda f: str(Path(f).resolve()))
p.add_argument("--nodes", type=int, default=3)
p.add_argument("rest", nargs="+")
a = p.parse_args()
with tempfile.TemporaryDirectory() as d:
    nodes = Nodes(Path(d), n=a.nodes, binary=a.merod)
    try:
        nodes.start()
        done = subprocess.run(
            [a.bench, "--bench", "--allow-mock", "--sys-read-lease-ms", LEASE_MS, "--app", a.app, "--out", a.out,
             "--urls", ",".join(nodes.url(i) for i in nodes.ids), "--ops-token", nodes.ops_token,
             "--pids", ",".join(str(nodes.procs[i].pid) for i in nodes.ids), *a.rest],
            cwd=ROOT / "crates/node", timeout=1200)
        alive = nodes.running()
        if alive != nodes.ids or done.returncode:
            for i in nodes.ids:
                print(f"--- node {i}\n{(Path(d) / f'node{i}.log').read_text()[-3000:]}", file=sys.stderr)
        # A node that died on a signal exits as a shell would say it, so its core is kept.
        died = [-nodes.procs[i].returncode for i in nodes.ids if i not in alive]
        code = 128 + max(died) if any(d > 0 for d in died) else int(bool(died or done.returncode))
    finally:
        nodes.stop()
sys.exit(code)
