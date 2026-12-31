"""Black-box helpers for a `merod run --dev` cluster, one process per node.

Ports 7600-7699, above every merobox workflow's, so a fault run and the workflows can
share a machine. Plain HTTP is allowed by --dev (sealed_required = !dev,
crates/merod/src/main.rs). Auth uses an API key minted through meroctl with a file passkey. The binaries are the workspace's
release builds (in `RV2_BIN_DIR`, default `target/release`; `RV2_MEROD` and
`RV2_MEROCTL` name each one instead, e.g. the merod of a release image):

    cargo build --release -p merod -p meroctl

A cluster can run each node on its own binary (`Cluster.binaries`, `restart(i, binary)`:
a rolling upgrade) and install signed packages from a registry on 127.0.0.1
(`PackageRegistry`, laid out as the real one).
"""

from __future__ import annotations

import atexit
import base64
import gzip
import hashlib
import hmac
import io
import json
import os
import shutil
import signal
import subprocess
import tarfile
import threading
import time
import urllib.error
import urllib.request
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[3]
BIN = Path(os.environ.get("RV2_BIN_DIR", ROOT / "target" / "release"))
MEROD = os.environ.get("RV2_MEROD") or str(BIN / "merod")
CLI = os.environ.get("RV2_MEROCTL") or str(BIN / "meroctl")
ORIGIN = "http://localhost:3000"


# meroctl calls an app instance `instance` (`--instance`) from 1.0.0-rc.26; before,
# `context` (`--context`). The tests write the new spelling, and the upgrade path
# drives an older release's meroctl too, so `spelled_for` turns it back into the
# old one for a meroctl that does not know `instance` (asked once per binary).
_KNOWS_INSTANCE: dict[str, bool] = {}


def knows_instance(meroctl: str) -> bool:
    if meroctl not in _KNOWS_INSTANCE:
        probe = subprocess.run([meroctl, "instance", "--help"], capture_output=True, timeout=30)
        _KNOWS_INSTANCE[meroctl] = probe.returncode == 0
    return _KNOWS_INSTANCE[meroctl]


# `org`/`team` (`--org`/`--team`, `teams`, `create-team`, `subteams`,
# `ops upgrade-org`) from 1.0.0-rc.29; before, `namespace`/`group` and theirs.
_KNOWS_ORG: dict[str, bool] = {}
_OLD_TOP = {"org": "namespace", "team": "group"}
_OLD_SUB = {"teams": "groups", "create-team": "create-group", "subteams": "subgroups",
            "upgrade-org": "upgrade-namespace"}
_OLD_FLAG = {"--org": "--namespace", "--team": "--group"}


def knows_org(meroctl: str) -> bool:
    if meroctl not in _KNOWS_ORG:
        probe = subprocess.run([meroctl, "org", "--help"], capture_output=True, timeout=30)
        _KNOWS_ORG[meroctl] = probe.returncode == 0
    return _KNOWS_ORG[meroctl]


# `cloud compute pipeline` from 1.0.0-rc.24; before, the top-level `pipeline`
# (which 1.0.0-rc.31 removes).
_KNOWS_CLOUD_COMPUTE: dict[str, bool] = {}


def knows_cloud_compute(meroctl: str) -> bool:
    if meroctl not in _KNOWS_CLOUD_COMPUTE:
        probe = subprocess.run([meroctl, "cloud", "compute", "--help"], capture_output=True, timeout=30)
        _KNOWS_CLOUD_COMPUTE[meroctl] = probe.returncode == 0
    return _KNOWS_CLOUD_COMPUTE[meroctl]


def spelled_for(meroctl: str, args) -> list[str]:
    args = [str(a) for a in args]
    if args[:2] == ["cloud", "compute"] and not knows_cloud_compute(meroctl):
        args = args[2:]
    if not knows_org(meroctl):
        args = [_OLD_TOP.get(a, a) if i == 0 else _OLD_SUB.get(a, a) if i == 1 else a
                for i, a in enumerate(args)]
        args = [_OLD_FLAG.get(a, a) for a in args]
    if knows_instance(meroctl):
        return args
    old = ["context" if (i == 0 and a == "instance") else a for i, a in enumerate(args)]
    return ["--context" if a == "--instance" else a for a in old]


def b64url(b: bytes) -> str:
    return base64.urlsafe_b64encode(b).rstrip(b"=").decode()


def items(resp, old_key):
    """A list route's rows: `items` on this tree, `old_key` on a released node."""
    return resp["items"] if "items" in resp else resp[old_key]


