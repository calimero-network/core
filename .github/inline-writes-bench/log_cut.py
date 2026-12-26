"""What cutting each app's log by its size costs and brings, one case a job:
log_cut.py CASE BASE_MEROD PR_MEROD MEROCTL KV_MPK RECORDS OUT_DIR [PAIRS]

Three merod processes a side (catch_up.py's), kept on disk from run to run. Each side is filled
once and warmed up with one unmeasured run; then PAIRS pairs, the order alternating.
log_cut_report.py holds the rule and judges.

rest        an app under 1 MiB and one of 100 MiB are overwritten, then left alone for 65 s (a
            backup pass is in it): each node's log and disk.
rest-large  the same for one app of 1 GiB.
away        both apps of `rest` take 50 writes a second each for 65 s: how far back the leader's
            log reaches, in seconds of that rate. Then a follower is away for 30 s.
load        an app of 100 MiB: 1 writer, then 16, 20 s each.
transfer    the same app and 16 writers while a follower on a slow link is sent a snapshot.
due         an app of 14 MiB: the leader's next snapshot is due, and done, while a follower on a
            slow link still receives the first. A run where it was not is made again.
disk        apps of 14 MiB, overwritten with records of about 0.6, 5 and 12 KB: what the leader
            writes to disk per byte of record, and the longest log each node kept of the app.
            No backups here or in `due`: they go by the clock.
"""

import ctypes
import json
import os
import re
import shutil
import statistics
import struct
import subprocess
import sys
import threading
import time
import urllib.request
from datetime import datetime
from pathlib import Path
from socket import SHUT_WR, create_connection, create_server

import catch_up
from catch_up import applied, disk, suite, unpacked, wait

MIB = 1 << 20
SLOW = 3  # the node behind the link
LINK_PORT = 7899
FILL = "wiki"
SMALL, MEDIUM, LARGE, SCALED = 0.2, 100, 1024, 14  # MiB of records
REST_S, LOAD_S, AWAY_S, ABSENT_S, AWAY_RATE = 65, 20, 65, 30, 50
# Each call leaves 0.4 KB in the state for a day: few enough a run that the small app stays under
# 1 MiB, and a SCALED one under 32 MiB, where a snapshot is due every 1,000 entries.
SMALL_WRITES, REST_WRITES = 60, 8_000
# Writes and their rate (0: full speed). A log is checked once a second: the large ones are paced so
# that a budget lasts longer than that, else fewer snapshots are made than the change can ask for.
DISK_WRITES = {"crm": (5_000, 0), "wiki": (3_000, 100), "agent": (1_800, 60)}
LAG_WRITES = {"medium": 10_500, "scaled": 2_200}  # past the entries each side keeps
PURGED = re.compile(r"^(\S+Z) .*?\bpurge log, last_purged: \S+, purge_upto: T\S*?[.-](\d+)$")


class Link:
    """What peers send SLOW goes through here, at `rate` bytes a second (None: as fast as it can)."""

    def __init__(self, to):
        self.to, self.rate, self.sent, self.lock = to, None, 0, threading.Lock()
        self.server = create_server(("127.0.0.1", LINK_PORT), backlog=128)
        threading.Thread(target=self.accept, daemon=True).start()

    def accept(self):
        while True:
            peer = self.server.accept()[0]
            try:
                node = create_connection(("127.0.0.1", self.to))
            except OSError:
                peer.close()
                continue
            for a, b, slow in ((peer, node, True), (node, peer, False)):
                threading.Thread(target=self.pump, args=(a, b, slow), daemon=True).start()

    def pump(self, a, b, slow):
        try:
            while data := a.recv(16384 if slow and self.rate else 262144):
                if slow:
                    with self.lock:
                        self.sent += len(data)
                        if self.rate:
                            time.sleep(len(data) / self.rate)
                b.sendall(data)
            b.shutdown(SHUT_WR)
        except OSError:
            a.close()
            b.close()


