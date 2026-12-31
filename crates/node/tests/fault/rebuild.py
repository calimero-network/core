"""A whole cluster lost and founded again from nothing but what its nodes uploaded.

Three `merod run --dev` processes, each with the real upload program beside it (`bucket.py`), take writes while the
lead of an app moves, once planned (SIGTERM) and once by a crash (SIGKILL) as a pack is written. Then every process
stops and every data and backup directory is deleted. A new cluster is founded from the uploaded tars alone, and
every app is built and restored to a minute before the lead moved, to one between the two moves, and to the newest.
Whatever was acknowledged by then must be there, and nothing asked for later: rows, files (also those detached
since, whose bytes no node has), accounts, passkeys, API keys, memberships.

The same bucket with something missing (one pack, all of one node's uploads) must never pass for whole: a build
is refused, or its state holds all that was acknowledged up to the time it says it is of.

    cargo build --release -p merod -p meroctl
    target/release/meroctl app build apps/fixture-kv --out target/app-components/kv.wasm
    python3 -I crates/node/tests/fault/rebuild.py

It takes about 25 minutes, nearly all of it waiting for backups: merod writes them and the program uploads them once
a minute, and an app that went quiet is in a pack every ten. Ports 7691-7693 (+ WORKFLOW_PORT_OFFSET). A failed run keeps its work directory.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import shutil
import signal
import sys
import threading
import time
import traceback
import uuid
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rv2  # noqa: E402
import upgrade_deep as deep  # noqa: E402
import upgrade_path as up  # noqa: E402
from bucket import Uploads, unpack  # noqa: E402
from rollout import Fleet, system_ready, wait  # noqa: E402

BASE_PORT = 7690
RELEASE = up.TO_RELEASE
PACKED_S = 240  # a minute's pack is written within the next minute and uploaded within the one after
UPLOADED_S = 1200  # the first full copies, and what is left at the end, when quiet apps are packed every ten minutes
DAYS = 60  # that go by before the cluster is lost: more than the bucket keeps what nobody renews
WRITE_EVERY_S = 1.5  # `entries` lists 1,000 rows, which a run stays below
FILE_EVERY = 25  # rows
REFUSALS = {"BACKUP_GAP", "MINUTE_NOT_BACKED_UP", "BACKUP_NOT_FOUND", "NOT_PROVEN", "APP_BETWEEN_GROUPS"}
T0 = time.time()
failures: list[str] = []


def say(s):
    print(f"[{time.time() - T0:5.0f}s] {s}", flush=True)


def check(ok, what):
    say(("ok    " if ok else "FAIL  ") + what)
    if not ok:
        failures.append(what)


def minute_now():
    return int(time.time()) // 60


def clock(minute):
    return time.strftime("%H:%M", time.gmtime(minute * 60))


class Nodes(Fleet):
    restore_from: Path | None = None
    uploads: Uploads | None = None

    def start_node(self, i, wait=True):
        if self.uploads:
            self.upload_state = self.uploads.state(i)
        super().start_node(i, wait)

    def args(self, i):
        a = super().args(i)
        return [*a, "--restore-from", str(self.restore_from)] if self.restore_from and i == 1 else a

    def stop_orderly(self, i):
        """SIGTERM: the node hands its leads on and ends."""
        self.procs[i].send_signal(signal.SIGTERM)
        self.procs[i].wait(timeout=90)
        self.procs[i] = None


class App:
    """One app, and every write to it: what was asked for when, and when it was acknowledged."""

    def __init__(self, person, app, name, admin=None, every_s=WRITE_EVERY_S):
        self.admin = (admin or person).name  # who may take the whole app out
        self.person, self.id, self.name, self.every_s = person, app, name, every_s
        self.rows: dict[str, list] = {}  # key: [(value, asked, acknowledged or None)], in order
        self.files: dict[str, dict] = {}  # id: sha256, asked, acked, and `gone`: when its removal was asked for and done
        self.unanswered, self.n, self.last = 0, 0, 0.0
        self._end = threading.Event()
        self._thread = threading.Thread(target=self._write, daemon=True)

    def set(self, key, value):
        asked = time.time()
        try:
            self.person.call(self.id, "set", {"key": key, "value": value}, timeout=15)
        except Exception as e:  # noqa: BLE001 -- a node that stops: the write may still have been made
            self.unanswered += 1
            self.rows.setdefault(key, []).append((value, asked, None))
            say(f"  {self.name}: a write got no answer: {type(e).__name__}: {str(e)[:120]}")
            return
        self.last = time.time()
        self.rows.setdefault(key, []).append((value, asked, self.last))

    def put(self, size):
        data, asked = os.urandom(size), time.time()
        file = self.person.a.put_file(self.id, data)
        self.files[file["id"]] = {"sha256": file["sha256"], "asked": asked, "acked": time.time(), "gone": None}
        return file["id"]

    def detach(self, file):
        asked = time.time()
        self.person.call(self.id, "detach", {"name": file})
        self.files[file]["gone"] = (asked, time.time())

    def step(self):
        """A new row, now and then one written over, now and then a file."""
        self.n += 1
        value = hashlib.sha256(f"{self.name}{self.n}".encode()).hexdigest()
        settled = [k for k, w in self.rows.items() if w[-1][2]]
        again = self.n % 4 == 0 and settled
        self.set(settled[self.n * 7 % len(settled)] if again else f"{self.name}{self.n:05}", value)
        if self.n % FILE_EVERY == 0:
            try:
                self.put(100_000 + self.n)
            except Exception as e:  # noqa: BLE001 -- as above
                say(f"  {self.name}: a file got no answer: {type(e).__name__}")

    def _write(self):
        while not self._end.wait(self.every_s):
            self.step()

    def start(self):
        self._thread.start()

    def end(self):
        self._end.set()
        self._thread.join()

    def exported(self, admin):
        """The checksum of each of the app's files, taken out in one export: single ones are few a minute."""
        out = admin.home / f"export-{uuid.uuid4().hex}"
        admin.a.cli("app", "export", self.id, "--out", str(out), "--dev-passkey", str(admin.a.passkey), "--allow-incomplete", node=1)
        sums = {f.name: hashlib.sha256(f.read_bytes()).hexdigest() for f in (out / "refs").glob("*")}
        shutil.rmtree(out)
        return sums

    def wrong_at(self, people, as_of, until):
        """What the app now holds otherwise than it did at some time from `as_of` to `until`."""
        got, wrong = people[self.person.name].result(self.id, "entries"), []
        for key, writes in self.rows.items():
            due = [i for i, (_, _, acked) in enumerate(writes) if acked and acked <= as_of]
            may = [v for v, asked, _ in writes[due[-1] if due else 0:] if asked <= until]
            if got.get(key) not in (may if due else [None, *may]):
                wrong.append(f"row {key}")
        wrong += [f"unknown row {key}" for key in got.keys() - self.rows.keys()]
        files = self.exported(people[self.admin])
        for file, f in self.files.items():
            due = f["acked"] <= as_of and not (f["gone"] and f["gone"][0] <= until)
            if files.get(file) != f["sha256"] and (due or file in files):
                wrong.append(f"file {file[:8]}")
        return wrong


