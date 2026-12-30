"""A cluster moved to another merod the way production moves it: mdma's rollout.

mdma (`dispatcher/app/rollouts.py`) never restarts a node on a new binary. It
adds new nodes on the new release beside the old ones and moves the data:

1. **approve**: the operator approves the new release for every app
   (`POST /ops/releases`, signed with the operator key), where governance gives
   the operator release approvals;
2. **add_nodes**: as many new-release nodes as old ones (at least 3), one at a
   time: each starts on an empty data directory, waits for the cluster key, and
   is registered (`POST /ops/nodes`, signed), which admits it to the system
   group as a learner;
3. **move_apps**: every app with a replica on an old node is moved onto new
   nodes (`POST /ops/apps/{app}/replicas`, signed), keeping its replica count
   (at least min(3, registered nodes)), until the placement
   (`GET /ops/placement`) shows it there. mdma moves one app at a time; here the
   first app moves alone (the mixed checks run with nothing in flight) and the
   rest `MOVE_JOBS` at a time, each with the same checks;
4. **remove_old**: the old nodes leave one at a time (`DELETE /ops/nodes/{id}`,
   signed, at the system leader), each only while the system group has a leader
   and its full voter count, and the process stops (the VM goes).

So for the whole move a cluster runs two merod builds side by side: the system
group's Raft, every app group's Raft, the internal routes, blob and file
segment transfer and peer attestation all cross versions. `Fleet` is that
cluster on one machine (`merod run --dev`, one process per node, rv2.py) and
`roll_forward` drives it through the four steps, calling a hook once apps sit on
both releases. The upgrade-path test (`upgrade_path.py`) uses it; any test that
needs a cluster rolled from one merod to another can too.

A node's mero-tee release is what its (mock, `--dev`) attestation names:
`--tee-release`. The old and the new nodes name different releases, so the
release approval and every release gate on the way (`may_send`, replica moves,
internal routes) are exercised as in production, whatever versions the two
builds report.
"""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import time
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

import rv2
from rv2 import Cluster, PackageRegistry, items, next_page

# The node tests' operator key (harness OPERATOR_SEED, [9; 32]), as compute_e2e.py signs with.
OPERATOR_SEED = "09" * 32
OPERATOR_PUBLIC = "fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618"
# mdma's MIN_NEW_NODES: a rollout adds at least this many nodes.
MIN_NEW_NODES = 3
MOVE_TIMEOUT_S = 180  # one app's move: its data streams to three new replicas
MOVE_JOBS = int(os.environ.get("ROLLOUT_MOVE_JOBS", "8"))  # apps moved at once after the first
STEP_TIMEOUT_S = 120
STOP_S = 20  # what the runbook gives a node to stop after SIGTERM before it is killed
# A node that could not catch up with the cluster refuses before it acts (`require_caught_up`) and
# asks to be tried again, as calimero-client does for a 503: meroctl's `raw` does not, so `cli` does,
# on calimero-client's schedule (`CALL_RETRIES`: 200 ms doubling to 2 s, 6 retries, about 9 s in all).
NOT_CAUGHT_UP = "could not catch up with the cluster"
CAUGHT_UP_TRIES = 7  # the first send and calimero-client's 6 retries
CAUGHT_UP_FIRST_S, CAUGHT_UP_MAX_S = 0.2, 2.0
DRAINING = re.compile(r"is draining: (\d+) tenant or session groups still vote")
STILL_VOTING = re.compile(r"still vote on it \(groups ([\d, ]+)")


class RolloutError(AssertionError):
    pass