class Watch(threading.Thread):
    """Every snapshot file that comes or goes in one node's directory: (time, event, name, bytes)."""

    CLOSED, MOVED, CREATED, DELETED = 0x8, 0x80, 0x100, 0x200

    def __init__(self, path):
        super().__init__(daemon=True)
        self.path, self.seen = path, []
        libc = ctypes.CDLL(None, use_errno=True)
        self.fd = libc.inotify_init()
        mask = self.CLOSED | self.MOVED | self.CREATED | self.DELETED
        assert libc.inotify_add_watch(self.fd, str(path).encode(), mask) > 0, path
        self.start()

    def run(self):
        while True:
            buf, at = os.read(self.fd, 65536), 0
            while at < len(buf):
                _, event, _, size = struct.unpack_from("iIII", buf, at)
                name = buf[at + 16:at + 16 + size].rstrip(b"\0").decode()
                at += 16 + size
                try:
                    length = (self.path / name).stat().st_size
                except FileNotFoundError:
                    length = 0
                self.seen.append((time.time(), event, name, length))

    def files(self, start, event):
        return [s for s in list(self.seen) if s[2].startswith(start) and s[1] & event]


class Nodes(catch_up.Nodes):
    link, backups = None, True

    def args(self, i):
        a = super().args(i)
        if self.link:
            a = [x.replace(self.url(SLOW), f"http://127.0.0.1:{LINK_PORT}/") for x in a]
        if not self.backups:
            at = a.index("--backup-dir")
            del a[at:at + 2]
        return a


def spent(fleet):
    """Each node's CPU seconds and bytes written to disk since it started, its own log's left out."""
    out = {}
    for i, p in fleet.procs.items():
        if p is not None:
            stat = Path(f"/proc/{p.pid}/stat").read_text().rsplit(") ", 1)[1].split()
            io = re.search(r"^write_bytes: (\d+)", Path(f"/proc/{p.pid}/io").read_text(), re.MULTILINE)
            out[i] = ((int(stat[11]) + int(stat[12])) / os.sysconf("SC_CLK_TCK"),
                      int(io[1]) - (fleet.workdir / f"node{i}.log").stat().st_size)
    return out


def forget_peaks(fleet):
    for p in fleet.procs.values():
        if p is not None:
            Path(f"/proc/{p.pid}/clear_refs").write_text("5")


def peak_mib(fleet, i):
    return int(re.search(r"VmHWM:\s+(\d+)", Path(f"/proc/{fleet.procs[i].pid}/status").read_text())[1]) / 1024


def by_column(store):
    """Bytes of the table and blob files there now, by column, as RocksDB's own log names them."""
    out = {}
    for log in store.glob("LOG*"):
        for line in log.read_text(errors="replace").splitlines():
            m = re.search(r'EVENT_LOG_v1 (\{.*"event": "(table|blob)_file_creation".*\})', line)
            if m:
                e = json.loads(m[1])
                f = store / f"{e['file_number']:06}.{'sst' if m[2] == 'table' else 'blob'}"
                if f.exists():
                    out.setdefault(e["cf_name"], {})[f.name] = f.stat().st_size
    return {name: sum(files.values()) for name, files in out.items()}


