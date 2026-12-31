"""The upgrade path: a cluster on a released merod rolled forward to this tree's, as production does.

Every other test runs one build on fresh state. This one starts a 3-node cluster
(`--nodes`; CI also runs 5, where organizations are held by some nodes only and
requests go first to a node without a copy, `upgrade_relay.py`) (and a job node) on the merod of a published release (`--from-dir`, which
`scripts/fetch-release.sh` fills from the release's own assets), writes data
through the public API with that release's meroctl, rolls the cluster onto this
tree's merod exactly as mdma rolls a Calimero Cloud cluster (rollout.py:
approve the release, add 3 nodes, move every app, remove the old nodes), then
reads everything back, writes new data, restarts a new node from its data
directory and reads everything again.

    python3 -I crates/node/tests/fault/upgrade_path.py --from-dir target/upgrade-from \\
        --to-merod target/release/merod --to-meroctl target/release/meroctl \\
        --kv-next dist/upgrade-path/kv-next.mpk

**Cases.** What is written and checked lives in cases (`upgrade_cases/NN_*.py`,
loaded in file-name order), each a `Case` with four steps the runner calls:

| Step | When | Cluster | meroctl |
| --- | --- | --- | --- |
| `seed(w)` | before the rollout | every node on the old release | the old release's |
| `mixed(w)` | once the first app has moved | old and new nodes, apps on both | the old release's |
| `verify(w)` | after the rollout, and again after a new node restarts from disk | new nodes only | this tree's |
| `extend(w)` | between the two `verify`s | new nodes only | this tree's |

A case runs in the runs its `governance` names: `open` (the required CI job, a
cluster deployed as Calimero Cloud deploys one) and `granted` (`--governance
granted`, nightly: owners hold release approvals and grant deployers, and
deployments are switched to granted before anything else is seeded). The
granted-only cases live in `upgrade_cases/granted/`.

`mixed` defaults to `verify`, so `verify` reads only (it runs up to three
times); what `extend` writes, `verify` checks from then on (keep the
expectation on the case). A case reaches the cluster through `w` (`World`):
accounts (`w.account(name)`, signed up on first use), the fleet (`w.fleet`), the
package registry (`w.registry`), the fixtures (`w.fixtures`), values other cases
left (`w.shared`) and `w.check(cond, what)`. A failing `seed` stops the run (the
rest would test nothing); a failing `mixed`, `verify` or `extend` is reported
and the next case runs, so one run lists every breakage.

**Concurrency.** Within a phase the cases run at once, up to `--jobs` (default 8,
`UPGRADE_JOBS`; `--jobs 1` runs them one by one with live output). The phases stay in
order: the roll is one event. A case must be independent of the others, so:

- an account name (`w.account(name)`, `person(w, name)`) belongs to one case; two cases
  that claim one name fail the run, naming both (cases in one `group` share names and
  run one after another in file order);
- a case that changes what every other case sees (a quota, a pool, a stopped node) is
  `exclusive`: it runs alone after the rest of its phase.

Each group's log is printed whole when it ends, so output never interleaves.
"""

from __future__ import annotations

import argparse
import base64
import hashlib
import importlib.util
import json
import os
import shutil
import sys
import threading
import time
import traceback
import urllib.error
import urllib.request
import uuid
from collections import Counter
from concurrent.futures import ThreadPoolExecutor, as_completed
from pathlib import Path
from typing import NamedTuple

sys.path.insert(0, str(Path(__file__).resolve().parent))
# Cases import `upgrade_path` for `Case` and `case`: the running script is that module.
sys.modules.setdefault("upgrade_path", sys.modules[__name__])
import rollout  # noqa: E402
import rv2  # noqa: E402
import suite  # noqa: E402
import upgrade_relay  # noqa: E402
from rollout import Fleet, wait  # noqa: E402
from rv2 import ROOT, HttpError, PackageRegistry  # noqa: E402
from users import Users  # noqa: E402

