"""One measured run of three release `merod` processes, driven by the `state_on_disk` bench.

    drive.py --merod BIN --bench BIN --out FILE.json [--env NAME=VALUE ...] [--keys N] [--rewrites N]

Starts a fresh cluster (`rv2.Cluster`, one process per node, real HTTP), has the bench write
realistic records through it, and samples each node from outside: its directory and write-ahead
log every 250 ms, its CPU (`/proc/PID/stat`) and the bytes it wrote to disk (`/proc/PID/io`) over
the measured writes. Then it kills all three nodes at once with SIGKILL and times each one's
restart, from its start to its first answer on `/health`.

`--count 1` has the operator put the app on one replica before the first write. `--raise-mb N`
instead fills it with N MB of values on one replica, raises it to three while it is written to
(the same move sent again on a refusal, as mdma does) and reports the writes before, during and
after, with how long the raise took. `--lower` does it from three to one. Both report how long the
leader held the writes back around the voter change (`held_ms` in its log), and every answer of the
move, so a move sent twice shows apart from one refused while the first still ran. `--swaps N`
instead leaves the app on the cluster's three copies on four nodes and swaps one node of them for
the free one N times, each node in its turn, so the leader's turn comes too.
"""

import argparse
import json
import os
import re
import shutil
import statistics as st
import subprocess
import sys
import tempfile
import threading
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
import rv2  # noqa: E402
from rollout import OPERATOR_PUBLIC, OPERATOR_SEED  # noqa: E402

METRICS_PORT = 7690  # watch.py reads them


class Cluster(rv2.Cluster):
    def args(self, i):
        return super().args(i) + ["--metrics-listen", f"127.0.0.1:{METRICS_PORT + i}"]


CORES = Path("/tmp/cores")  # the workflow points kernel.core_pattern here
TICKS = os.sysconf("SC_CLK_TCK")


def files(d):
    """The node's allocated bytes, and those of its write-ahead log."""
    total = wal = 0
    for base, _, names in os.walk(d):
        for n in names:
            try:
                size = os.stat(os.path.join(base, n)).st_blocks * 512
            except FileNotFoundError:
                continue
            total += size
            if n.endswith(".log"):
                wal += size
    return total, wal


def cpu(pid):
    f = Path(f"/proc/{pid}/stat").read_text().rsplit(") ", 1)[1].split()
    return (int(f[11]) + int(f[12])) / TICKS


def written(pid):
    return int(Path(f"/proc/{pid}/io").read_text().split("\nwrite_bytes: ")[1].split("\n")[0])


def counters(cl):
    pids = [cl.procs[i].pid for i in cl.ids]
    return [cpu(p) for p in pids], [written(p) for p in pids]


def answers(cl, i, since, times):
    while time.monotonic() - since < 120:
        if cl.health(i):
            times[i] = time.monotonic() - since
            return
        time.sleep(0.005)


def crash_restart(cl):
    """Seconds from each node's start to its first answer, all three killed at once."""
    for p in cl.procs.values():
        p.kill()
    for i in cl.ids:
        cl.kill(i)
    times, waits = {}, []
    for i in cl.ids:
        since = time.monotonic()
        cl.start_node(i, wait=False)
        waits.append(threading.Thread(target=answers, args=(cl, i, since, times)))
        waits[-1].start()
    for w in waits:
        w.join()
    assert len(times) == len(cl.ids), f"a node never answered again: {times}"
    return [times[i] for i in cl.ids]


def keep_crashes(cl, bench, merod, bench_bin):
    """Keep the core, binary, stacks and log of every process that died on its own; whether any did."""
    dead = [("bench", bench_bin, bench.pid, bench.poll())] if bench.poll() else []
    dead += [(f"node{i}", merod, p.pid, p.poll()) for i, p in cl.procs.items() if p.poll() is not None]
    for name, binary, pid, code in dead:
        kept = Path(os.environ.get("RUNNER_TEMP", "/tmp")) / "crashes" / f"{name}-{pid}"
        kept.mkdir(parents=True)
        print(f"::error title=merod bench crash::{name} exited {code}", flush=True)
        shutil.copy(binary, kept)
        for log in cl.workdir.glob("*.log"):
            shutil.copy(log, kept)
        core = CORES / f"core.{pid}"
        if not core.exists():
            print(f"no core of {name}")
            continue
        stacks = subprocess.run(["gdb", "-batch", "-ex", "p $_siginfo", "-ex", "bt 60", "-ex",
                                 "thread apply all bt 30", binary, str(core)], capture_output=True, text=True)
        (kept / "stacks.txt").write_text(stacks.stdout + stacks.stderr)
        print("\n".join([line for line in stacks.stdout.splitlines() if line.startswith("#")][:16]), flush=True)
        subprocess.run(["zstd", "-q", "-T0", "--rm", str(core), "-o", str(kept / "core.zst")], check=True)
    return bool(dead)