class Side:
    def __init__(self, name, binary, tools, work, case):
        self.name, self.binary, self.records, self.run_no = name, binary, tools["records"], 0
        work.mkdir()
        self.fleet = Nodes(work, base_port=7870, cluster="log-cut", binary=binary, meroctl=tools["meroctl"], release="2.3.1000")
        if case in ("transfer", "due"):
            self.fleet.link = tools["link"]
        self.fleet.backups = case not in ("disk", "due")
        if case in ("away", "disk"):
            # openraft names every cut it makes; the span that says whose is made in `openraft::raft`.
            cuts = ("info,openraft=warn,openraft::raft=debug,openraft::raft_state=warn,openraft::raft::raft_inner=warn,"
                    "openraft::raft::api=warn,openraft::engine::handler::log_handler=info")
            self.fleet.node_env = {i: {"RUST_LOG": cuts, "NO_COLOR": "1"} for i in self.fleet.ids}
        self.fleet.start()
        self.owner = suite.Account(self.fleet, "olga", 0).sign_up()
        self.wasm, self.apps, self.groups = tools["wasm"], {}, {}

    def app(self, name, mib):
        """A new app of `mib` MiB of records."""
        self.apps[name] = app = self.owner.deploy(self.wasm, name)
        leader = wait("a leader", lambda: self.fleet.app_leader(app))
        self.groups[name] = self.fleet.app_status(leader, app)["group"]
        sample = subprocess.run([self.records, FILL, "0", "500"], capture_output=True, check=True).stdout
        keys = max(1, int(mib * MIB / (len(sample) / 500)))
        self.write(name, FILL, "r", keys, count=keys, writers=32)
        return keys

    def writing(self, name, kind, prefix, keys, *, count=10**9, secs=1200, writers=16, rate=0):
        """The writers, started; `ended` waits for them."""
        app = self.apps[name]
        leader = wait("a leader", lambda: self.fleet.app_leader(app), every=0.1)
        self.run_no += 1
        numbers = (keys, self.run_no * 10**7, count, secs, writers, rate)
        return subprocess.Popen([self.records, "write", self.fleet.url(leader), self.owner.key, app, kind, prefix, *map(str, numbers)],
                                stdout=subprocess.PIPE, text=True)

    def ended(self, writers):
        out = json.loads(writers.communicate()[0])
        assert writers.returncode == 0 and out["writes"], out
        return out

    def write(self, name, *args, **limits):
        """Write, and wait until every node that runs has it."""
        out = self.ended(self.writing(name, *args, **limits))
        self.caught_up(name, out["last"], self.fleet.running())
        return out

    def caught_up(self, name, last, nodes):
        wait(f"{nodes} have {name}", lambda: all(applied(self.fleet, i, self.apps[name]) >= last for i in nodes), 600, 0.05)

    def up(self, *names):
        self.fleet.start()
        for name in names:
            wait("it takes writes", lambda n=name: self.owner.call(self.apps[n], "set", {"key": "up", "value": "1"}, node=self.fleet.app_leader(self.apps[n])))

    def down(self):
        self.fleet.stop()

    def inspect(self, i):
        out = subprocess.run([self.binary, "inspect", "--data-dir", str(self.fleet.dir(i))], capture_output=True, text=True, check=True)
        return json.loads(out.stdout[out.stdout.index("{"):])["groups"]

    def roles(self, name):
        """`leader` and each follower, by node."""
        leader = self.fleet.app_leader(self.apps[name])
        followers = [i for i in self.fleet.ids if i != leader]
        return {"leader": leader, "follower 1": followers[0], "follower 2": followers[1]}

    def behind(self, name):
        """SLOW stops and misses what the leader's log keeps, and more, up to a new snapshot;
        returns its Watch."""
        self.fleet.kill(SLOW)
        self.write(name, FILL, "r", self.fills[name], count=LAG_WRITES[name])
        leader, group = self.fleet.app_leader(self.apps[name]), self.groups[name]
        # These large entries behind the file it is sent would fill the room under the cap.
        had = self.fleet.snapshot_index(leader, group)
        while self.fleet.snapshot_index(leader, group) <= had:
            self.write(name, "crm", "w", 1024, count=100)
        return Watch(self.fleet.dir(SLOW) / "snapshots")


def rest(side, *names):
    side.up(*names)
    forget_peaks(side.fleet)
    out = {}
    for name in names:
        side.write(name, FILL, "r", side.fills[name], count=SMALL_WRITES if name == "small" else REST_WRITES)
    roles = {n: side.roles(n) for n in names}
    out |= {f"{r}: peak memory MiB": peak_mib(side.fleet, i) for r, i in roles[names[-1]].items()}
    time.sleep(REST_S)
    side.down()
    for r, i in roles[names[-1]].items():
        store = side.fleet.dir(i) / "store"
        out |= {f"{r}: log column's files MiB": by_column(store).get("log", 0) / MIB,
                f"{r}: write-ahead log MiB": sum(p.stat().st_size for p in store.glob("*.log")) / MIB,
                f"{r}: whole data directory MiB": disk(side.fleet.dir(i)) / MIB}
    groups = {i: side.inspect(i) for i in side.fleet.ids}
    for n in names:
        for r, i in roles[n].items():
            g = groups[i][str(side.groups[n])]
            out |= {f"{n}, {r}: log MiB": g["logBytes"] / MIB, f"{n}, {r}: log entries": g["logEntries"]}
        out[f"{n}: state MiB"] = g["stateBytes"] / MIB
    return out