HERE = Path(__file__).resolve().parent
TARGET = Path(os.environ.get("CARGO_TARGET_DIR") or ROOT / "target")
BASE_PORT = 7670  # replicas 1-2n, job nodes max(9, 2n+1) and the next (+ WORKFLOW_PORT_OFFSET)
NODES = 3  # replica nodes before the roll, and added by it (--nodes, UPGRADE_NODES)
# The mero-tee releases the two sets of nodes attest (mock quotes): distinct, so
# the operator's approval and the release gates are on the path.
FROM_RELEASE = "2.3.1000"
TO_RELEASE = "2.3.1001"
UPLOAD_TRIES = 5
BUILD_WAIT_S = 1800  # the most the roll waits for this tree's build
ROLL_APPS = 8  # theirs: enough for one that suits `calls_follow_a_moved_app`
ROLL_PEOPLE = 4  # who read and write while the cluster is rolled
SLOWEST_SHOWN = 3  # their slowest requests, printed
MOVED_CALLS = 200  # at most at once while an app moves
MOVED_CALL_EVERY_S = 0.1
PHASES: dict[str, float] = {}  # seconds each phase took, in run order
JOBS = 8  # case groups that run at once within a phase (UPGRADE_JOBS, --jobs; 1 runs them one by one)
SEED_JOBS = 3  # ... while this tree builds beside the seed: the build is the longest step, so the seed leaves it CPU
_ctx = threading.local()  # the case group this thread runs, and where its log goes
_LONGEST: dict[str, float] = {}  # seconds a group's cases took in its slowest phase so far


class Failed(AssertionError):
    pass


# ----------------------------------------------------------------- cases

CASES: list[type] = []


def case(cls):
    """Register a `Case` subclass; the runner calls it in registration order."""
    CASES.append(cls)
    return cls


class Case:
    """One kind of data: written on the old cluster, read back on the new one."""

    name = ""
    # Cases with one `group` run one after another in file order and may share account names and
    # `w.shared` values; a case with no group is its own.
    group = ""
    # Runs alone, after the other cases of each phase: it changes cluster-wide state the rest see.
    exclusive = False
    governance = ("open", "granted")

    def seed(self, w: World):
        """Write it on the old cluster (old merod, old meroctl)."""

    def mixed(self, w: World):
        """Read it while old and new nodes both hold apps."""
        self.verify(w)

    def old_job(self, w: World):
        """The rolled cluster with the old job node serving again, before the new one starts."""

    def verify(self, w: World):
        """Read all of it on the rolled cluster: read-only, it runs again after a restart."""

    def extend(self, w: World):
        """Write more on the rolled cluster; `verify` checks it from then on."""


