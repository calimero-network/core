"""What it costs and brings that a leader writes a new file before a node joins: new_file.py TEST_BINARY

One leader with an app of 1 GiB, and its file with LOG_MIB of log after it; a budget is 205 MiB.
Then a node joins, sent the new file or the old one and the log, while 5 MiB a second are written.
Both read from disk, not from the page cache.
Reported, not judged.
"""

import json
import os
import statistics
import subprocess
import sys

PAIRS, LOG_MIB = int(os.environ.get("PAIRS", "3")), int(os.environ["LOG_MIB"])


def measured(test, side, log_mib):
    env = os.environ | {"LOG_MIB": str(log_mib)} | ({"SEND_OLD_FILE": "1"} if side == "old" else {})
    out = subprocess.run([sys.argv[1], "--nocapture", test], env=env, capture_output=True, text=True, timeout=600)
    if "1_gib" in test:
        print("\n".join(ln for ln in out.stderr.splitlines() if "PIECE" in ln), file=sys.stderr)
    line = next((ln for ln in out.stdout.splitlines() if "RUN {" in ln), None)
    assert out.returncode == 0 and line, out.stdout[-3000:] + out.stderr[-3000:]
    got = json.loads(line[line.index("{"):])
    print(json.dumps({"side": side} | got), file=sys.stderr, flush=True)
    return got


def run(side):
    got = measured("a_node_joins_an_app_of_1_gib", side, LOG_MIB)
    assert got["new"] == (side == "new") and got["log_mib"] >= 205, (side, got)
    return got


runs = {"new": [], "old": []}
for pair in range(PAIRS):
    for side in ("new", "old") if pair % 2 else ("old", "new"):
        runs[side].append(run(side))


def shown(side, name):
    v = [r[name] for r in runs[side]]
    return f"{statistics.median(v):.1f} ({min(v):.1f} to {max(v):.1f})"


print(f"### 1 GiB of state, {runs['new'][0]['log_mib']} MiB of log after the old file\n")
print("| median (range) | the old file is sent | a new file is sent |\n|---|---|---|")
print(f"| until the node has everything | {shown('old', 'joined_s')} | {shown('new', 'joined_s')} |")
print(f"| transfers it took | {shown('old', 'sends')} | {shown('new', 'sends')} |")
print(f"| longest log on the leader, MiB | {shown('old', 'leader_log_mib')} | {shown('new', 'leader_log_mib')} |")
print(f"| longest log on the follower, MiB | {shown('old', 'follower_log_mib')} | {shown('new', 'follower_log_mib')} |")
print(f"| to write a file of the state alone | {shown('old', 'write_s')} | {shown('new', 'write_s')} |")