def purges(side, i, group):
    """When node `i` cut the group's log, and to where."""
    out = []
    for line in (side.fleet.workdir / f"node{i}.log").read_text(errors="replace").splitlines():
        m = PURGED.match(line)
        if m and re.search(rf"\bcluster=group-{group}\b", line):
            out.append((datetime.fromisoformat(m[1]).timestamp(), int(m[2])))
    return out


def away(side):
    names = ("small", "medium")
    side.up(*names)
    beat = {"rate": AWAY_RATE, "writers": 8}
    writers = {n: side.writing(n, "crm", "w", 700, secs=AWAY_S, **beat) for n in names}
    seen, start = {n: [] for n in names}, time.time()
    leaders = {n: side.fleet.app_leader(side.apps[n]) for n in names}
    while time.time() < start + AWAY_S:
        for n in names:
            seen[n].append((time.time(), applied(side.fleet, leaders[n], side.apps[n])))
        time.sleep(0.25)
    ended = {n: side.ended(w) for n, w in writers.items()}
    out = {}
    for n in names:
        cut = purges(side, leaders[n], side.groups[n])
        assert cut, f"{n}: node {leaders[n]} logged no cut"
        assert leaders[n] == side.fleet.app_leader(side.apps[n]), "the leader changed"
        rate = ended[n]["writesPerSecond"]
        reach = [(at - max([to for t, to in cut if t <= when], default=0)) / rate for when, at in seen[n] if at]
        out |= {f"{n}: log reaches back s, at the least": min(reach), f"{n}: log reaches back s, median": statistics.median(reach),
                f"{n}: writes a second": rate}
    follower = next(i for i in side.fleet.ids if i not in leaders.values())
    watch = Watch(side.fleet.dir(follower) / "snapshots")
    side.fleet.kill(follower)
    writers = {n: side.writing(n, "crm", "w", 700, secs=ABSENT_S, **beat) for n in names}
    ended = {n: side.ended(w) for n, w in writers.items()}
    side.fleet.start_node(follower)
    for n in names:
        side.caught_up(n, ended[n]["last"], [follower])
        out[f"{n}: snapshots after {ABSENT_S} s away"] = len(watch.files(f"g{side.groups[n]}-recv-", Watch.CREATED))
    side.down()
    return out


def loaded(side, name, writers, label):
    """`writers` for LOAD_S on the app: their speed and what each node spent."""
    roles, before = side.roles(name), spent(side.fleet)
    got = side.ended(side.writing(name, "crm", "w", 1024, secs=LOAD_S, writers=writers))
    cpu = {i: 1000 * (c - before[i][0]) / got["writes"] for i, (c, _) in spent(side.fleet).items()}
    return got, {f"{label}: writes/s": got["writesPerSecond"], f"{label}: p50 ms": got["p50Ms"], f"{label}: p99 ms": got["p99Ms"],
                 f"{label}: CPU ms a write, all nodes": sum(cpu.values()),
                 **{f"{label}: CPU ms a write, {r}": cpu[i] for r, i in roles.items()}, "errors": got["errors"]}


def load(side):
    side.up("medium")
    side.write("medium", "crm", "w", 1024, secs=3)
    out, errors = {}, 0
    for writers in (1, 16):
        label = f"{writers} writer{'s' * (writers > 1)}"
        forget_peaks(side.fleet)
        figures = loaded(side, "medium", writers, label)[1]
        errors += figures.pop("errors")
        out |= figures | {f"{label}: peak memory MiB, {r}": peak_mib(side.fleet, i) for r, i in side.roles("medium").items()}
    side.down()
    return out | {"errors": errors}


def newest_file(side, name):
    leader = side.fleet.app_leader(side.apps[name])
    files = [p for p in (side.fleet.dir(leader) / "snapshots").glob(f"g{side.groups[name]}-*") if "-recv-" not in p.name]
    return max((p.stat().st_size for p in files), default=0)