def ops(cl, path):
    return rv2.http("GET", cl.url(1) + path, headers={"authorization": f"Bearer {cl.ops_token}"})


def replicas(cl, app):
    return next(a["replicas"] for a in ops(cl, "ops/placement")["apps"] if a["app"] == app)


def move(cl, app, nodes, count):
    """Send the move until it is done, up to an hour; every answer it got."""
    deadline, answers = time.time() + 3600, []
    while True:
        out = subprocess.run(
            [rv2.CLI, "--home", str(cl.workdir / "cfg"), "--api", cl.url(nodes[0]), "--allow-mock",
             "--ops-token", cl.ops_token, "--operator-key-file", str(cl.workdir / "operator.key"),
             "ops", "move", app, "--replicas", ",".join(map(str, nodes)), *(["--count", str(count)] if count else [])],
            capture_output=True, text=True)
        if out.returncode == 0:
            return answers + ["unchanged" if re.search(r'"unchanged":\s*true', out.stdout) else "moved"]
        answers.append(out.stderr.strip()[:300])
        print(f"move refused: {answers[-1]}", flush=True)
        assert time.time() < deadline, "the move never ended"
        time.sleep(1)


def held_by(cl, i):
    """How long each move node `i` led held the app's writes back, in ms, from its log."""
    text = re.sub(r"\x1b\[[0-9;]*m", "", (cl.workdir / f"node{i}.log").read_text(errors="replace"))
    return [int(ms) for ms in re.findall(r"replica move changed the voters.*?held_ms\D+(\d+)", text)]


def held(cl):
    return [ms for i in cl.ids for ms in held_by(cl, i)]


def swap(cl, app, turns):
    """`turns` moves of an app on three nodes to the free one: how long each took and held writes."""
    moves = []
    for turn in range(turns):
        on = replicas(cl, app)
        leaves = next(i for i in [(turn + k) % 4 + 1 for k in range(4)] if i in on)
        to = [i for i in on if i != leaves] + [i for i in cl.ids if i not in on]
        before = {i: len(held_by(cl, i)) for i in cl.ids}
        started = time.monotonic()
        answers = move(cl, app, to, None)
        took = time.monotonic() - started
        new = [(i, ms) for i in cl.ids for ms in held_by(cl, i)[before[i]:]]
        new = new or [(None, None)]  # the base logs no hold
        assert len(new) == 1 and sorted(replicas(cl, app)) == sorted(to), (new, to)
        moves.append({"s": took, "at": time.time() - took, "held": new[0][1], "leader left": new[0][0] == leaves, "answers": answers})
        print({**moves[-1], "answers": len(answers)}, flush=True)
    return moves