# ------------------------------------------------------------------ the cluster that is lost


def fleet(workdir, args, base_port=BASE_PORT):
    workdir.mkdir(parents=True)
    return Nodes(workdir, base_port=base_port + int(os.environ.get("WORKFLOW_PORT_OFFSET", "0")), cluster="rebuild",
                 binary=args.merod, meroctl=args.meroctl, release=RELEASE)


def world(nodes):
    return up.World(nodes, None, {}, say)


def standing(person, org):
    """An organization as `person` reads it: its members' roles, name and metadata."""
    read = person.get(f"orgs/{org}")
    return {"roles": deep.roles(person, org), "name": read.get("name"), "metadata": read.get("metadata")}


def packs(names, node=None):
    """The minutes of the packs among `names`, of those `node` wrote."""
    parts = [n.removeprefix("pieces/").split(".") for n in names if n.startswith("pieces/")]
    return {int(p[0]) for p in parts if node in (None, int(p[1]))}


def a_whole_minute(nodes, uploads, app):
    """A minute that began after now and whose pack, and the next one, the app's leader has in the bucket."""
    minute = minute_now() + 1
    wait(f"the packs after {clock(minute)} are uploaded",
         lambda: max(packs(uploads.bucket.names(), nodes.app_leader(app.id)), default=0) > minute, PACKED_S, 2)
    return minute


def new_leader(nodes, app, old):
    return wait(f"{app.name} has another leader than node {old}",
                lambda: (n := nodes.app_leader(app.id)) and n != old and n, 60)