def slowed(side, name, watch, seconds):
    """SLOW starts behind a link that takes `seconds` for the snapshot; returns as its first file begins."""
    side.link.rate = max(newest_file(side, name), 200_000) / seconds
    side.link.sent, side.broken = 0, holds_broken(side, name)
    side.fleet.start_node(SLOW, wait=False)
    received = f"g{side.groups[name]}-recv-"
    wait("the follower is sent a snapshot", lambda: watch.files(received, Watch.CREATED), 120, 0.02)
    return received


def holds_broken(side, name):
    """Cuts the leader made past what a follower still needed; the base has no such count."""
    port = catch_up.METRICS_PORT + side.fleet.app_leader(side.apps[name])
    with urllib.request.urlopen(f"http://127.0.0.1:{port}/metrics", timeout=10) as r:
        m = re.search(rf'^calimero_group_log_holds_broken_total\{{group="{side.groups[name]}"\}} (\d+)', r.read().decode(), re.MULTILINE)
    return int(m[1]) if m else 0


def transfer(side):
    side.link.rate = None
    side.up("medium")
    watch = side.behind("medium")
    received = slowed(side, "medium", watch, LOAD_S * 1.6)
    forget_peaks(side.fleet)
    got, out = loaded(side, "medium", 16, "16 writers")
    going = len(watch.files(received, Watch.CREATED)) > len(watch.files(received, Watch.DELETED))
    assert going, "the transfer ended before the writers did"
    # A file received is no cost of a write, so no limit holds for it.
    out["slow follower: CPU ms, receiving"] = out.pop("16 writers: CPU ms a write, follower 2") * got["writes"]
    side.link.rate, began = None, time.time()
    side.caught_up("medium", got["last"], [SLOW])
    out |= {f"peak memory MiB, {r}": peak_mib(side.fleet, i) for r, i in side.roles("medium").items()}
    out |= {"snapshots the follower was sent": len(watch.files(received, Watch.CREATED)), "MiB over the link": side.link.sent / MIB,
            "holds broken": holds_broken(side, "medium") - side.broken, "s to catch up once the link is fast": time.time() - began}
    side.down()
    return out


def due(side):
    for _ in range(4):
        side.link.rate = None
        side.up("scaled")
        watch = side.behind("scaled")
        received, began = slowed(side, "scaled", watch, 20), time.time()
        leader, group = side.fleet.app_leader(side.apps["scaled"]), side.groups["scaled"]
        first = side.fleet.snapshot_index(leader, group)
        # The cadence of a state this size is 1,000 entries.
        writers, moved = side.writing("scaled", "crm", "w", 1024, count=2250, writers=8, rate=150), None
        while not watch.files(received, Watch.DELETED):
            # Past the 100 entries the base keeps behind it.
            if moved is None and side.fleet.snapshot_index(leader, group) > first + 100:
                moved = time.time() - began
            time.sleep(0.05)
        installed = time.time() - began
        side.link.rate = None
        got = side.ended(writers)
        side.caught_up("scaled", got["last"], [SLOW])
        out = {"snapshots the follower was sent": len(watch.files(received, Watch.CREATED)), "MiB over the link": side.link.sent / MIB,
               "holds broken": holds_broken(side, "scaled") - side.broken, "s to catch up": time.time() - began, "s until the leader's next snapshot": moved, "s until the first was installed": installed,
               "errors": got["errors"]}
        side.down()
        if moved is not None:
            return out
        print("made again: no snapshot was due in time", flush=True)
    raise SystemExit("the leader's next snapshot never came in time")


