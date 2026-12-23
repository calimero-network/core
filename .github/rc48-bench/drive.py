#!/usr/bin/env python3
"""Measures merod processes of both sides on one machine: drive.py WHAT BIN_DIR OUT_DIR MACHINE

WHAT is `speed`, `move`, or a storage case: `small`, `large`, `burst`, `idle`. Writes one
<side>-<round>.json per run; a run that fails writes its error there and the next one goes on.
"""
import json, os, re, shutil, subprocess, sys, time, traceback
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "crates/node/tests/fault"))
import rv2  # noqa: E402
from rollout import OPERATOR_PUBLIC  # noqa: E402

QUICK = os.environ.get("QUICK") == "1"
WORK = Path(os.environ.get("WORK") or os.environ["RUNNER_TEMP"]) / "cluster"
KIB = 1024
MINUTE = 2 if QUICK else 60
OLD, NEW, AGAIN, ONE = "old", "new", "old-again", "new-one-copy"
BINARY = {OLD: "old", NEW: "new", AGAIN: "old", ONE: "new", "as-is": "new", "as-is-again": "new", "default": "default", "128k": "128k"}
BY_ROUND = ("speed", "write-buffer")
SIDES = {"speed": [OLD, NEW, AGAIN], "small": [OLD, NEW, AGAIN, ONE], "large": [OLD, NEW], "burst": [OLD, NEW],
         "idle": [OLD, NEW], "move": [OLD, NEW],
         "write-buffer": ["as-is", "default", "128k", "as-is-again", OLD]}
LOADS = {  # name: mode, clients, value bytes
    "get 1 KB, 1 client": ("get", 1, KIB), "get 1 KB, 16 clients": ("get", 16, KIB), "get 1 KB, 64 clients": ("get", 64, KIB),
    "set 1 KB, 1 client": ("set", 1, KIB), "set 1 KB, 16 clients": ("set", 16, KIB), "set 1 KB, 64 clients": ("set", 64, KIB),
    "get 64 KB, 16 clients": ("get", 16, 64 * KIB), "get 256 KB, 16 clients": ("get", 16, 256 * KIB),
}
BUFFER_LOADS = ("get 1 KB, 64 clients", "get 64 KB, 16 clients", "get 256 KB, 16 clients")
ROUNDS = 1 if QUICK else 5
SECS = 2 if QUICK else 8
FILLS = {"small": ("mixed", 40_000), "large": ("mixed", 250_000), "burst": ("iot", 60_000)}
HISTORY = ("e", "j", "q")  # row tags: events, and the retry records and their order
IMMUTABLE = (".sst", ".blob", ".snap")


def held(root):
    """The bytes in a node's files by kind, and what is reserved on the disk past them."""
    out = {"tables": 0, "write-ahead log": 0, "snapshot files": 0, "other": 0, "reserved": 0}
    for base, _, names in os.walk(root):
        for name in names:
            try:
                stat = os.stat(os.path.join(base, name))
            except FileNotFoundError:
                continue
            kind = ("snapshot files" if "/snapshots" in base else "write-ahead log" if name.endswith(".log")
                    else "tables" if name.endswith((".sst", ".blob")) else "other")
            out[kind] += stat.st_size
            out["reserved"] += max(0, stat.st_blocks * 512 - stat.st_size)
    return out


class Cluster(rv2.Cluster):
    def args(self, i):
        a = super().args(i)
        at = a.index("--backup-dir")  # production nodes have none
        return a[:at] + a[at + 2:]