def crash_at_a_pack(nodes, app):
    """SIGKILL to the app's leader the moment a pack appears in its directory, before that is uploaded."""
    leader = nodes.app_leader(app.id)
    pieces = nodes.backup_dir(leader) / "pieces"
    had = set(os.listdir(pieces))
    wait(f"node {leader} writes a pack", lambda: set(os.listdir(pieces)) - had, 90, 0.01)
    nodes.kill(leader)
    return leader


def live(workdir, args):
    """Writes, moves of the lead and uploads; answers what is known of them once every node's directory is gone."""
    nodes = fleet(workdir / "lost", args)
    uploads = nodes.uploads = Uploads(nodes, workdir / "uploads", args.cache)
    apps = []
    try:
        nodes.start()
        uploads.start()
        w = world(nodes)
        ann, bob, cat, dan, eve = people = deep.people(w, "ann", "bob", "cat", "dan", "eve")
        org = deep.new_org(ann, "team")
        deep.join(ann, org, bob, eve)
        ann.raw("post", f"orgs/{org}/metadata", {"metadata": {"logo": "team.svg"}})
        wasm = args.kv_wasm
        notes, team, quiet = apps = [App(ann, ann.deploy(wasm, "notes"), "notes"),
                                     App(bob, ann.deploy(wasm, "team", org=org), "team", admin=ann),
                                     App(cat, cat.deploy(wasm, "quiet"), "quiet")]
        for app in apps:
            app.step()
            app.put(3_000_000)
        early = notes.put(1_000_000)
        notes.start()
        team.start()
        wait("a full copy of every app is uploaded", lambda: all(
            any(n.startswith(f"{a.id}/") and n.endswith(".snap") for n in uploads.bucket.names()) for a in apps), UPLOADED_S, 5)
        minutes = [a_whole_minute(nodes, uploads, notes)]
        say(f"{clock(minutes[0])} is whole; now a file is detached and the lead of notes moves as planned")
        notes.detach(early)
        old = nodes.app_leader(notes.id)
        nodes.stop_orderly(old)
        new_leader(nodes, notes, old)
        nodes.start_node(old)
        deep.join(ann, org, dan)
        minutes.append(a_whole_minute(nodes, uploads, notes))
        say(f"{clock(minutes[1])} is whole; now the leader of team crashes at a pack")
        old = crash_at_a_pack(nodes, team)
        new_leader(nodes, team, old)
        nodes.start_node(old)
        ann.raw("delete", f"orgs/{org}/members/{eve.id}")
        # Its packs of several minutes: one between two others is the one that will be missing.
        a_whole_minute(nodes, uploads, team)
        lost = a_whole_minute(nodes, uploads, team)
        writer = nodes.app_leader(team.id)
        a_whole_minute(nodes, uploads, team)
        for app in (notes, team):
            app.end()
        ended = minute_now()
        wait("the packs of the last writes are uploaded",
             lambda: all(max(packs(uploads.bucket.names(), nodes.app_leader(a.id)), default=0) > ended for a in (notes, team))
             and not uploads.waiting(), UPLOADED_S, 5)
        last = minute_now()
        for app in apps:
            say(f"{app.name}: {len(app.rows)} rows, {len(app.files)} files, {app.unanswered} writes without an answer")
        kept = {"org": org, "standing": standing(ann, org), "eve": eve.id,
                "people": {p.name: (p.id, p.key, p.a.index) for p in people}}
        check(kept["standing"]["metadata"] == {"logo": "team.svg"} and eve.id not in kept["standing"]["roles"],
              "the organization is as it was set up")
        check(not uploads.bucket.refused, "every upload arrived whole")
    finally:
        for app in apps:
            app._end.set()
        uploads.stop()
        nodes.stop()
    had = uploads.bucket.names()
    uploads.later(DAYS)
    # Of the control groups the nodes delete all but the newest state, and what no node has any more expires.
    expired = {n for n in had - uploads.bucket.names() if not n.startswith(("system/", "session-", "tenant-"))}
    errors = uploads.bucket.errors
    check(not expired and not errors, f"{DAYS} days later the bucket has every pack and all of every app: "
          f"{len(expired)} of {len(had)} files gone, errors: {errors or 'none'}")
    for i in nodes.ids:
        shutil.rmtree(nodes.dir(i))
    shutil.rmtree(workdir / "lost/backups")
    say("every node and every directory of the cluster is gone")
    return {**kept, "apps": apps, "bucket": uploads.bucket, "minutes": minutes, "last": last,
            "pack": (lost, writer), "accounts": workdir / "lost/accounts"}