def disk_writes(side):
    side.up(*DISK_WRITES)
    out, wrote = {}, {}
    for kind, (writes, rate) in DISK_WRITES.items():
        leader = side.fleet.app_leader(side.apps[kind])
        watch, before = Watch(side.fleet.dir(leader) / "snapshots"), spent(side.fleet)
        writers, seen, over = side.writing(kind, kind, "w", 1000, count=writes, rate=rate), [], 0
        while time.time() < over or not over:  # and 4 s more, for a snapshot under way
            if not over and writers.poll() is not None:
                over = time.time() + 4
            seen.append((time.time(), applied(side.fleet, leader, side.apps[kind])))
            time.sleep(0.1)
        got = side.ended(writers)
        side.caught_up(kind, got["last"], side.fleet.running())
        assert leader == side.fleet.app_leader(side.apps[kind]), "the leader changed"
        now = spent(side.fleet)
        files = {name: size for _, _, name, size in watch.files(f"g{side.groups[kind]}-", Watch.CLOSED | Watch.MOVED) if size}
        name = f"{kind} records"
        out |= {f"{name}: KB each": got["bytes"] / got["writes"] / 1000,
                f"{name}: leader's disk bytes a byte written": (now[leader][1] - before[leader][1]) / got["bytes"],
                f"{name}: of them in snapshot files": sum(files.values()) / got["bytes"], f"{name}: snapshot files": len(files),
                f"{name}: CPU ms a write, leader": 1000 * (now[leader][0] - before[leader][0]) / got["writes"]}
        wrote[kind] = leader, got["writes"], sum(files.values()), seen
    side.down()
    for kind, (leader, writes, files, seen) in wrote.items():
        # The newest entries are this run's: their average is what a write puts in the log.
        g = side.inspect(leader)[str(side.groups[kind])]
        entry = g["logBytes"] / g["logEntries"]
        out |= {f"{kind} records: KB a log entry": entry / 1000,
                f"{kind} records: snapshot file bytes a log byte": files / (entry * writes)}
        for i in side.fleet.ids:
            cuts = purges(side, i, side.groups[kind])
            assert cuts, f"node {i} logged no cut of {kind}"
            most = max(at - max([to for t, to in cuts if t <= when], default=0) for when, at in seen if at) * entry / MIB
            role = "leader" if i == leader else "follower"
            longest = f"{kind} records: longest log MiB, {role}"
            out[longest] = max(most, out.get(longest, 0))
    return out


def prepare(side, case):
    names = {"rest": {"small": SMALL, "medium": MEDIUM}, "away": {"small": SMALL, "medium": MEDIUM}, "rest-large": {"large": LARGE},
             "load": {"medium": MEDIUM}, "transfer": {"medium": MEDIUM}, "due": {"scaled": SCALED}, "disk": dict.fromkeys(DISK_WRITES, SCALED)}[case]
    side.fills = {n: side.app(n, mib) for n, mib in names.items()}
    # A full log to begin with.
    if case == "rest":
        side.write("small", FILL, "r", side.fills["small"], count=900)
    if case == "away":
        for name, mib in (("small", 4), ("medium", MEDIUM / 5)):
            side.write(name, "crm", "w", 700, count=int(1.3 * mib * MIB / 1000))
    side.down()


CASES = {"rest": lambda s: rest(s, "small", "medium"), "rest-large": lambda s: rest(s, "large"),
         "away": away, "load": load, "transfer": transfer, "due": due, "disk": disk_writes}


def steal(since=None):
    """The CPU time the machine lost to others, in percent since `since`."""
    now = [int(n) for n in Path("/proc/stat").read_text().splitlines()[0].split()[1:9]]
    return now if since is None else 100 * (now[7] - since[7]) / max(1, sum(now) - sum(since))


def main():
    case, base, pr, meroctl, mpk, records, out = sys.argv[1:8]
    pairs = int(sys.argv[8]) if len(sys.argv) > 8 else 5
    out = Path(out).resolve()
    out.mkdir(parents=True)
    tools = {"meroctl": meroctl, "records": records, "wasm": unpacked(mpk, out), "link": Link(7870 + SLOW)}
    sides = {}
    for name, binary in (("base", base), ("pr", pr)):
        began = time.time()
        sides[name] = side = Side(name, binary, tools, out / name, case)
        side.link = tools["link"]
        prepare(side, case)
        CASES[case](side)
        print(f"{name}: filled and warmed up in {time.time() - began:.0f} s", flush=True)
    runs = []
    for pair in range(1, pairs + 1):
        for name in ("base", "pr") if pair % 2 else ("pr", "base"):
            began, idle = time.time(), steal()
            figures = CASES[case](sides[name])
            runs.append({"pair": pair, "side": name, "seconds": round(time.time() - began), "steal": steal(idle), "figures": figures})
            print(json.dumps(runs[-1]), flush=True)
            (out / "runs.json").write_text(json.dumps({"case": case, "runs": runs}, indent=1))
    for name in sides:
        shutil.rmtree(out / name)


if __name__ == "__main__":
    main()