def run_apps(run, state):
    """The apps of an upgrade run that are `done`, `failed` or `pending`: its `items` here, its lists on a released node."""
    if "items" in run:
        return [i["app"] for i in run["items"] if i["status"] == state]
    done, failed = run.get("done") or [], list(run.get("failed") or {})
    return {"done": done, "failed": failed}.get(state) or [a for a in run["apps"] if a not in done + failed]


def run_targets(run):
    """An upgrade run's unit targets by app: its items' `target` here, its `targets` map on a released node."""
    if "items" in run:
        return {i["app"]: i["target"] for i in run["items"] if "target" in i}
    return run.get("targets") or {}


def next_page(page, old_param):
    """The query part that fetches the page after `page` (`cursor=` here, `old_param=` on a released node), or None."""
    nxt = page.get("next")
    return None if nxt is None else f"{'cursor' if 'items' in page else old_param}={nxt}"


def dev_storage_key(cluster: str) -> bytes:
    # crates/node/src/main.rs: sha256("calimero-dev-storage-key|{cluster}")
    return hashlib.sha256(f"calimero-dev-storage-key|{cluster}".encode()).digest()


def cluster_secret(cluster: str) -> str:
    # crates/node/src/node.rs Node::start: HMAC-SHA256(storage_key, "calimero.cluster.v1|{cluster}")
    mac = hmac.new(dev_storage_key(cluster), f"calimero.cluster.v1|{cluster}".encode(), hashlib.sha256)
    return b64url(mac.digest())


class HttpError(Exception):
    def __init__(self, status, body):
        super().__init__(f"{status}: {body}")
        self.status = status
        self.body = body


def http(method: str, url: str, body=None, headers=None, timeout=30.0):
    data = None if body is None else json.dumps(body).encode()
    req = urllib.request.Request(url, data=data, method=method)
    req.add_header("content-type", "application/json")
    for k, v in (headers or {}).items():
        req.add_header(k, v)
    try:
        with urllib.request.urlopen(req, timeout=timeout) as r:
            raw = r.read()
            return json.loads(raw) if raw else None
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            b = json.loads(raw)
        except Exception:
            b = raw.decode(errors="replace")
        raise HttpError(e.code, b) from None


_LIVE: set = set()


def stop_all():
    """Kills every node any Cluster of this process started (also run at exit and on a signal)."""
    for cluster in list(_LIVE):
        cluster.stop()
    _LIVE.clear()


def _on_signal(signum, _frame):
    stop_all()
    raise SystemExit(128 + signum)


atexit.register(stop_all)
signal.signal(signal.SIGTERM, _on_signal)
signal.signal(signal.SIGINT, _on_signal)
signal.signal(signal.SIGHUP, _on_signal)


def mpk_coords(mpk: bytes) -> tuple[str, str]:
    """`(package, appVersion)` from a `.mpk`'s top-level `manifest.json`."""
    with tarfile.open(fileobj=io.BytesIO(gzip.decompress(mpk))) as tar:
        for member in tar.getmembers():
            if member.name.lstrip("./") == "manifest.json":
                f = tar.extractfile(member)
                manifest = json.load(f) if f else {}
                return str(manifest["package"]), str(manifest["appVersion"])
    raise ValueError("not a .mpk: no manifest.json")


class _QuietHandler(SimpleHTTPRequestHandler):
    def log_message(self, *args):
        pass


class _RegistryServer(ThreadingHTTPServer):
    request_queue_size = 128  # a full backlog of the default 5 stalls a node's fetch past its connect timeout


class PackageRegistry:
    """A package registry on 127.0.0.1 (an ephemeral port), laid out as the real one:
    `artifacts/{package}/{version}/{package}-{version}.mpk`. Nodes started with its
    `url` (`--registry-url`) install from it, and fetch the releases they run."""

    def __init__(self, root: Path):
        self.root = Path(root)
        (self.root / "artifacts").mkdir(parents=True, exist_ok=True)
        handler = partial(_QuietHandler, directory=str(self.root))
        self.server = _RegistryServer(("127.0.0.1", 0), handler)
        self.url = f"http://127.0.0.1:{self.server.server_address[1]}/"
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def publish(self, mpk_path) -> tuple[str, str]:
        mpk = Path(mpk_path).read_bytes()
        package, version = mpk_coords(mpk)
        d = self.root / "artifacts" / package / version
        d.mkdir(parents=True, exist_ok=True)
        # Cases publish at once, some the same package: written aside and renamed into place, so the
        # registry never serves a file half written.
        dest = d / f"{package}-{version}.mpk"
        tmp = d / f".{dest.name}.{os.getpid()}.{threading.get_ident()}"
        tmp.write_bytes(mpk)
        os.replace(tmp, dest)
        return package, version

    def stop(self):
        self.server.shutdown()
        self.server.server_close()