class Side:
    """One side's cluster, and the load program told what to do on it."""

    def __init__(self, side, binaries, n=3):
        shutil.rmtree(WORK, ignore_errors=True)
        WORK.mkdir(parents=True)
        self.binary = str(binaries / f"merod-{BINARY[side]}")
        self.reader = str(binaries / "merod-new")  # rc.47's `inspect` does not tell the kinds apart
        self.cl = Cluster(WORK, binary=self.binary, n=n)
        self.cl.node_env = {i: {"MEROD_OPERATOR_KEY": OPERATOR_PUBLIC, "RUST_LOG": "warn"} for i in self.cl.ids}
        self.cl.start()
        self.load = subprocess.Popen(
            [str(binaries / "rc48_load"), "--urls", ",".join(self.cl.url(i) for i in self.cl.ids), "--wasm", str(binaries / "kv.wasm"),
             "--ops-token", self.cl.ops_token, "--pids", ",".join(str(self.cl.procs[i].pid) for i in self.cl.ids)],
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
        self.empty = None

    def tell(self, **command):
        self.load.stdin.write(json.dumps(command) + "\n")
        self.load.stdin.flush()
        line = self.load.stdout.readline()
        assert line, f"the load ended on {command}"
        got = json.loads(line)
        print(f"  {json.dumps(command)[:90]}: {json.dumps(got)[:400]}", flush=True)
        return got

    def leader(self, app):
        while not (leader := self.cl.app_leader(app)):
            time.sleep(0.1)
        return leader

    def close(self):
        self.load.kill()
        self.load.wait()
        ended = [i for i in self.cl.ids if self.cl.procs[i].poll() is not None]
        self.cl.stop()
        assert not ended, f"nodes {ended} ended by themselves"

    def billed(self, rows):
        """Each app's billed bytes, added up: the most any node says. A node counts them every 5 minutes."""
        if QUICK:
            return max(r["tags"].get("c", 0) for r in rows)
        said = []
        for i in self.cl.ids:
            text = metrics(self.cl, i)
            said.append(sum(float(v) for v in re.findall(r"^calimero_app_state_bytes\{[^}]*\} (\S+)$", text, re.M)))
        return max(said)

    def copy(self, i):
        """A copy of the stopped node `i`'s store, for `split`."""
        to = WORK / f"copy-{i}"
        shutil.copytree(self.cl.dir(i), to, copy_function=lambda a, b: (os.link if str(a).endswith(IMMUTABLE) else shutil.copy2)(a, b))
        return to

    def split(self, copy):
        """Its logical bytes by kind, as `merod inspect` reads them, and its tables with the log written into them."""
        subprocess.run([self.binary, "inspect", "--data-dir", str(copy)], capture_output=True, check=True)  # opening it does that
        flushed = held(copy)["tables"]
        out = subprocess.run([self.reader, "inspect", "--data-dir", str(copy)], capture_output=True, text=True)
        shutil.rmtree(copy)
        assert out.returncode == 0, out.stderr[-600:]
        groups = json.loads(out.stdout)["groups"].values()
        tags = {}
        for g in groups:
            for tag, (_, size) in g["stateByTag"].items():
                tags[tag] = tags.get(tag, 0) + size
        history = sum(tags.get(t, 0) for t in HISTORY)
        return {"state": sum(tags.values()) - history, "history": history, "log": sum(g["logBytes"] for g in groups), "tags": tags, "flushed": flushed}

    def point(self, name):
        for i in self.cl.ids:
            self.cl.pause(i)
        try:
            files = [held(self.cl.dir(i)) for i in self.cl.ids]
            copies = [self.copy(i) for i in self.cl.ids]
        finally:
            for i in self.cl.ids:
                self.cl.resume(i)
        got = {"files": files, "rows": [self.split(c) for c in copies]}
        for n, row, (empty, tables) in zip(files, got["rows"], self.empty or [({}, 0)] * len(files)):
            for kind in n:
                n[kind] -= empty.get(kind, 0) if kind != "reserved" else 0
            row["flushed"] -= tables
        if self.empty:
            total = sum(sum(n.values()) for n in files)
            print(f"  {name}: cluster {total / 1e6:.1f} MB; {json.dumps(got)[:900]}", flush=True)
        return got


def metrics(cl, i):
    import urllib.request
    req = urllib.request.Request(cl.url(i) + "ops/metrics", headers={"authorization": f"Bearer {cl.ops_token}"})
    return urllib.request.urlopen(req, timeout=60).read().decode()


def storage(s, what, side):
    out = {"points": {}}
    app = s.tell(do="apps", count=1)["first"]
    if side == ONE:
        on = s.leader(app)
        out["placed"] = s.tell(do="move", to=[on], count=1, limit=120)
        assert out["placed"]["done"], out["placed"]
    time.sleep(0.2 * MINUTE)
    empty = s.point("empty")
    s.empty = [(files, rows["flushed"]) for files, rows in zip(empty["files"], empty["rows"])]
    if what == "idle":
        out["fill"] = s.tell(do="apps", count=110 if QUICK else 1000)
    else:
        kind, keys = FILLS[what]
        out["fill"] = s.tell(do="fill", kind=kind, keys=keys // 100 if QUICK else keys, conns=64)
        assert out["fill"]["errors"] == 0, out["fill"]
    out["points"]["right after"] = s.point("right after")
    time.sleep(1.25 * MINUTE)
    out["points"]["75 s later"] = s.point("75 s later")
    time.sleep(11 * MINUTE)  # the node's retry records live ten minutes
    if what != "idle":
        s.tell(do="fill", kind=kind, keys=300, conns=4, round=9)  # an entry's apply drops what aged out
        time.sleep(1.25 * MINUTE)
    out["points"]["steady"] = steady = s.point("steady")
    out["billed"] = s.billed(steady["rows"])  # nothing was deleted, so it holds for the points before too
    print(f"  billed {out['billed'] / 1e6:.1f} MB", flush=True)
    return out


def speed(s, only=None):
    app = s.tell(do="apps", count=1)["first"]
    out = {}
    for name, (mode, conns, size) in LOADS.items():
        if only and name not in only:
            continue
        out[name] = s.tell(do="load", mode=mode, conns=conns, size=size, secs=SECS, node=s.leader(app) - 1)
    if only:
        return {"loads": out}
    s.tell(do="apps", count=60)
    time.sleep(0.5 * MINUTE)
    out["first write after idle"] = s.tell(do="first")
    return {"loads": out}


def move(s):
    app = s.tell(do="apps", count=1)["first"]
    out = {"fill": s.tell(do="fill", kind="text", size=16 * KIB, keys=600 if QUICK else 64_000, conns=32), "moves": []}
    assert out["fill"]["errors"] == 0, out["fill"]
    time.sleep(0.5 * MINUTE)
    on = placed(s, app)
    for turn in range(1 if QUICK else 4):
        leaves = next(i for i in [(turn + k) % 4 + 1 for k in range(4)] if i in on)
        to = [i for i in on if i != leaves] + [i for i in s.cl.ids if i not in on]
        was = s.leader(app)
        got = s.tell(do="move", to=to, rate=100, before=10, after=10, limit=900)
        out["moves"].append(got | {"leader left": was == leaves})
        if not got["done"]:
            break
        on = placed(s, app)
    return out


def placed(s, app):
    row = rv2.http("GET", s.cl.url(1) + "ops/placement", headers={"authorization": f"Bearer {s.cl.ops_token}"})
    return next(a["replicas"] for a in row["apps"] if a["app"] == app)


def main():
    what, binaries, out, machine = sys.argv[1], Path(sys.argv[2]).resolve(), Path(sys.argv[3]).resolve(), int(sys.argv[4])
    out.mkdir(parents=True)
    names = SIDES[what]
    for turn in range(1, ROUNDS + 1) if what in BY_ROUND else [1]:
        first = (machine + turn) % len(names)  # each machine and round begins with another side
        for side in names[first:] + names[:first]:
            print(f"{side}, round {turn}", flush=True)
            began, got, s = time.monotonic(), {}, None
            try:
                s = Side(side, binaries, n=4 if what == "move" else 3)
                got = {"speed": lambda: speed(s), "write-buffer": lambda: speed(s, BUFFER_LOADS), "move": lambda: move(s)}.get(what, lambda: storage(s, what, side))()
            except Exception as e:
                traceback.print_exc()
                got["failed"] = f"{type(e).__name__}: {e}"[:600]
                for log in WORK.glob("node*.log"):
                    print(f"--- {log.name}\n{log.read_text(errors='replace')[-1500:]}", flush=True)
            try:
                if s:
                    s.close()
            except Exception as e:
                got.setdefault("failed", str(e)[:600])
            got["secs"] = time.monotonic() - began
            (out / f"{side}-{turn}.json").write_text(json.dumps(got))
            print(f"  {side}, round {turn}: {got['secs']:.0f} s, {got.get('failed', 'ended')}", flush=True)
    if QUICK:
        bad = [f.name for f in out.glob("*.json") if "failed" in json.loads(f.read_text())]
        sys.exit(f"the trial failed: {bad}" if bad else 0)


if __name__ == "__main__":
    main()
