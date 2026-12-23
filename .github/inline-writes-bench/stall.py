"""How often one cluster test stalls: stall.py RUNS AT_ONCE. Run in the branch's checkout.

A run that has not ended after 60 s, or fails, is a stall; its log is kept."""

import json
import re
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

TEST = "cluster::release_approvals::a_publisher_package_is_upgraded_by_its_customers_owner_and_admins"
runs, at_once = int(sys.argv[1]), int(sys.argv[2])
built = subprocess.run("cargo test -p calimero-node --test it --no-run --message-format=json", shell=True,
                       stdout=subprocess.PIPE, text=True, check=True).stdout
exe = next(m["executable"] for m in map(json.loads, built.splitlines())
           if m.get("executable") and m["target"]["name"] == "it")
kept = Path("stalls")
kept.mkdir()


def stacks(pid, i):
    """Every thread's stack while the test is past its usual time."""
    with (kept / f"{i}.stacks").open("w") as out:
        subprocess.run(["sudo", "gdb", "-p", str(pid), "-batch", "-ex", "thread apply all bt 40"],
                       stdout=out, stderr=subprocess.STDOUT, timeout=30, check=False)


def once(i):
    began, log = time.time(), kept / f"{i}.log"
    with log.open("w") as out:
        p = subprocess.Popen([exe, "--exact", TEST, "--nocapture"], cwd="crates/node", stdout=out, stderr=subprocess.STDOUT)
        try:
            try:
                code = p.wait(45)
            except subprocess.TimeoutExpired:
                stacks(p.pid, i)
                code = p.wait(45)
        except subprocess.TimeoutExpired:
            p.kill()
            p.wait()
            code = "no end in 90 s"
    said = log.read_text()
    waits = len(re.findall(r"did not commit", said))
    if code == 0 and not waits:
        log.unlink()
        (kept / f"{i}.stacks").unlink(missing_ok=True)
    return code, waits, time.time() - began


with ThreadPoolExecutor(at_once) as pool:
    done = list(pool.map(once, range(runs)))
took = sorted(t for _, _, t in done)
bad = [d for d in done if d[0] != 0]
print(f"| {runs} runs, {at_once} at once | not passed {len(bad)} | a commit took over 10 s in {sum(w > 0 for _, w, _ in done)} |"
      f" seconds: median {took[len(took) // 2]:.1f}, longest {took[-1]:.1f}, over 1.5 medians {sum(t > 1.5 * took[len(took) // 2] for t in took)} |", flush=True)
assert len(done) == runs and took[0] > 1, "the test did not run"