def main():
    a = argparse.ArgumentParser()
    a.add_argument("--merod", required=True)
    a.add_argument("--bench", required=True)
    a.add_argument("--out", required=True)
    a.add_argument("--env", action="append", default=[])
    a.add_argument("--keys", default="25000")
    a.add_argument("--rewrites", default="2")
    a.add_argument("--count", type=int)
    a.add_argument("--raise-mb", type=int, default=0)
    a.add_argument("--swaps", type=int, default=0)
    a.add_argument("--rate", default="0")
    a.add_argument("--lower", action="store_true")
    a.add_argument("--settle", type=float, default=15)
    a = a.parse_args()
    work = Path(tempfile.mkdtemp(prefix="merod-bench-"))
    cl = Cluster(work, binary=a.merod, n=4 if a.swaps else 3)
    for i in cl.ids:
        cl.node_env[i] = {"MEROD_OPERATOR_KEY": OPERATOR_PUBLIC, **dict(e.split("=", 1) for e in a.env)}
    (work / "operator.key").write_text(OPERATOR_SEED)
    cl.start()
    done, samples = threading.Event(), []

    def sample():
        while not done.wait(0.25):
            samples.append([files(cl.dir(i)) for i in cl.ids])

    raw = work / "bench.json"
    bench = subprocess.Popen(
        [a.bench, "--bench", "--urls", ",".join(cl.url(i) for i in cl.ids), "--keys", a.keys,
         "--rewrites", a.rewrites, "--wait", "--fill-mb", str(a.raise_mb), "--rate", a.rate, "--out", str(raw)],
        cwd=ROOT / "crates/node", stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)

    def go():
        bench.stdin.write("\n")
        bench.stdin.flush()

    raised = {}

    def raise_it():
        one = replicas(cl, app)
        started = time.monotonic()
        try:
            if a.swaps:
                raised["swaps"] = swap(cl, app, a.swaps)
                return
            to = one[:1] if a.lower else one + [i for i in cl.ids if i not in one]
            raised["answers"] = move(cl, app, to, len(to))
            raised["raise, s"] = time.monotonic() - started
        finally:
            go()  # else the bench waits for a raise that failed

    for line in bench.stdout:
        print(line, end="", flush=True)
        if line.startswith("app "):
            app = line.split()[1]
            count = (3 if a.lower else 1) if a.raise_mb and not a.swaps else a.count
            if count:
                on = replicas(cl, app)
                move(cl, app, on[:count], count)
                assert len(replicas(cl, app)) == count
            fresh = len(held(cl))
            empty = [files(cl.dir(i))[0] for i in cl.ids]
            go()
        if line == "raising\n":
            threading.Thread(target=raise_it).start()
        if line == "measuring\n":
            before = counters(cl)
            sampler = threading.Thread(target=sample)
            sampler.start()
    bench.wait()
    if keep_crashes(cl, bench, a.merod, a.bench):
        done.set()
        sys.exit("a process died during the run")
    after = counters(cl)
    done.set()
    sampler.join()
    r = json.loads(raw.read_text())
    if a.raise_mb:
        row = next(x for x in ops(cl, "ops/placement")["apps"] if x["app"] == app)
        assert len(row["replicas"]) == (1 if a.lower else 3) and "moving" not in row, row
        r |= raised | {"writes held, ms": held(cl)[fresh:]} | {"billed MB": r["billedBytes"] / 1e6}
        if a.rate != "0":
            shutil.copy(f"{raw}.writes", Path(a.out).with_suffix(".writes"))
        Path(a.out).write_text(json.dumps(r, indent=1))
        print(json.dumps(r, indent=1))
        cl.stop()
        for i in cl.ids:
            shutil.copy(cl.workdir / f"node{i}.log", Path(a.out).with_suffix(f".node{i}.log"))
        return shutil.rmtree(work)
    rounds = r["rounds"]
    writes = sum(x["writes"] for x in rounds)
    stored = sum(x["valueBytes"] for x in rounds)
    time.sleep(a.settle)
    settled = [files(cl.dir(i)) for i in cl.ids]
    per_billed = sum(s[0] - e for s, e in zip(settled, empty)) / r["billedBytes"]
    restart = crash_restart(cl)
    nodes = range(len(cl.ids))
    out = {
        "writes/s": writes / sum(x["seconds"] for x in rounds),
        "p50 ms": st.median(x["p50Ms"] for x in rounds),
        "p99 ms": st.median(x["p99Ms"] for x in rounds),
        "node CPU per write, ms": 1e3 * sum(after[0][n] - before[0][n] for n in nodes) / writes,
        "written to disk by the cluster per byte stored": sum(after[1][n] - before[1][n] for n in nodes) / stored,
        "disk per node under load, mean MB": st.mean(s[n][0] for s in samples for n in nodes) / 1e6,
        "disk per node under load, peak MB": max(s[n][0] for s in samples for n in nodes) / 1e6,
        "of it the log (WAL), mean MB": st.mean(s[n][1] for s in samples for n in nodes) / 1e6,
        "of it the log (WAL), peak MB": max(s[n][1] for s in samples for n in nodes) / 1e6,
        "disk per node after 15 s, MB": st.mean(s[0] for s in settled) / 1e6,
        "cluster disk per billed byte": per_billed,
        "restart after a crash, s": st.mean(restart),
        "failed writes": sum(x["errors"] for x in rounds),
    }
    Path(a.out).write_text(json.dumps({"figures": out, "rounds": rounds, "restarts": restart,
                                       "walAtCrash": [s[1] for s in settled]}, indent=1))
    print(json.dumps(out, indent=1))
    cl.stop()
    shutil.rmtree(work)


main()