# ------------------------------------------------------------------ the cluster founded from the uploads


def build(nodes, app, minute, tries=15):
    """The app's state of `minute`, or of the nearest minute before it that a refusal names: the answer, or the code."""
    code = None
    for _ in range(tries):
        try:
            return rv2.http("POST", nodes.url(1) + f"ops/apps/{app.id}/build", {"minute": minute},
                            {"authorization": f"Bearer {nodes.ops_token}"}, timeout=300), None
        except rv2.HttpError as e:
            code = e.body.get("error") if isinstance(e.body, dict) else str(e.body)
            near = ((e.body.get("details") or {}).get("nearest") or {}) if isinstance(e.body, dict) else {}
            say(f"  {app.name} of {clock(minute)}: {code}, nearest {near}")
            if code != "MINUTE_NOT_BACKED_UP" or near.get("before") is None or near["before"] >= minute:
                return None, code
            minute = near["before"]
    return None, code


def founded(run, workdir, args, bucket_dir):
    """A new cluster on empty directories, its founder given `bucket_dir`; None where it is not founded."""
    nodes = fleet(workdir, args)
    nodes.restore_from = bucket_dir
    try:
        for i in nodes.ids:
            nodes.start_node(i, wait=False)
        wait("the new cluster has three voters", lambda: system_ready(nodes, 3), 120, 1)
    except BaseException:
        nodes.stop()
        raise
    w = world(nodes)
    people = {}
    for name, (account, key, index) in run["people"].items():
        a = up.Account(nodes, name, index)
        a.home.mkdir(parents=True)
        shutil.copy(run["accounts"] / name / "dev-passkey.json", a.passkey)
        a.id, a.key = account, key
        people[name] = p = deep.Person(w, a)
        p.sign_in(1)
        a.session_url = nodes.url(1)
    return nodes, people


def restored(nodes, people, app, minute, label, whole=False):
    """Builds and restores `app` as of `minute` and compares it with what was written by then."""
    built, code = build(nodes, app, minute)
    if built is None:
        check(False, f"{label}: {app.name} of {clock(minute)} is refused: {code}")
        return
    as_of, until = built["asOf"], (minute + 1) * 60
    nodes.operate("restore", app.id, "--built", built["name"], node=1)
    person = people[app.person.name]
    wait(f"{app.name} answers", lambda: person.result(app.id, "entries") is not None, 90)
    wrong = app.wrong_at(people, time.time() if whole else as_of, until)
    check(not wrong, f"{label}: {app.name} of {clock(minute)}, as of {until - as_of} s before its end, is as it was: "
          f"{len(wrong)} wrong {wrong[:5]}")
    check(built["proven"] and not built["missingSegments"], f"{label}: {app.name} is proven, with the bytes of its files")
    if app.name != "quiet":
        check(until - as_of <= 120, f"{label}: {app.name} lacks at most two minutes")


def rebuild(run, workdir, args):
    """Everything comes back from the whole bucket."""
    nodes, people = founded(run, workdir / "found", args, unpack(run["bucket"], workdir / "whole"))
    try:
        for name, p in people.items():
            check(p.a.cli("whoami", node=1)["accountId"] == p.id, f"{name} signs in with the passkey they had")
        ann, bob, eve = people["ann"], people["bob"], people["eve"]
        got = wait("the organization answers", lambda: standing(ann, run["org"]), 60)
        check(got == run["standing"], f"the organization is as it was: {got}")
        for app in run["apps"]:
            for minute in (run["minutes"] if app.name != "quiet" else []):
                restored(nodes, people, app, minute, "rebuilt")
            restored(nodes, people, app, run["last"], "rebuilt to the newest", whole=True)
            app.person = people[app.person.name]
            app.set("after", "written")
            app.put(1000)
            check(not app.wrong_at(people, time.time(), time.time()), f"{app.name} takes rows and files again")
        team = run["apps"][1]
        try:
            eve.result(team.id, "entries")
            check(False, "a member removed before the loss stays out")
        except rv2.HttpError as e:
            check(e.status in (403, 404), f"a member removed before the loss stays out: {e.status}")
        check(bob.result(team.id, "get", {"key": "after"}) == "written", "bob reads with the API key he had")
    finally:
        nodes.stop()


