"""The uploads of a cluster's backups, on one machine: the real upload program and a stand-in for its bucket.

A node image runs mero-tee's `calimero-backup-upload.py` beside merod. `Uploads` runs that program, at a pinned
commit and unchanged, one for each node; only where its HTTPS connections go is replaced. `Bucket` answers as mdma
(which gives the links) and the object store do, and keeps the tars. `unpack` makes of them the directory a new
cluster is founded from, by the rules of the runbook
([Found a cluster again](https://calimero-network.github.io/core/operate/runbooks/#found-a-cluster-again-from-its-backups)).
"""

from __future__ import annotations

import base64
import hashlib
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tarfile
import threading
import time
import urllib.request
from collections import Counter
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

PROGRAM_COMMIT = "c45e6389ae9c72bda5fa849ac4b67265a120bdbf"  # mero-tee v2.3.177
PROGRAM_SHA256 = "2597c9874bfc20cc90a188d5f3497ff851de60ebecb98917aee057241eaa230e"
PROGRAM_URL = ("https://raw.githubusercontent.com/calimero-network/mero-tee/{}/"
               "mero-tee/ansible/roles/merotee/files/calimero-backup-upload.py")
KEPT_S = 45 * 86_400  # the bucket deletes an object this long after its upload or its last renewal
STEP_S = 43_200  # of the clock, at each pass of a program that is run ahead
# Runs the program as it is, but for where its connections go. Given a third argument, its clock goes on by
# STEP_S where it would rest between two passes, until it is that many seconds ahead.
RUN = f"""import http.client, runpy, sys, time
if len(sys.argv) > 3:
    ahead, until, sleep, now, now_ns = 0, int(sys.argv[3]), time.sleep, time.time, time.time_ns
    def rest(seconds):
        global ahead
        if seconds < 1:  # it reads a file no faster than allowed
            return sleep(seconds)
        if ahead >= until:
            sys.exit()
        ahead += {STEP_S}
    time.sleep, time.time, time.time_ns = rest, lambda: now() + ahead, lambda: now_ns() + ahead * 10**9
port = int(sys.argv[1])
http.client.HTTPSConnection = lambda _host, _port, timeout: http.client.HTTPConnection("127.0.0.1", port, timeout=timeout)
runpy.run_path(sys.argv[2], run_name="__main__")
"""


def program(cache: Path) -> Path:
    """The upload program at its pinned commit, downloaded once."""
    path = Path(cache) / f"calimero-backup-upload-{PROGRAM_COMMIT[:12]}.py"
    if not path.exists():
        with urllib.request.urlopen(PROGRAM_URL.format(PROGRAM_COMMIT), timeout=60) as r:
            data = r.read()
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
    got = hashlib.sha256(path.read_bytes()).hexdigest()
    if got != PROGRAM_SHA256:
        raise RuntimeError(f"{path} has checksum {got}, not the pinned {PROGRAM_SHA256}")
    return path