def load_cases(directory: Path):
    """Import every `NN_*.py` of `directory/granted` and then of `directory`, each in name
    order; their `@case`s register (the granted run's governance case seeds first)."""
    for path in [*sorted((directory / "granted").glob("[0-9]*.py")), *sorted(directory.glob("[0-9]*.py"))]:
        spec = importlib.util.spec_from_file_location(f"upgrade_cases.{path.parent.name}.{path.stem}", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    return CASES


# ----------------------------------------------------------------- the world


class Account(suite.Account):
    """`suite.Account` that talks only to replica nodes (job nodes serve no API).

    meroctl keeps a session per API address; a Cloud cluster has one address in
    front of every node, so before meroctl reaches another node the session it
    last used (refreshed or not) is what that address holds: the session made on
    the old release, issued by a node that is gone, is what the new nodes see."""

    session_url = None

    def cli(self, *args, node=None):
        target = node or self.order(about=args)[0]
        self._carry_session(self.c.url(target))
        self.session_url = self.c.url(target)  # also when the command fails: it may have refreshed
        return self.c.cli(target, *args, home=self.home)

    def _carry_session(self, url):
        path = self.home / "meroctl" / "sessions.json"
        if self.session_url in (None, url) or not path.exists():
            return
        sessions = json.loads(path.read_text())
        if self.session_url in sessions:
            # Moved, not copied: a refresh may spend the token, and a spent copy ends the session.
            sessions[url] = sessions.pop(self.session_url)
            path.write_text(json.dumps(sessions, indent=2))

    def order(self, node=None, about=None):
        """The nodes to try, this account's own first; on more than three nodes, those holding no
        copy of the organization `about` names (a path, or meroctl's arguments) before the rest
        (`upgrade_relay.Holders`), so the request is relayed."""
        if node is not None:
            return [int(node)]
        up = [i for i in self.c.members if i in self.c.running() and i not in self.c.paused] or self.c.members
        home = self.index % len(up)
        nodes = up[home:] + up[:home]
        holders = getattr(self.c, "holders", None)
        return holders.order(nodes, about, getattr(_ctx, "group", None)) if holders else nodes

    def http(self, method, path, body=None, key=None, node=None, timeout=60):
        h = {"authorization": f"Bearer {key or self.key}"}
        about = path if body is None else [path, json.dumps(body)]
        return self._send(node, lambda n: rv2.http(method, self.c.url(n) + path, body, h, timeout), about=about)

    def raw_bytes(self, method, path, data, key=None, node=None, content_type="application/octet-stream",
                  headers=None, timeout=120):
        """`method path` with a raw body; the JSON answer."""
        h = {"authorization": f"Bearer {key or self.key}", "content-type": content_type, **(headers or {})}
        return self._send(node, lambda n: _raw(method, self.c.url(n) + path, data, h, timeout), about=path)

    def put_file(self, app, data, method="putBody", args=None, node=None, key=None):
        """A file of the app: `data` as the byte body of a call to `method`, which keeps it and answers
        its id (`POST /apps/{app}/methods/{method}`; [Byte bodies of calls](https://calimero-network.github.io/core/protocol/blobs/#byte-bodies-of-calls)).
        A body is at most one part, so a larger file is one a run writes."""
        if len(data) > BODY_BYTES:
            raise Failed(f"{len(data)} bytes: a call's byte body is at most {BODY_BYTES}")
        h = {"idempotency-key": f"upgrade-{uuid.uuid4().hex}",
             "x-calimero-args": base64.urlsafe_b64encode(json.dumps(args or {}).encode()).rstrip(b"=").decode()}
        answer = _retry_unavailable(lambda: self.raw_bytes("POST", f"apps/{app}/methods/{method}", data, node=node,
                                                           key=key, headers=h))
        file_id = (answer or {}).get("result")
        if not isinstance(file_id, str) or len(file_id) != 64:
            raise Failed(f"{method} with a body of {len(data)} bytes answered {answer}, want the file's id")
        return {"id": file_id, "size": len(data), "sha256": hashlib.sha256(data).hexdigest()}

    def export_file(self, app, file_id, node=None):
        """A file's bytes, as its owner or a member takes it out (`meroctl app export --ref`,
        `POST /apps/{app}/export/{ref}`; [Exports](https://calimero-network.github.io/core/protocol/blobs/#exports))."""
        out = self.home / "exports" / f"{file_id}-{uuid.uuid4().hex}"
        out.parent.mkdir(parents=True, exist_ok=True)
        try:
            self.cli("app", "export", app, "--ref", file_id, "--out", str(out), node=node)
            return out.read_bytes()
        finally:
            out.unlink(missing_ok=True)

    def file_info(self, app, file_id, node=None):
        """A file's `{size, sha256}`, of its exported bytes."""
        data = self.export_file(app, file_id, node=node)
        return {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}


BODY_BYTES = 16 << 20  # the most a call's byte body carries (node PART_BYTES)


def _raw(method, url, data, headers, timeout):
    req = urllib.request.Request(url, data=data, method=method, headers=headers)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            return json.loads(raw) if raw else None
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            body = json.loads(raw)
        except ValueError:
            body = raw.decode(errors="replace")
        raise HttpError(e.code, body) from None


def _retry_unavailable(request):
    """`request()`, again while the node answers `503 BYTES_UNAVAILABLE` (the same idempotency key replays)."""
    for tries in range(1, UPLOAD_TRIES + 1):
        try:
            return request()
        except HttpError as e:
            busy = e.status == 503 and isinstance(e.body, dict) and e.body.get("error") in ("BYTES_UNAVAILABLE", "FILES_UNAVAILABLE")
            if not busy or tries == UPLOAD_TRIES:
                raise
            time.sleep(1)
    return None


class World:
    """What a case sees: the fleet, its accounts, the registry, fixtures, shared values."""

    def __init__(self, fleet: Fleet, registry: PackageRegistry, fixtures: dict, phase_log, jobs: int = 1,
                 build=None):
        self.fleet = fleet
        self.registry = registry
        self.fixtures = fixtures
        self.jobs = jobs
        self.shared: dict = {}
        self.phase = "seed"
        # Set by the granted run's governance case: who approves a release in the
        # rollout, and what a new account gets (a deployer grant).
        self.approve_release = None
        self.on_sign_up = None
        self._accounts: dict[str, Account] = {}
        self._claims: dict[str, str] = {}
        self._lock = threading.Lock()
        self._build = build  # waits for this tree's build; None when it is built already
        self._build_lock = threading.Lock()
        self._log = phase_log

    def this_tree(self):
        """Block until this tree's build has ended: the seed phase runs while it builds, so a case
        that seeds from one of its artifacts (`fixtures["kv_next"]`) calls this first."""
        with self._build_lock:
            if self._build:
                self._build()
                self._build = None

    def claim(self, name):
        """Record that the running case's group uses account `name`; another group's claim fails."""
        group = getattr(_ctx, "group", None)
        if group is None:
            return
        with self._lock:
            owner = self._claims.setdefault(name, group)
        if owner != group:
            raise Failed(f"[{self.phase}] account name {name!r} is used by both {owner} and {group}: "
                         "cases run at once, so each needs names of its own")

    def account(self, name) -> Account:
        """The account `name`, signed up (on the cluster as it is now) on first use."""
        self.claim(name)
        with self._lock:
            account = self._accounts.get(name)
            if account is not None:
                return account
            account = self._accounts[name] = Account(self.fleet, name, len(self._accounts))
        try:
            account.sign_up()
            if self.on_sign_up:
                self.on_sign_up(account)
            return account
        except BaseException:
            with self._lock:
                self._accounts.pop(name, None)
            raise

    def check(self, cond, what):
        if not cond:
            raise Failed(f"[{self.phase}] {what}")

    def expect_refused(self, code, f, retry_for=0.0):
        try:
            suite.expect_refused(code, f, retry_for)
        except suite.Failed as e:
            raise Failed(f"[{self.phase}] {e}") from None

    def note(self, s):
        self._log(f"    {s}")

    def members(self):
        """The replica nodes up now."""
        return [i for i in self.fleet.members if i in self.fleet.running()]

    def wait(self, what, pred, timeout=60):
        try:
            return wait(what, pred, timeout)
        except rollout.RolloutError as e:
            raise Failed(f"[{self.phase}] {e}") from None


# ----------------------------------------------------------------- the run


def say(s=""):
    log = getattr(_ctx, "log", None)
    if log is None:
        print(s, flush=True)
    else:
        log.append(s)


def case_groups(cases):
    """The cases by group, each group's in order; a case with no group is its own."""
    groups: dict[str, list] = {}
    for c in cases:
        groups.setdefault(c.group or c.name, []).append(c)
    return groups


def _run_group(w, group, members, step, fatal, buffered, aborted):
    """The cases of `group`, one after another: their results, the message that stops the run
    (a `fatal` step's failure) and their log, which is kept for the caller when `buffered`."""
    _ctx.group, _ctx.log = group, [] if buffered else None
    results, stop, started = [], None, time.time()
    try:
        for c in members:
            if aborted.is_set():
                break
            t0 = time.time()
            try:
                getattr(c, step)(w)
                status, error = "pass", None
            except Exception as e:  # noqa: BLE001
                status, error = "fail", f"{type(e).__name__}: {e}"
                if not isinstance(e, Failed):
                    say(traceback.format_exc().rstrip())
            took = round(time.time() - t0, 1)
            results.append({"case": c.name, "step": w.phase, "status": status, "seconds": took, "error": error})
            say(f"   {status.upper()} {c.name}.{step} ({w.phase}) in {took}s" + (f": {error}" if error else ""))
            if error and fatal:
                stop = f"{c.name}.{step} failed, so the run stops: {error}"
                break
        return results, stop, _ctx.log
    finally:
        _LONGEST[group] = max(_LONGEST.get(group, 0), time.time() - started)
        _ctx.group = _ctx.log = None


def run_step(w, cases, step, results, fatal=False, label=None, jobs=None):
    """`step` of every case, groups at once (`jobs`, else `w.jobs`, at a time), then the exclusive ones alone."""
    jobs = jobs or w.jobs
    w.phase = label or step
    say(f"== {w.phase}")
    started = time.time()
    groups = case_groups(cases)
    shared = {g: m for g, m in groups.items() if jobs > 1 and not any(c.exclusive for c in m)}
    alone = [(g, m) for g, m in groups.items() if g not in shared]
    done: dict[str, list] = {}
    stops: list[str] = []
    aborted = threading.Event()

    def finish(group, outcome):
        group_results, stop, log = outcome
        for line in log or ():
            say(line)
        done[group] = group_results
        if stop:
            stops.append(stop)
            if fatal:
                aborted.set()

    try:
        if shared:
            first = sorted(shared, key=lambda g: -_LONGEST.get(g, 0))
            with ThreadPoolExecutor(max_workers=jobs) as pool:
                pending = {pool.submit(_run_group, w, g, shared[g], step, fatal, True, aborted): g for g in first}
                for f in as_completed(pending):
                    finish(pending[f], f.result())
        for group, members in alone:
            finish(group, _run_group(w, group, members, step, fatal, False, aborted))
            if aborted.is_set():
                break
    finally:
        results.extend(r for c in cases for r in done.get(c.group or c.name, []) if r["case"] == c.name)
        PHASES[w.phase] = round(time.time() - started, 1)
    if fatal and stops:
        raise Failed(stops[0])


RELAYS: dict[str, dict] = {}  # on more than three nodes: what each phase relayed (upgrade_relay)
# The phases whose cases read every case's data back: on more than three nodes each relays some of it.
MUST_RELAY = ("seed", "mixed", "verify", "verify after restart")


def run_relayed(w, cases, step, results, **kw):
    """`run_step`, and on more than three nodes what it relayed: the requests the nodes relayed to a
    holder (none in a reading phase fails it: the requests stopped reaching nodes without a copy), any
    node that judged an organization on root's mirror instead of relaying (always a failure), and
    each case group's requests that went first to a node holding no copy."""
    holders = getattr(w.fleet, "holders", None)
    if holders is None:
        return run_step(w, cases, step, results, **kw)
    label = kw.get("label") or step
    before, steered = upgrade_relay.relays(w.fleet), dict(holders.steered)
    try:
        return run_step(w, cases, step, results, **kw)
    finally:
        relayed, bad = upgrade_relay.since(before, upgrade_relay.relays(w.fleet))
        by_group = {g: n - steered.get(g, 0) for g, n in holders.steered.items() if n > steered.get(g, 0)}
        # This tree's nodes are held to it; the release rolled from is published and cannot change, so
        # what its nodes did is reported, not failed.
        ours = {n: c for n, c in bad.items() if w.fleet.release.get(n) == TO_RELEASE}
        theirs = {n: c for n, c in bad.items() if n not in ours}
        RELAYS[label] = {"relayed": relayed, "steered": by_group, "withoutCopy": bad}
        say(f"   relays ({label}): {relayed} requests relayed; sent first to a node without a copy: "
            f"{sum(by_group.values())} ({len(by_group)} case groups)")
        if theirs:
            say(f"   relays ({label}): nodes of {w.fixtures['from_version']} judged an organization they hold no "
                f"copy of: {theirs} (that release's, reported)")
        error = None
        if ours:
            error = f"this tree's nodes judged an organization they hold no copy of instead of relaying it: {ours}"
        elif label in MUST_RELAY and not relayed:
            error = f"no request was relayed in {label}: none reached a node holding no copy"
        results.append({"case": "(relays)", "step": label, "status": "fail" if error else "pass", "seconds": 0,
                        "error": error})
        if error:
            say(f"   FAIL (relays) ({label}): {error}")


def wait_for_build(status_file, timeout=BUILD_WAIT_S):
    """Block until the build of this tree's binaries (started alongside the seed) has ended."""
    deadline = time.time() + timeout
    while not os.path.exists(status_file):
        if time.time() > deadline:
            raise Failed(f"this tree's build did not end within {timeout}s")
        time.sleep(1)
    code = Path(status_file).read_text().strip()
    if code != "0":
        raise Failed(f"this tree's build failed (exit {code}); its output is printed at the end of the run")


def check_built(paths):
    for p in paths:
        if not Path(p).exists():
            raise Failed(f"missing {p}")


def restart_from_disk(w, node):
    """Stop new node `node` and start it again on its data directory."""
    say(f"== restart node {node} from its data directory")
    w.fleet.restart(node)
    w.wait("the system group has a leader and 3 voters again",
           lambda: rollout.system_ready(w.fleet, len(w.fleet.members)), 60)
    groups = {a["app"] for a in w.fleet.placement()["apps"] if node in a["replicas"]}
    for app in groups:
        w.wait(f"node {node} back in {app}'s group", lambda a=app: w.fleet.app_status(node, a), 60)


class Asked(NamedTuple):
    """One request of a person at work."""

    seconds: float
    at: float
    who: int
    node: int
    what: str
    failure: str | None  # what the person saw instead of an answer

    def __str__(self):
        at = time.strftime("%H:%M:%S", time.localtime(self.at))
        return (f"{self.seconds:.1f} s: person {self.who} at node {self.node}, {at}, {self.what}"
                + (f": {self.failure}" if self.failure else ""))


def people_at_work(w) -> tuple[Users, list[Asked]]:
    """People who read and write apps of their own on the old cluster, for a roll to happen under,
    and every request of theirs."""
    owner = w.account("roll-owner")
    package, version = w.registry.publish(w.fixtures["kv_from"])
    owner.raw("post", "packages/install", {"package": package, "version": version})
    apps = [owner.raw("post", "apps", {"name": f"roll-{i}", "package": package, "version": version})["appId"]
            for i in range(ROLL_APPS)]
    old, asked = w.members(), []
    answering = set(old)

    def answers(node):
        """Whether `node` has answered a person once: one that just joined refuses its first requests."""
        if node not in answering:
            try:
                owner.view(apps[0], "get", {"key": "none"}, node=node)
                answering.add(node)
            except Exception:  # noqa: BLE001 -- asked again before the next request
                return False
        return True

    def near(who):
        """Every other person goes to the new nodes once one answers, the rest to the old nodes while
        there are any."""
        up = w.members()
        before, after = [i for i in up if i in old], [i for i in up if i not in old]
        nodes = ([i for i in after if answers(i)] or before or after) if who % 2 else (before or after)
        return nodes[who // 2 % len(nodes)]

    def ask(who, what, request):
        node, at, t0, failure = near(who), time.time(), time.monotonic(), None
        try:
            return request(node)
        except Exception as e:  # noqa: BLE001 -- whatever a person would see
            failure = f"{type(e).__name__}: {str(e)[:160]}"
            raise
        finally:
            asked.append(Asked(time.monotonic() - t0, at, who, node, what, failure))

    def write(who, app, key, value):
        ask(who, f"set {key} of {app}", lambda node: owner.call(app, "set", {"key": key, "value": value}, node=node))

    def read(who, app, key):
        return ask(who, f"get {key} of {app}", lambda node: owner.view(app, "get", {"key": key}, node=node))["result"]

    return Users(apps, ROLL_PEOPLE, write, read), asked


def calls_follow_a_moved_app(w, apps, old, new, results):
    """Calls that a new node passes on while their app moves off every node that held it are answered.

    The replica that node asks first is stopped, so a call is under way for longer than the move
    takes. The node judges calls itself only while it holds the organization and not the app: on
    three nodes every new node becomes a replica of every app, so this needs more."""
    t0, fleet, owner = time.time(), w.fleet, w.account("roll-owner")
    held, *others = apps
    via, targets = new[0], new[1:4]
    org = fleet.holders.org_of(f"apps/{held}")

    def role(node):
        """`node`'s part in the organization's group."""
        groups = upgrade_relay.pages(fleet, "ops/groups", node, "groups")
        return next((g["role"] for g in groups if g["family"] == "tenant" and g["key"] == org), "none")

    rollout.move(fleet, held, new[:3], say)
    w.wait(f"node {via} holds the organization of {held}", lambda: role(via) != "none")
    leads = {fleet.system()["leader"], *(n for n in old if role(n) == "leader")}
    replicas = {a["app"]: a["replicas"] for a in fleet.placement()["apps"]}
    # Best an app asked for first at a node that leads neither the cluster nor the organization.
    app = min((a for a in others if set(replicas[a]) <= set(old)), key=lambda a: replicas[a][0] in leads)
    stopped, up = replicas[app][:2]
    owner.view(app, "get", {"key": "none"}, node=via)  # it has the app's component from here on

    def call(n):
        try:
            owner.call(app, "set", {"key": f"moved-{n}", "value": str(n)}, node=via)
            return None
        except Exception as e:  # noqa: BLE001 -- whatever a person would see
            return f"call {n}: {type(e).__name__}: {str(e)[:160]}"

    def answered(other):
        owner.call(other, "set", {"key": "moved", "value": "1"}, node=up)
        return True

    say(f"   node {via} is asked for {app} while it moves from {replicas[app]} to {targets}, node {stopped} stopped")
    fleet.pause(stopped)
    try:
        # What the stopped node led is led by others first: only an app's leader moves it.
        w.wait(f"{app} takes writes without node {stopped}", lambda: answered(app))
        w.wait(f"node {via} answers without node {stopped}",
               lambda: owner.view(held, "get", {"key": "none"}, node=via))
        with ThreadPoolExecutor(max_workers=MOVED_CALLS) as pool:
            moving, calls = pool.submit(rollout.move, fleet, app, targets, say, node=up), []
            while not moving.done():
                calls.append(pool.submit(call, len(calls)))
                time.sleep(MOVED_CALL_EVERY_S)
            moving.result()
            under_way = sum(not c.done() for c in calls)
            failed = [f for f in (c.result() for c in calls) if f]
    finally:
        fleet.resume(stopped)
    for other in others:  # the stopped node may have led it
        w.wait(f"{other} takes writes again", lambda a=other: answered(a))
    error = f"{len(failed)} of {len(calls)} calls did not follow {app}: {failed[:3]}" if failed else None
    if not under_way:
        error = f"none of {len(calls)} calls was under way once {app} had moved, so none was tested"
    say(f"   {len(calls)} calls while {app} moved, {under_way} under way once it had, {len(failed)} failed")
    results.append({"case": "calls-follow-a-moved-app", "step": w.phase, "status": "fail" if error else "pass",
                    "seconds": round(time.time() - t0, 1), "error": error})


def people_served(w, people, asked, results):
    """What the roll cost the people working through it: no acknowledged write is lost, whichever
    release took it, and this tree's nodes fail nobody twice: refused, cut off or left waiting. The
    release rolled from is published and cannot change, so what its nodes did is reported, not failed."""
    t0 = time.time()
    lost = people.verify(lambda app, key: w.account("roll-owner").view(app, "get", {"key": key})["result"])
    say(f"   people at work: {people.answered} answers, {len(people.failures)} failures; {people.failures[:5]}")
    for a in sorted(asked, key=lambda a: a.seconds, reverse=True)[:SLOWEST_SHOWN]:
        say(f"   people at work: slowest: {a}")
    ours, theirs = Counter(), Counter()
    for a in asked:
        if a.failure:
            (ours if w.fleet.release.get(a.node) == TO_RELEASE else theirs)[a.who] += 1
    if theirs:
        say(f"   people at work: failed by nodes of {w.fixtures['from_version']}, by person: {dict(theirs)} "
            "(that release's, reported)")
    error = f"acknowledged writes lost: {lost[:5]}" if lost else None
    ours_at = [a.at for a in asked if not a.failure and w.fleet.release.get(a.node) == TO_RELEASE]
    theirs_at = [a.at for a in asked if w.fleet.release.get(a.node) != TO_RELEASE]
    if min(ours_at, default=time.time()) > max(theirs_at, default=0):
        error = "this tree's nodes answered nobody while the old ones were up"
    if max(ours.values(), default=0) > 1:
        error = (f"requests failed by this tree's nodes, by person: {dict(ours)}; "
                 f"{[str(a) for a in asked if a.failure and w.fleet.release.get(a.node) == TO_RELEASE][:5]}")
    results.append({"case": "people-at-work", "step": w.phase, "status": "fail" if error else "pass",
                    "seconds": round(time.time() - t0, 1), "error": error})


def main(argv=None):
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--from-dir", required=True,
                    help="the release's assets, as scripts/fetch-release.sh lays them out: merod, meroctl, "
                         "kv-store-test-fixture.mpk, VERSION, and the compute fixture's compute.mpk")
    ap.add_argument("--to-merod", default=str(TARGET / "release" / "merod"))
    ap.add_argument("--to-meroctl", default=str(TARGET / "release" / "meroctl"))
    ap.add_argument("--kv-next", required=True,
                    help="kv built from this tree, signed as a later release of the kv package (the app upgrade)")
    ap.add_argument("--compute-next",
                    help="the compute fixture built from this tree (com.calimero.compute-fixture 2.0.0): a deep case "
                         "whose `since` the release rolled from predates is seeded after the roll with it")
    ap.add_argument("--build-status", help="a file that holds the exit status of this tree's build once it ends: "
                    "the roll waits for it, so the build can run while the old cluster seeds; without it the "
                    "binaries must exist already")
    ap.add_argument("--nodes", type=int, default=int(os.environ.get("UPGRADE_NODES", NODES)),
                    help="replica nodes the old cluster starts with, and the roll adds (at least 3): above 3, "
                         "an organization lives on some nodes only, and requests go first to one that holds no "
                         "copy of it, so they are relayed (upgrade_relay.py)")
    ap.add_argument("--jobs", type=int, default=int(os.environ.get("UPGRADE_JOBS", JOBS)),
                    help="case groups that run at once within a phase; 1 runs them one by one, with live output")
    ap.add_argument("--cases", default=str(HERE / "upgrade_cases"))
    ap.add_argument("--only", help="comma-separated case names")
    ap.add_argument("--governance", choices=("open", "granted"), default="open",
                    help="open: as Calimero Cloud deploys; granted: owners approve releases and grant deployers, "
                         "and deployments are switched to granted first")
    ap.add_argument("--workdir", default=str(TARGET / "upgrade-path"))
    ap.add_argument("--json", help="write the results here")
    ap.add_argument("--keep", action="store_true", help="keep the work directory of a passing run")
    args = ap.parse_args(argv)

    frm = Path(args.from_dir).resolve()
    fixtures = {
        "from_version": (frm / "VERSION").read_text().strip(),
        "kv_from": frm / "kv-store-test-fixture.mpk",
        "compute_from": frm / "compute.mpk",
        "kv_next": Path(args.kv_next).resolve(),
        "compute_next": Path(args.compute_next).resolve() if args.compute_next else None,
    }
    old_merod, old_meroctl = str(frm / "merod"), str(frm / "meroctl")
    new_merod, new_meroctl = str(Path(args.to_merod).resolve()), str(Path(args.to_meroctl).resolve())
    from_side = [old_merod, old_meroctl, fixtures["kv_from"], fixtures["compute_from"]]
    this_tree = [new_merod, new_meroctl, fixtures["kv_next"], *filter(None, [fixtures["compute_next"]])]
    for p in from_side + ([] if args.build_status else this_tree):
        if not Path(p).exists():
            raise SystemExit(f"missing {p}")

    if args.nodes < 3:
        raise SystemExit("--nodes is at least 3 (mdma adds at least 3 nodes in a roll)")
    old_ids = list(range(1, args.nodes + 1))
    new_ids = list(range(args.nodes + 1, 2 * args.nodes + 1))
    old_job = max(9, 2 * args.nodes + 1)
    new_job = old_job + 1
    load_cases(Path(args.cases))
    only = {n.strip() for n in (args.only or "").split(",") if n.strip()}
    cases = [c() for c in CASES if args.governance in c.governance and (not only or c.name in only)]
    say(f"upgrade path ({args.governance}): merod {fixtures['from_version']} ({old_merod}) -> {new_merod}")
    say(f"nodes: {old_ids} on the release, {new_ids} added by the roll; job nodes {old_job} and {new_job}")
    say(f"cases: {[c.name for c in cases]}")

    offset = int(os.environ.get("WORKFLOW_PORT_OFFSET", "0"))
    wd = Path(args.workdir)
    shutil.rmtree(wd, ignore_errors=True)
    wd.mkdir(parents=True)
    registry = PackageRegistry(wd / "registry")
    fleet = Fleet(wd, base_port=BASE_PORT + offset, cluster="upgrade-path", binary=old_merod,
                  meroctl=old_meroctl, release=FROM_RELEASE, registry=registry, n=args.nodes,
                  **({"release_approvals": "owner", "deployers": "owner"} if args.governance == "granted" else {}))
    # Three nodes each hold every organization; on more, requests go first to one that holds no copy.
    fleet.holders = upgrade_relay.Holders(fleet, ours=TO_RELEASE) if args.nodes > 3 else None

    def built():
        if args.build_status:
            wait_for_build(args.build_status)
        check_built(this_tree)

    w = World(fleet, registry, fixtures, say, jobs=max(1, args.jobs), build=built)
    results: list[dict] = []
    timings: dict = {}
    t0 = time.time()
    try:
        fleet.start()
        fleet.start_job(old_job, old_merod, FROM_RELEASE)
        run_relayed(w, cases, "seed", results, fatal=True, jobs=min(w.jobs, SEED_JOBS) if args.build_status else None)

        def mixed():
            run_relayed(w, cases, "mixed", results)
            if args.nodes > 3:
                people.stop()  # a stopped node would hold them up too
                w.phase = "rollout"
                calls_follow_a_moved_app(w, people.apps, old_ids, new_ids, results)
                people.__enter__()

        w.phase = "build"
        say("== waiting for the build of this tree")
        t = time.time()
        w.this_tree()
        PHASES["build wait"] = round(time.time() - t, 1)
        w.phase = "rollout"
        people, asked = people_at_work(w)
        with people:
            timings = rollout.roll_forward(fleet, new_merod, TO_RELEASE, new_ids, log=say, on_mixed=mixed,
                                           approve=w.approve_release)
        people_served(w, people, asked, results)
        # Clients move to this tree's meroctl; the job node is replaced as the replicas were.
        fleet.meroctl = new_meroctl
        # The pair a cloud roll has between its steps: new replicas, the old job node still registered.
        fleet.restart(old_job)
        run_relayed(w, cases, "old_job", results, label="old job node")
        fleet.start_job(new_job, new_merod, TO_RELEASE)
        fleet.retire_job(old_job)
        run_relayed(w, cases, "verify", results)
        run_relayed(w, cases, "extend", results)
        w.phase = "restart"
        for node in new_ids:
            restart_from_disk(w, node)
        run_relayed(w, cases, "verify", results, label="verify after restart")
    except Exception as e:  # noqa: BLE001
        results.append({"case": "(runner)", "step": w.phase, "status": "fail", "seconds": 0,
                        "error": f"{type(e).__name__}: {e}"})
        if not isinstance(e, (Failed, rollout.RolloutError)):
            traceback.print_exc()
        say(f"   FAIL {w.phase}: {e}")
    finally:
        fleet.stop()
        registry.stop()
    total = round(time.time() - t0, 1)
    failed = [r for r in results if r["status"] != "pass"]
    say(f"DONE {len(results) - len(failed)}/{len(results)} steps passed in {total}s "
        f"(phases: {', '.join(f'{k} {v:.0f}s' for k, v in PHASES.items())}; "
        f"rollout: {', '.join(f'{k} {v:.0f}s' for k, v in timings.items())})"
        + (f"; failed: {[(r['case'], r['step']) for r in failed]}" if failed else ""))
    if args.json:
        Path(args.json).parent.mkdir(parents=True, exist_ok=True)
        Path(args.json).write_text(json.dumps({
            "from": fixtures["from_version"], "to": new_merod, "governance": args.governance, "seconds": total, "rollout": timings,
            "nodes": args.nodes, "phases": PHASES, "relays": RELAYS, "results": results, "workdir": str(wd)}, indent=2) + "\n")
    if not failed and not args.keep:
        shutil.rmtree(wd, ignore_errors=True)
    return 1 if failed else 0


if __name__ == "__main__":
    raise SystemExit(main())