class Fleet(Cluster):
    """A `Cluster` whose node set changes: founders `1..n` on one build, nodes
    joined later (any id) on another, job nodes (`--job-node`).

    Every node starts with `--operator-key`, the cluster's governance
    (`--release-approvals`, `--deployers`; operator by default, as Calimero Cloud
    deploys) and a `--tee-release` of its own (`release[i]`); `meroctl` is the
    command line `cli` runs (switch it with the cluster: a user's client is the
    one of their time)."""

    def __init__(self, workdir: Path, *, base_port: int, cluster: str, binary: str, meroctl: str,
                 release: str, registry: PackageRegistry | None = None, n: int = 3,
                 release_approvals: str = "operator", deployers: str = "operator"):
        super().__init__(workdir, base_port=base_port, n=n, cluster=cluster, binary=binary,
                         registry=registry)
        self.meroctl = meroctl
        # `--deployers` only when not the default: a release before deployers has no such flag.
        self.governance = ["--release-approvals", release_approvals,
                           *(["--deployers", deployers] if deployers != "operator" else [])]
        self.release = {i: release for i in self.ids}
        self.joined: list[int] = []  # replica nodes started after the founders, in order
        self.removed: set[int] = set()
        self.identity = ""
        #: What a case says an uploader has of the backup directory; without it, nothing.
        self.upload_state = self.workdir / "backup-upload-state.json"
        self.move_requests = Counter()  # how often a rollout asked to move each app
        (self.workdir / "operator.key").write_text(OPERATOR_SEED)

    # ---- the node set
    @property
    def members(self):
        """Replica nodes started and not removed, founders first."""
        return [i for i in [*super().ids, *self.joined] if i not in self.removed]

    def url(self, i):
        return f"http://127.0.0.1:{self.base_port + i}/"

    def args(self, i):
        if i in self.jobs:
            return [self.binaries[i], "run", "--job-node", "--node-id", str(i),
                    "--listen", f"127.0.0.1:{self.base_port + i}", "--data-dir", str(self.dir(i)),
                    "--cluster", self.cluster, "--dev", "--cluster-identity", self.identity,
                    "--tee-release", self.release[i]]
        a = super().args(i)
        if i not in range(1, self.n + 1):
            # A joining node knows every address up to its own; it never bootstraps.
            known = sorted({*range(1, self.n + 1), *self.joined, i})
            peers = ",".join(f"{j}={self.url(j)}" for j in known)
            a[a.index("--peers") + 1] = peers
        # `--apps-domain localhost`: a package's frontend origin is `{label}.localhost`, where a
        # passkey ceremony opens a session bound to the package (the deep case `app-channels`).
        return a + ["--operator-key", OPERATOR_PUBLIC, *self.governance,
                    "--tee-release", self.release[i], "--apps-domain", "localhost"]

    def start_node(self, i, wait=True):
        if i not in self.jobs:
            # In the environment: an earlier release has no such flag, and passes the variable over.
            self.node_env.setdefault(i, {})["MEROD_BACKUP_UPLOAD_STATE"] = str(self.upload_state)
        super().start_node(i, wait)

    def stop(self):
        for i in list(self.procs):
            self.kill(i)

    def any_node(self):
        up = [i for i in self.members if i in self.running() and i not in self.paused]
        if not up:
            raise RolloutError("no replica node is running")
        return up[0]

    # ---- meroctl as the cluster's operator or as an account
    def cli(self, i, *args, env_extra=None, home=None):
        env = dict(os.environ)
        env.pop("CALIMERO_API_KEY", None)
        env.update(env_extra or {})
        home = Path(home) if home else self.workdir / "cfg"
        home.mkdir(parents=True, exist_ok=True)
        for attempt in range(1, CAUGHT_UP_TRIES + 1):
            out = subprocess.run([self.meroctl, "--home", str(home), "--api", self.url(i), "--allow-mock",
                                  *rv2.spelled_for(self.meroctl, args)],
                                 env=env, capture_output=True, text=True, timeout=180)
            if out.returncode == 0:
                return json.loads(out.stdout) if out.stdout.strip() else None
            if NOT_CAUGHT_UP not in out.stderr or attempt == CAUGHT_UP_TRIES:
                raise rv2.CliError(args, out.stderr)
            time.sleep(min(CAUGHT_UP_FIRST_S * 2 ** (attempt - 1), CAUGHT_UP_MAX_S))
        return None

    def operate(self, *args, node=None):
        """An operator decision through meroctl, signed with the operator key when the node asks."""
        return self.cli(node or self.any_node(), "--ops-token", self.ops_token,
                        "--operator-key-file", str(self.workdir / "operator.key"), "ops", *args)

    def ops_get(self, path, node=None):
        return rv2.http("GET", self.url(node or self.any_node()) + path,
                        headers={"authorization": f"Bearer {self.ops_token}"}, timeout=10)

    def placement(self):
        return self.ops_get("ops/placement")

    def system(self, node=None):
        return self.ops_get("ops/status", node)["system"]

    # ---- joining and leaving
    def join(self, i, binary, release, register=True):
        """Start replica node `i` on `binary`, naming `release`, on an empty data
        directory, and register it (the operator's `add-node`)."""
        self.binaries[i] = binary
        self.release[i] = release
        self.procs.setdefault(i, None)
        self.joined.append(i)
        self.start_node(i)  # healthy once it serves /health, waiting for the cluster key
        if register:
            self.operate("add-node", str(i), self.url(i))
        wait(f"node {i} holds the cluster key and answers ops/status",
             lambda: _answers(self, i), STEP_TIMEOUT_S)

    def start_job(self, i, binary, release):
        """A job node (`merod run --job-node`) of the cluster, registered with `--role job`."""
        if not self.identity:
            self.identity = self.ops_get("ops/cluster")["identity"]
        self.binaries[i] = binary
        self.release[i] = release
        self.jobs.add(i)
        self.procs.setdefault(i, None)
        self.start_node(i)
        deadline = time.time() + STEP_TIMEOUT_S
        while not self._register_job(i):
            if time.time() > deadline:
                raise RolloutError(f"job node {i}: still CLUSTER_NOT_UPGRADED after {STEP_TIMEOUT_S}s")
            time.sleep(0.5)

    def _register_job(self, i):
        """`add-node --role job`, which the node refuses (`409 CLUSTER_NOT_UPGRADED`)
        while it cannot read some replica's release. Right after the old leader
        leaves, that includes a new node it has not attested yet (the read is
        bounded by `PLACEMENT_RELEASE_WAIT` and an election is under way), so
        the refusal is retried, and only while every replica does run a release
        at least the job node's: an older replica's refusal is real, and raised."""
        try:
            self.operate("add-node", str(i), self.url(i), "--role", "job")
            return True
        except rv2.CliError as e:
            replicas = [j for j in self.members if j not in self.jobs]
            if e.has("CLUSTER_NOT_UPGRADED") and all(self.release[j] == self.release[i] for j in replicas):
                return False
            raise

    def retire_job(self, i):
        self.remove(i)
        self.jobs.discard(i)

    def remove(self, i):
        """`DELETE /ops/nodes/{i}` (meroctl follows the system leader), then the process stops."""
        self.operate("remove-node", str(i))
        self.removed.add(i)  # nobody is sent there while it stops
        self.shut_down(i)

    def shut_down(self, i):
        """Stop node `i` as the runbook says (operate/runbooks, "Stop or restart a node")."""
        p = self.procs[i]
        if p is None:
            return
        p.send_signal(signal.SIGTERM)
        try:
            p.wait(STOP_S)
        except subprocess.TimeoutExpired:
            print(f"    node {i} did not stop within {STOP_S} s of SIGTERM: killed", flush=True)
        self.kill(i)