class Cluster:
    def __init__(self, workdir: Path, base_port: int = 7600, n: int = 3, cluster: str = "rv2raft", log=True,
                 binary: str | None = None, registry: PackageRegistry | None = None):
        self.workdir = Path(workdir)
        self.base_port = base_port
        self.n = n
        self.cluster = cluster
        self.ops_token = "opsrv2raft" + "0" * 22
        self.procs: dict[int, subprocess.Popen | None] = {i: None for i in self.ids}
        self.paused: set[int] = set()
        self.log = log
        self.secret = cluster_secret(cluster)
        self.node_env: dict[int, dict] = {}
        self.node_args: dict[int, list[str]] = {}  # flags of one node alone, from its next start
        self.jobs: set[int] = set()  # those that are job nodes
        #: The merod each node starts with; `restart(i, binary)` changes one.
        self.binaries: dict[int, str] = {i: binary or MEROD for i in self.ids}
        self.registry = registry

    @property
    def ids(self):
        return list(range(1, self.n + 1))

    def url(self, i):
        return f"http://127.0.0.1:{self.base_port + i}/"

    def dir(self, i):
        return self.workdir / f"node{i}"

    def backup_dir(self, i):
        """Each node's own: in one they shared, a node would judge the backups another writes meanwhile."""
        return self.workdir / "backups" / f"node{i}"

    def args(self, i):
        peers = ",".join(f"{j}={self.url(j)}" for j in self.ids)
        a = [self.binaries[i], "run", "--node-id", str(i), "--listen", f"127.0.0.1:{self.base_port + i}",
             "--public-url", self.url(i), "--data-dir", str(self.dir(i)), "--peers", peers,
             "--cluster", self.cluster, "--dev", "--origins", ORIGIN, "--ops-token", self.ops_token,
             "--backup-dir", str(self.backup_dir(i))]
        if self.registry is not None:
            a += ["--registry-url", self.registry.url]
        if i == 1:
            a.append("--bootstrap")
        return a + self.node_args.get(i, [])

    def start_node(self, i, wait=True):
        assert self.procs.get(i) is None
        self.dir(i).mkdir(parents=True, exist_ok=True)
        out = open(self.workdir / f"node{i}.log", "ab") if self.log else subprocess.DEVNULL
        env = dict(os.environ)
        # No program copies the backups away until a case writes this file.
        if i not in self.jobs:  # a job node holds no backups, and refuses to start with these
            env.update(MEROD_BACKUP_UPLOAD_STATE=str(self.workdir / "uploaded.json"),
                       MEROD_BACKUP_UPLOAD_URL="https://manager.test")
        env.update(self.node_env.get(i, {}))
        # Its own session: a signal to the runner's process group does not reach the node, and
        # stop_all (atexit, SIGINT, SIGTERM) kills every child the runner started.
        self.procs[i] = subprocess.Popen(self.args(i), stdout=out, stderr=out, env=env,
                                         start_new_session=True)
        _LIVE.add(self)
        if wait:
            self.wait_healthy(i)

    def start(self, timeout=60):
        for i in self.ids:
            self.start_node(i, wait=False)
        deadline = time.time() + timeout
        while time.time() < deadline:
            hs = [self.health(i) for i in self.ids]
            if all(hs) and all(h.get("systemLeader") for h in hs):
                time.sleep(1.5)
                return
            time.sleep(0.2)
        raise TimeoutError("cluster did not form")

    def kill(self, i):
        p = self.procs.get(i)
        if p is None:
            return
        try:
            p.send_signal(signal.SIGCONT)
        except ProcessLookupError:
            pass
        p.kill()
        p.wait()
        self.procs[i] = None
        self.paused.discard(i)

    def pause(self, i):
        p = self.procs.get(i)
        if p is not None:
            p.send_signal(signal.SIGSTOP)
            self.paused.add(i)

    def resume(self, i):
        p = self.procs.get(i)
        if p is not None:
            p.send_signal(signal.SIGCONT)
        self.paused.discard(i)

    def restart(self, i, binary=None, wait=True):
        """Kill node i and start it again on its data, on `binary` if given."""
        self.kill(i)
        if binary:
            self.binaries[i] = binary
        self.start_node(i, wait=wait)

    def stop(self):
        for i in self.ids:
            self.kill(i)

    def running(self):
        return [i for i, p in list(self.procs.items()) if p is not None and p.poll() is None]

    def health(self, i):
        try:
            return http("GET", self.url(i) + "health", timeout=1)
        except Exception:
            return None

    def wait_healthy(self, i, timeout=30):
        deadline = time.time() + timeout
        while time.time() < deadline:
            p = self.procs.get(i)
            if p is not None and p.poll() is not None:
                raise RuntimeError(f"node {i} exited {p.returncode}")
            if self.health(i):
                return
            time.sleep(0.2)
        raise TimeoutError(f"node {i} not healthy")

    def ops_status(self, i, timeout=2, cursor=None):
        query = f"?cursor={cursor}" if cursor else ""
        return http("GET", self.url(i) + "ops/status" + query, headers={"authorization": f"Bearer {self.ops_token}"}, timeout=timeout)

    def metrics(self, i):
        """Node i's `GET /ops/metrics`: each series, as it is written there, and its value."""
        req = urllib.request.Request(self.url(i) + "ops/metrics", headers={"authorization": f"Bearer {self.ops_token}"})
        with urllib.request.urlopen(req, timeout=10) as r:
            lines = r.read().decode().splitlines()
        return {series: float(value) for series, value in
                (line.rsplit(" ", 1) for line in lines if line and not line.startswith("#"))}

    def app_status(self, i, app):
        cursor = None
        while True:
            try:
                s = self.ops_status(i, cursor=cursor)
            except Exception:
                return None
            for g in items(s, "groups"):
                if g["app"] == app:
                    return g["status"]
            cursor = s.get("next")
            if cursor is None:
                return None

    def app_leader(self, app):
        """The node that claims leadership of the app group (highest term wins)."""
        best = None
        for i in self.running():
            if i in self.paused:
                continue
            st = self.app_status(i, app)
            if st and st.get("is_leader"):
                if best is None or st["term"] > best[1]:
                    best = (i, st["term"])
        return best[0] if best else None

    def raft_rpc(self, i, group, rpc, timeout=5):
        return http("POST", self.url(i) + "internal/raft", {"group": group, "rpc": rpc},
                    headers={"x-cluster-auth": self.secret}, timeout=timeout)

    # ---- CLI-driven setup (meroctl; its saved sessions under the run's own home)
    def cli(self, i, *args, env_extra=None, home=None):
        """meroctl against node i, as the account signed in under `home` (default
        `<workdir>/cfg`). A refusal raises CliError (`has(code)` looks for the node's code)."""
        env = dict(os.environ)
        env.pop("CALIMERO_API_KEY", None)
        env.update(env_extra or {})
        home = Path(home) if home else self.workdir / "cfg"
        home.mkdir(parents=True, exist_ok=True)
        out = subprocess.run([CLI, "--home", str(home), "--api", self.url(i),
                              "--allow-mock", *spelled_for(CLI, args)], env=env,
                             capture_output=True, text=True, timeout=120)
        if out.returncode != 0:
            raise CliError(args, out.stderr)
        return json.loads(out.stdout) if out.stdout.strip() else None


class CliError(RuntimeError):
    def __init__(self, args, stderr):
        super().__init__(f"cli {args}: {stderr}")
        self.stderr = stderr

    def has(self, code):
        return code in self.stderr


class Client:
    def __init__(self, cluster: Cluster, app: str, key: str):
        self.c = cluster
        self.app = app
        self.h = {"authorization": f"Bearer {key}"}

    def call(self, node, method, args, idem=None, timeout=30):
        body = {"method": method, "args": args}
        if idem:
            body["idempotencyKey"] = idem
        return http("POST", self.c.url(node) + f"apps/{self.app}/intents", body, self.h, timeout)

    def view(self, node, method, args, stale=False, timeout=30, min_index=0):
        body = {"method": method, "args": args}
        if stale:
            body["consistency"] = "stale"
        if min_index:
            body["minIndex"] = int(min_index)
        return http("POST", self.c.url(node) + f"apps/{self.app}/views", body, self.h, timeout)


def copy_dir(src: Path, dst: Path):
    if dst.exists():
        shutil.rmtree(dst)
    shutil.copytree(src, dst)