class Bucket:
    """Keeps what the nodes of `keys` ({public key: node}) upload, one file for each object."""

    def __init__(self, root: Path, keys: dict[str, int]):
        self.root, self.keys = Path(root), keys
        self.objects: list[tuple[float, int, str, int]] = []  # (when, node, name, bytes), in the order they came
        self.refused: list[str] = []
        self.errors: set[str] = set()  # what the programs reported
        self._now: dict[int, float] = {}  # by each node's clock
        self._until: dict[str, float] = {}  # when an object goes
        self._lock = threading.Lock()
        bucket = self

        class Handler(BaseHTTPRequestHandler):
            def log_message(self, *_):
                pass

            def do_POST(self):  # noqa: N802 -- http.server's name
                body = self.rfile.read(int(self.headers["Content-Length"]))
                node = bucket.keys.get(self.headers["X-Node-Key"])
                self._answer(*(bucket._asked(node, self.path.rsplit("/", 1)[1], json.loads(body)) if node else (401, {})))

            def do_PUT(self):  # noqa: N802
                size = int(self.headers["Content-Length"])
                self._answer(*bucket._put(self.path.split("?")[0].removeprefix("/bucket/"), self.rfile.read(size),
                                          size, self.headers["Content-MD5"]))

            def _answer(self, status, body, headers=()):
                data = json.dumps(body).encode()
                self.send_response(status)
                for k, v in (*headers, ("Content-Length", str(len(data)))):
                    self.send_header(k, v)
                self.end_headers()
                self.wfile.write(data)

        self.server = ThreadingHTTPServer(("127.0.0.1", 0), Handler)
        self.port = self.server.server_port
        threading.Thread(target=self.server.serve_forever, daemon=True).start()

    def _asked(self, node, step, said):
        """mdma's answers: a link for one object, which of the tars to keep are gone, what is uploaded."""
        now = self._now[node] = said["issuedAt"] / 1000
        self._expire(node)
        if step == "uploads":
            kind = "parts/" if said["parts"] else ""
            name = f"nodes/{node}/{kind}{time.strftime('%Y-%m-%d', time.gmtime(now))}/{said['sha256']}.tar"
            return 200, {"object": name, "url": f"https://storage.googleapis.com/bucket/{name}?signed=1"}
        if step == "renew":
            kept = [n for n in said["objects"] if (self.root / n).is_file()]
            self._until.update(dict.fromkeys(kept, now + KEPT_S))
            return 200, {"gone": [n for n in said["objects"] if n not in kept], "failed": []}
        if said.get("error"):
            self.errors.add(said["error"])
        sent = said["uploaded"]
        file = sent and self.root / sent["object"]
        return 200, {"confirmed": bool(file) and file.is_file() and file.stat().st_size == sent["size"],
                     "bucket": "bucket"}

    def _expire(self, node):
        with self._lock:
            old = {o for o in self.objects if o[1] == node and self._until[o[2]] <= self._now[node]}
            for _, _, name, _ in old:
                (self.root / name).unlink()
            self.objects = [o for o in self.objects if o not in old]

    def _put(self, name, body, size, md5):
        got = base64.b64encode(hashlib.md5(body, usedforsecurity=False).digest()).decode()
        if len(body) != size or got != md5:
            self.refused.append(name)
            return 400, {}
        file = self.root / name
        with self._lock:
            if file.exists():
                return 412, {}
            file.parent.mkdir(parents=True, exist_ok=True)
            aside = file.with_suffix(".part")
            aside.write_bytes(body)
            aside.replace(file)
            node = int(name.split("/")[1])
            self._until[name] = self._now[node] + KEPT_S
            self.objects.append((time.time(), node, name, size))
        return 200, {}, (("x-goog-hash", f"crc32c=AAAAAA==,md5={md5}"), ("x-goog-stored-content-length", str(size)))

    def names(self) -> set[str]:
        """Every file in a tar of the bucket."""
        found = set()
        for _, _, name, _ in list(self.objects):
            with tarfile.open(self.root / name) as tar:
                found.update(tar.getnames())
        return found