def _answers(fleet, i):
    try:
        return fleet.ops_get("ops/status", node=i) is not None
    except Exception:  # noqa: BLE001 -- still waiting for the key
        return False


def wait(what, pred, timeout=STEP_TIMEOUT_S, every=0.5):
    """`pred()` until it is truthy (its value), else RolloutError naming `what` and its last answer."""
    deadline = time.time() + timeout
    last = None
    while True:
        try:
            got = pred()
            if got:
                return got
            last = got
        except Exception as e:  # noqa: BLE001 -- retried, reported if it never passes
            last = f"{type(e).__name__}: {str(e)[:300]}"
        if time.time() > deadline:
            raise RolloutError(f"{what}: not within {timeout}s (last: {last!r})")
        time.sleep(every)


def roll_forward(fleet: Fleet, binary: str, release: str, new_ids: list[int], *, log=print,
                 on_mixed=None, approve=None) -> dict:
    """Move `fleet` onto `binary` (naming `release`) as mdma does; `new_ids` are the
    new nodes' ids, at least as many as the old ones and at least 3.

    `approve(release)` approves the new release where the operator does not hold
    release approvals (default: the operator's `POST /ops/releases`).
    `on_mixed()` runs once, after the first app has moved: new nodes hold some
    apps, old nodes the rest. Returns what each step took (seconds)."""
    old = list(fleet.members)
    if len(new_ids) < max(MIN_NEW_NODES, len(old)):
        raise RolloutError(f"{len(new_ids)} new nodes for {len(old)} old ones: mdma adds at least "
                           f"max({MIN_NEW_NODES}, old)")
    took = {}

    t = time.time()
    log(f"rollout: approve release {release} for every app")
    (approve or (lambda r: fleet.operate("release", r)))(release)
    took["approve"] = time.time() - t

    t = time.time()
    for i in new_ids:
        log(f"rollout: add node {i} on {Path(binary).name} ({release}); it joins as a learner")
        fleet.join(i, binary, release)
    voters = wait("every new node is in the system group and it has a leader",
                  lambda: system_ready(fleet, len(old) + len(new_ids), new_ids))
    log(f"rollout: system group {voters}")
    took["add_nodes"] = time.time() - t

    t = time.time()
    moved = move_apps(fleet, set(old), new_ids, log, on_mixed)
    took["move_apps"] = time.time() - t

    t = time.time()
    for i in sorted(old, key=lambda n: (n == _leader(fleet), n)):
        wait(f"a system leader and full voters before removing node {i}",
             lambda: system_ready(fleet, len(fleet.members)))
        log(f"rollout: remove old node {i} (DELETE /ops/nodes/{i})")
        _remove_draining(fleet, i)
    wait("the system group keeps a leader and 3 voters on the new nodes",
         lambda: system_ready(fleet, len(fleet.members)))
    took["remove_old"] = time.time() - t
    log(f"rollout: done: {moved and len(moved)} apps moved, nodes {fleet.members}; "
        + ", ".join(f"{k} {v:.0f}s" for k, v in took.items()))
    return took