def never_passes_for_whole(run, nodes, people, app, minute, label):
    """A state built with files missing holds all up to the time it names. Answers why it lacks something, if it does."""
    built, code = build(nodes, app, minute, tries=1)
    if built is None:
        check(code in REFUSALS, f"{label}: {app.name} of {clock(minute)} is refused with a reason: {code}")
        return code
    nodes.operate("restore", app.id, "--built", built["name"], *([] if built["proven"] else ["--unproven"]), node=1)
    person = people[app.person.name]
    wait(f"{app.name} answers", lambda: person.result(app.id, "entries") is not None, 90)
    wrong = [x for x in app.wrong_at(people, built["asOf"], (minute + 1) * 60)
             if not (built["missingSegments"] and x.startswith("file"))]
    check(not wrong, f"{label}: {app.name} of {clock(minute)} holds all it says it does: {wrong[:5]}")
    return "holeAfter" if built["holeAfter"] and built["asOf"] < minute * 60 else None


def without_a_pack(run, workdir, args):
    """One pack of the last leader of team is not in the bucket."""
    source = unpack(run["bucket"], workdir / "without-pack")
    minute, writer = run["pack"]
    gone = list((source / "pieces").glob(f"{minute}.{writer}.*"))
    check(len(gone) > 0, f"node {writer} wrote a pack of {clock(minute)}")
    for pack in gone:
        pack.unlink()
    nodes, people = founded(run, workdir / "found-without-pack", args, source)
    try:
        team = run["apps"][1]
        _, code = build(nodes, team, run["last"])
        check(code == "BACKUP_GAP", f"a missing pack: the newest state of team is refused as a gap: {code}")
        code = never_passes_for_whole(run, nodes, people, team, minute, "a missing pack")
        check(code is not None, f"a missing pack: the minute it was of is refused, or told to end before it: {code}")
        restored(nodes, people, team, run["minutes"][1], "a missing pack, a minute before it")
    finally:
        nodes.stop()


def without_a_node(run, workdir, args, node):
    """Nothing node `node` uploaded is there. Answers how many builds were refused."""
    label = f"without node {node}"
    source = unpack(run["bucket"], workdir / f"without-{node}", without_node=node)
    try:
        nodes, people = founded(run, workdir / f"found-without-{node}", args, source)
    except Exception:  # noqa: BLE001 -- it may lack what a founding needs, and then says so
        log = (workdir / f"found-without-{node}/node1.log").read_text(errors="replace")
        check("not founded yet" in log, f"{label}: the founder says why it founds nothing")
        return 1
    try:
        minutes = {*run["minutes"], run["pack"][0], run["last"]}
        return sum(never_passes_for_whole(run, nodes, people, app, m, label) is not None
                   for app in run["apps"] for m in sorted(minutes))
    finally:
        nodes.stop()


def main():
    ap = argparse.ArgumentParser(description="A cluster lost whole, founded again from its uploads")
    ap.add_argument("--merod", default=rv2.MEROD)
    ap.add_argument("--meroctl", default=rv2.CLI)
    ap.add_argument("--kv-wasm", default=str(up.TARGET / "app-components/kv.wasm"))
    ap.add_argument("--workdir", type=Path, default=up.TARGET / "rebuild")
    ap.add_argument("--cache", type=Path, default=up.TARGET / "backup-uploader")
    args = ap.parse_args()
    args.workdir, args.cache = args.workdir.resolve(), args.cache.resolve()
    shutil.rmtree(args.workdir, ignore_errors=True)
    try:
        run = live(args.workdir, args)
        # Before the whole rebuild, which writes to the apps it brings back.
        without_a_pack(run, args.workdir, args)
        refused = sum(without_a_node(run, args.workdir, args, node) for node in (1, 2, 3))
        check(refused > 0, f"without a node's uploads something is refused: {refused} times")
        rebuild(run, args.workdir, args)
    except Exception as e:  # noqa: BLE001 -- told with what was found before it
        traceback.print_exc()
        failures.append(f"{type(e).__name__}: {str(e)[:500]}")
    say(f"{len(failures)} failures" + "".join(f"\n  {f}" for f in failures))
    if not failures:
        shutil.rmtree(args.workdir)
    return bool(failures)


if __name__ == "__main__":
    sys.exit(main())