class Uploads:
    """The upload program beside each node of `fleet`, and the bucket they upload to."""

    def __init__(self, fleet, workdir: Path, cache: Path):
        self.fleet, self.workdir, self.program = fleet, Path(workdir), program(cache)
        self.procs: dict[int, subprocess.Popen] = {}
        keys = {}
        for i in fleet.ids:
            self.dir(i).mkdir(parents=True)
            key = self.dir(i) / "key.pem"
            subprocess.run(["openssl", "ecparam", "-name", "prime256v1", "-genkey", "-noout", "-out", str(key)], check=True)
            der = subprocess.run(["openssl", "pkey", "-in", str(key), "-pubout", "-outform", "DER"], check=True,
                                 capture_output=True).stdout
            keys[base64.b64encode(der).decode()] = i
        self.bucket = Bucket(self.workdir / "bucket", keys)

    def dir(self, i) -> Path:
        return self.workdir / f"uploader{i}"

    def state(self, i) -> Path:
        """What the program tells merod it has uploaded (`--backup-upload-state`)."""
        return self.dir(i) / "state.json"

    def start(self, ahead=None):
        """Starts the programs; with `ahead`, each ends once its clock is that many seconds ahead."""
        for i in self.fleet.ids:
            d = self.dir(i)
            env = {"PATH": os.environ["PATH"], "BACKUP_DIR": str(self.fleet.backup_dir(i)), "NODE_KEY_FILE": str(d / "key.pem"),
                   "BACKUP_UPLOAD_URL": "https://manager.test", "STATE_FILE": str(self.state(i))}
            with open(d / "log", "ab") as log:
                self.procs[i] = subprocess.Popen([sys.executable, "-I", "-c", RUN, str(self.bucket.port), str(self.program),
                                                  *([] if ahead is None else [str(ahead)])],
                                                 env=env, stdout=log, stderr=log)

    def stop(self):
        for p in self.procs.values():
            p.kill()
            p.wait()

    def later(self, days):
        """Lets `days` go by for the stopped programs and the bucket, over directories nothing writes to any more."""
        self.bucket.errors.clear()  # of a pass before merod made its directory
        self.start(days * 86_400)
        for i, p in self.procs.items():
            if p.wait(600):
                raise RuntimeError(f"node {i}'s program ended with {p.returncode}: {self.dir(i) / 'log'}")

    def waiting(self) -> list[str]:
        """The finished backup files that a node's program has not uploaded yet."""
        left = []
        for i in self.fleet.ids:
            root = self.fleet.backup_dir(i)
            try:
                done = set(json.loads(self.state(i).read_text())["done"])
                with sqlite3.connect(f"file:{self.dir(i) / 'parts.db'}?mode=ro", uri=True) as db:
                    done |= {path for (path,) in db.execute("SELECT path FROM done WHERE tar IS NOT NULL")}
            except (OSError, sqlite3.Error) as e:
                return [f"node {i} has uploaded nothing: {type(e).__name__}"]
            for path in root.rglob("*"):
                name = str(path.relative_to(root))
                if path.is_file() and name not in done and not name.endswith(".tmp") and "/." not in f"/{name}":
                    left.append(f"node {i}: {name}")
        return left


def unpack(bucket: Bucket, out: Path, without_node=None) -> Path:
    """The directory to found a cluster from, of the bucket's tars alone.

    Each node's tars in the order they came, a later file over an earlier one, then the nodes together. Of the
    system group, and of each session and organization group, only the newest state stays, with its manifest."""
    out = Path(out)
    nodes = sorted({node for _, node, _, _ in bucket.objects} - {without_node})
    for _, node, name, _ in sorted(bucket.objects):
        if node in nodes:
            with tarfile.open(bucket.root / name) as tar:
                tar.extractall(out / f"node{node}", filter="data")
    merged = out / "all"
    for node in nodes:
        shutil.copytree(out / f"node{node}", merged, dirs_exist_ok=True)
        shutil.rmtree(out / f"node{node}")
    for group in merged.iterdir():
        if group.name == "system" or group.name.startswith(("session-", "tenant-")):
            for old in sorted(group.glob("*.snap"))[:-1]:
                old.unlink()
                old.with_name(f"{old.name}.manifest").unlink(missing_ok=True)
    return merged


def bytes_by_kind(bucket: Bucket) -> Counter:
    """The bytes in the bucket by what they are: packs, full copies of apps, file bytes, the control groups' states."""
    found = Counter()
    for _, _, name, _ in bucket.objects:
        with tarfile.open(bucket.root / name) as tar:
            for m in tar:
                top = m.name.split("/")[0]
                control = top in ("system", "cluster-key", "code") or top.startswith(("session-", "tenant-"))
                kind = "packs" if top == "pieces" else "control" if control else "files" if "/segments/" in m.name else "copies"
                found[kind] += m.size
    return found