def move_apps(fleet: Fleet, old: set, new_ids: list[int], log, on_mixed=None, jobs: int = MOVE_JOBS) -> list:
    """Move every app with a replica on a node of `old` onto `new_ids`; the ids moved.

    The first app moves alone and `on_mixed()` runs once it has: new nodes hold one app,
    old nodes the rest, and nothing is in flight. The rest move `jobs` at a time."""
    moved, mixed_pending = [], on_mixed is not None
    while True:
        placement = fleet.placement()
        on_old = sorted((a for a in placement["apps"] if set(a["replicas"]) & old), key=lambda a: a["app"])
        if not on_old:
            break
        plan = _plan(on_old, new_ids, placement)
        batch = plan[:1] if mixed_pending else plan
        _move_all(fleet, batch, log, jobs)
        moved += [app["app"] for app, _ in batch]
        if mixed_pending:
            mixed_pending = False
            log("rollout: mixed cluster (apps on both releases): running the mixed checks")
            on_mixed()
    if mixed_pending:
        log("rollout: no app to move; mixed checks run with every node on the cluster")
        on_mixed()
    return moved


def _plan(on_old, new_ids, placement):
    """`(app, target)` for each app: each choice counts toward the load of the next."""
    load = {n["id"]: n.get("apps", 0) for n in placement["nodes"]}
    plan = []
    for app in on_old:
        target = _choose(new_ids, load, max(len(app["replicas"]), min(3, len(placement["nodes"]))))
        for n in target:
            load[n] = load.get(n, 0) + 1
        plan.append((app, target))
    return plan


def _move_all(fleet, batch, log, jobs):
    """Every move of `batch`, `jobs` at once; all finish before the first failure is raised."""
    def one(item):
        app, target = item
        log(f"rollout: move {app['app']} {app['replicas']} -> {target}")
        move(fleet, app["app"], target, log)

    if len(batch) == 1 or jobs <= 1:
        for item in batch:
            one(item)
        return
    with ThreadPoolExecutor(max_workers=jobs) as pool:
        futures = [pool.submit(one, item) for item in batch]
    for f in futures:
        f.result()


def _leader(fleet):
    try:
        return fleet.system().get("leader")
    except Exception:  # noqa: BLE001
        return None


def system_ready(fleet, nodes, members=()):
    """The system group's leader, voters and learners once it has a leader, at least
    min(3, nodes) voters and every id of `members` among its voters or learners."""
    s = fleet.system()
    voters = [int(v) for v in s.get("voters") or []]
    learners = [int(v) for v in s.get("learners") or []]
    if s.get("leader") is None or len(voters) < min(3, nodes) or set(members) - set(voters) - set(learners):
        return None
    return {"leader": s["leader"], "voters": voters, "learners": learners}


def move(fleet, app, target, log, attempts=3, node=None):
    """Send the move and poll the placement, as mdma does; an unanswered or refused
    request, or a placement that never shows it, is sent again next round. Sent to `node`, if given."""
    for attempt in range(1, attempts + 1):
        fleet.move_requests[app] += 1
        try:
            fleet.operate("move", app, "--replicas", ",".join(map(str, target)), node=node)
        except rv2.CliError as e:
            log(f"    move {app} (attempt {attempt}) answered: {e.stderr.strip().splitlines()[0][:300]}")
        try:
            return wait(f"placement shows {app} on {target}", lambda: _placed(fleet, app, target),
                        MOVE_TIMEOUT_S // attempts)
        except RolloutError as e:
            if attempt == attempts:
                raise
            log(f"    {e}; sending the move again")
    return None


def _placed(fleet, app, target):
    for a in fleet.placement()["apps"]:
        if a["app"] == app:
            return sorted(a["replicas"]) == sorted(target)
    return False


def _choose(new_ids, load, count):
    """Where an app goes: new nodes holding fewest apps first (mdma's `_choose`)."""
    return sorted(sorted(new_ids, key=lambda n: (load.get(n, 0), n))[:count])


def _try_remove(fleet, i):
    """True once node `i` is removed; else the refusal's words."""
    try:
        fleet.remove(i)
        return True
    except rv2.CliError as e:
        # The last voter, or a leader still promoting: kept, retried as mdma retries.
        said = next((ln for ln in e.stderr.splitlines() if "Error" in ln), e.stderr.strip()[:300])
        print(f"    remove {i} refused, retrying: {said[:300]}", flush=True)
        return e.stderr


def _stuck_groups(fleet, said: str) -> str:
    """Each group a stalled drain names, as every running node hosting it reports it
    (`GET /ops/groups`: its role, leader, voters and learners there), so the failure shows whether
    the group's voters still name the node (its move off is stuck) or only root's record does."""
    m = STILL_VOTING.search(said)
    if not m:
        return ""
    stuck = {int(g) for g in m.group(1).replace(" ", "").split(",") if g}
    seen: dict[int, list[str]] = {g: [] for g in sorted(stuck)}
    for n in getattr(fleet, "members", []):
        try:
            groups, more = [], None
            while True:
                page = fleet.ops_get("ops/groups?limit=100" + (f"&{more}" if more else ""), n)
                groups += items(page, "groups") or []
                more = next_page(page, "after")
                if more is None:
                    break
        except Exception as e:  # noqa: BLE001 -- a report on a failure: name the node that did not answer
            for views in seen.values():
                views.append(f"{n}: {type(e).__name__}")
            continue
        for g in groups:
            if g.get("group") in seen:
                seen[g["group"]].append(f"{n}: {g.get('role')} leader {g.get('leader')} term {g.get('term')} "
                                        f"voters {g.get('voters')} learners {g.get('learners')}")
    return "".join(f"\n      group {g}: " + ("; ".join(v) if v else "hosted by no running node")
                   for g, v in seen.items())


def _remove_draining(fleet, i, every=2.0):
    """Remove node `i`, retrying its refusals. A node being drained is refused while tenant or
    session groups still vote on it (`node N is draining: K ... groups still vote on it`); how long
    that takes grows with the organizations it voted for, so the wait runs while K keeps falling and
    fails once neither it nor anything else changes for `STEP_TIMEOUT_S`."""
    deadline = time.time() + STEP_TIMEOUT_S
    fewest = None
    while True:
        got = _try_remove(fleet, i)
        if got is True:
            return
        m = DRAINING.search(got or "")
        if m and (fewest is None or int(m.group(1)) < fewest):
            fewest = int(m.group(1))
            deadline = time.time() + STEP_TIMEOUT_S  # still draining: the groups are moving off it
        if time.time() > deadline:
            said = next((ln for ln in (got or "").splitlines() if "Error" in ln), (got or "").strip()[:300])
            raise RolloutError(f"node {i} removed: not within {STEP_TIMEOUT_S}s of its drain's last progress "
                               f"(last: {said[:300]!r}){_stuck_groups(fleet, said)}")
        time.sleep(every)
