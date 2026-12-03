"""Real-process end-to-end test of compute actions: 3 replicas and 2 job nodes, all `merod run`.

The app is built as two components (`app.wasm` and `compute.wasm`) and installed from a signed
package that carries both. Scenarios: happy path, a job node killed mid-run, restart determinism,
cancel, the three caps, an output the result method does not store, the quota, the job
nodes' logs showing only the compute component, and compute-redact end to end (an admin's
policy, a member's CSV, a job node killed mid-run, the published output downloaded through a grant the admin can
revoke). Forged finals, per-run key isolation and
the collection of unreferenced files after `BLOB_IDLE_MS` (an hour of entry time, which only an
in-process clock can pass) are proved by in-process tests that are run and quoted. Binaries from
`RV2_BIN_DIR` (default target/release); the compute fixture is built by that `meroctl app build`
and compute-redact's output is checked against `meroctl local compute run`, or the fixture is
taken from `COMPUTE_E2E_WASM` and `COMPUTE_E2E_COMPUTE_WASM` (both).
Work dir and logs: `COMPUTE_E2E_DIR` (default target/compute-e2e).
The operator's decisions (`/ops/nodes`, `/ops/quotas`) are signed with the key the nodes start with
(`--operator-key`), as the node tests' harness signs them.

    python3 -I crates/node/tests/fault/compute_e2e.py [--skip-cargo-tests]
"""

from __future__ import annotations

import argparse
import base64
import csv
import hashlib
import hmac
import io
import json
import os
import random
import re
import shutil
import subprocess
import sys
import time
import urllib.error
import urllib.parse
import urllib.request
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent))
from rv2 import BIN, MEROD, ORIGIN, ROOT, Client, Cluster, HttpError, PackageRegistry, http  # noqa: E402

BASE_PORT = 7660  # replicas 1-3, job nodes 4 and 5 (+ WORKFLOW_PORT_OFFSET); kv-soak holds 7650
PACKAGE = "com.calimero.compute-fixture"
VERSION = "1.0.0"
JOBS = (4, 5)
SMALL_MIB = 5
VIEW_BYTES = 100_000  # a small input, so the scenarios that only need a result stay quick
BIG_MIB = 40  # long enough to kill the job node mid-run
WAIT = 180
REDACT_PACKAGE = "com.calimero.compute-redact"
REDACT_ROWS = 150_000  # about 38 MB: a part runs for seconds, long enough to kill its job node
REDACT_PER_PART = 60_000  # three parts, so the pseudonyms must agree across parts
REDACT_SEED = 20260413  # the fake people are the same on every run
REDACT_SALT = "pepper"
REDACT_COLUMNS = {"name": "pseudonym", "email": "mask", "phone": "mask", "card": "mask", "ssn": "drop", "note": "scan"}
FIRST = ["Ana", "Ben", "Chen", "Dara", "Eli", "Fay", "Gus", "Hana", "Ivo", "Jin", "Kai", "Lena", "Mo", "Nia", "Omar", "Pia"]
LAST = ["Abel", "Brook", "Cruz", "Dunn", "Eze", "Fox", "Gray", "Hart", "Ito", "Jones", "Khan", "Lund", "Moss", "Nash", "Okoro"]
EMAIL = re.compile(r"[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}")
PHONE = re.compile(r"\+1 \d{3} \d{3} \d{4}|\(\d{3}\) \d{3}-\d{4}|\b\d{3}-\d{3}-\d{4}\b")
CARD = re.compile(r"\b\d{4} \d{4} \d{4} \d{4}\b")
ORG_QUOTA = 50_000_000_000  # the node's default maxFileBytesPerOrg, put back after the quota scenario
KILL_AFTER = 0.4  # seconds a part runs before its job node is killed
CANCEL_DEADLINE = 20  # the leader's wait for a job node to report a cancel
SETTLE = 12  # poll rounds after a resume, in seconds
UPLOAD_TRIES = 5  # FILES_UNAVAILABLE is retryable on an overloaded runner
PART_BYTES = 16 << 20  # the most one upload request carries
OPERATOR_SEED = "09" * 32  # the node tests' operator key (harness OPERATOR_SEED, [9; 32])
OPERATOR_PUBLIC = "fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618"  # its verify key
IN_PROCESS = [
    ("forged final", "it", "compute_runs::a_final_not_signed_by_the_assigned_job_node_changes_nothing"),
    ("key isolation", "it", "job_runs::a_job_node_takes_work_only_from_its_cluster_leader_with_its_runs_token_and_keys"),
    ("seed determinism", "it", "job_runs::a_run_streams_its_input_and_seals_its_output_and_a_second_node_writes_the_same_bytes"),
    ("kept output", "it", "compute_runs::an_output_the_result_method_stores_is_kept_past_the_idle_time_and_a_run_reads_it_back"),
    ("unkept output", "it", "compute_runs::an_output_the_result_method_does_not_store_is_collected_and_its_quota_released"),
    ("retired job node", "it", "job_nodes::a_job_node_on_a_retired_release_is_not_attested"),
]
RESULTS: list[tuple[str, bool]] = []


def say(msg=""):
    print(msg, flush=True)


def check(name, ok, before, after):
    say(f"  BEFORE: {before}")
    say(f"  AFTER:  {after}")
    say(f"{'PASS' if ok else 'FAIL'} {name}")
    RESULTS.append((name, bool(ok)))


class E2E(Cluster):
    """The replicas plus job nodes (ids 4 and 5), which are `merod run --job-node` processes."""

    identity = ""

    def args(self, i):
        if i <= self.n:
            return super().args(i) + ["--operator-key", OPERATOR_PUBLIC]
        return [MEROD, "run", "--job-node", "--node-id", str(i), "--listen", f"127.0.0.1:{self.base_port + i}",
                "--data-dir", str(self.dir(i)), "--cluster", self.cluster, "--dev",
                "--cluster-identity", self.identity]

    def start_job(self, i, identity):
        self.identity = identity
        self.procs[i] = None
        self.start_node(i)

    def stop(self):
        for i in list(self.procs):
            self.kill(i)

    def ops(self, i, path):
        return http("GET", self.url(i) + path, headers={"authorization": f"Bearer {self.ops_token}"})

    def ops_text(self, i, path):
        req = urllib.request.Request(self.url(i) + path, headers={"authorization": f"Bearer {self.ops_token}"})
        with urllib.request.urlopen(req, timeout=30) as r:
            return r.read().decode()

    def operate(self, *args):
        """An operator decision through meroctl, which signs it with the operator key when the node asks."""
        return self.cli(1, "--ops-token", self.ops_token, "--operator-key-file", str(self.workdir / "operator.key"),
                        "ops", *args)

    def job_load(self, i):
        return http("GET", self.url(i) + "job/load", timeout=5)


def build_components(wd):
    """The fixture's app and compute components, from one build (or the two env overrides)."""
    app, compute = os.environ.get("COMPUTE_E2E_WASM"), os.environ.get("COMPUTE_E2E_COMPUTE_WASM")
    if bool(app) != bool(compute):
        raise SystemExit("set both COMPUTE_E2E_WASM and COMPUTE_E2E_COMPUTE_WASM, or neither")
    if app:
        return Path(app), Path(compute)
    app, compute = wd / "app.wasm", wd / "compute.wasm"
    subprocess.run([str(BIN / "meroctl"), "app", "build", "apps/fixture-compute", "--out", str(app),
                    "--compute-out", str(compute), "--target-dir", str(wd / "build")], cwd=ROOT, check=True)
    return app, compute


def pack(wd, app, compute):
    """A signed package carrying both components, as a release ships them."""
    mpk = wd / f"{PACKAGE}-{VERSION}.mpk"
    subprocess.run([str(BIN / "meroctl"), "app", "pack", "--wasm", str(app), "--compute", str(compute),
                    "--package", PACKAGE, "--app-version", VERSION, "--out", str(mpk)], cwd=ROOT, check=True)
    return mpk


def cargo_tests():
    """The in-process tests for what needs a forger inside the cluster; also builds the fixture."""
    out = {}
    for label, target, name in IN_PROCESS:
        r = subprocess.run(["cargo", "test", "--release", "-p", "calimero-node", "--test", target, name,
                            "--", "--exact"], cwd=ROOT, capture_output=True, text=True,
                           env={**os.environ, "CARGO_INCREMENTAL": "0"})
        out[label] = (target, name, r.returncode == 0 and "1 passed" in r.stdout, r.stdout.strip().splitlines()[-3:])
    return out


def upload(cl, key, app, mib=0, length=0, data=None):
    """A sealed file of `data`, else of `mib` MiB (or `length` bytes): its blob id and plaintext SHA-256, as the answer gives them.
    One request up to one part, else an upload session of parts."""
    piece = bytes((i * 7 + 3) % 251 for i in range(1 << 20))
    data = data if data is not None else piece * mib if mib else piece[:length]
    base = cl.url(1) + f"apps/{app}/files"
    auth = {"authorization": f"Bearer {key}"}
    if len(data) <= PART_BYTES:
        answer = _send(lambda: _raw("POST", base, data, auth))
    else:
        u = http("POST", base + "/uploads", {"size": len(data)}, headers=auth)
        parts = f"{base}/uploads/{u['uploadId']}"
        step = u["partBytes"]
        for k in range(u["parts"]):
            _send(lambda: _raw("PUT", f"{parts}/parts/{k}", data[k * step:(k + 1) * step], auth))
        answer = _send(lambda: http("POST", parts + "/complete", {}, headers=auth, timeout=60))
    assert answer["sha256"] == hashlib.sha256(data).hexdigest(), answer
    return answer["id"], answer["sha256"]


def _raw(method, url, data, auth):
    req = urllib.request.Request(url, data=data, method=method,
                                 headers={**auth, "content-type": "application/octet-stream"})
    try:
        with urllib.request.urlopen(req, timeout=120) as r:
            return json.loads(r.read())
    except urllib.error.HTTPError as e:
        raw = e.read()
        try:
            body = json.loads(raw)
        except ValueError:
            body = raw.decode(errors="replace")
        raise HttpError(e.code, body) from None


def _send(request):
    """`request()`, sent again while the node answers `503 FILES_UNAVAILABLE` (a resent part or `complete` replays)."""
    for tries in range(1, UPLOAD_TRIES + 1):
        try:
            return request()
        except HttpError as e:
            unavailable = e.status == 503 and isinstance(e.body, dict) and e.body.get("error") == "FILES_UNAVAILABLE"
            if not unavailable or tries == UPLOAD_TRIES:
                raise RuntimeError(f"upload refused: {e.status} {str(e.body)[:300]!r}") from None
            time.sleep(1)


class Rig:
    def __init__(self, cl, app, key):
        self.cl, self.app, self.client = cl, app, Client(cl, app, key)

    def start(self, method, args):
        return self.client.call(1, method, args, timeout=60)["result"]

    def record(self, run):
        return http("GET", self.cl.url(1) + f"apps/{self.app}/runs/{run}", headers=self.client.h)

    def outcome(self, run):
        deadline = time.time() + WAIT
        while time.time() < deadline:
            r = self.client.view(1, "outcome", {"run": run})["result"]
            if r:
                return json.loads(r)
            time.sleep(0.5)
        raise TimeoutError(f"run {run} did not end: {self.record(run)}")

    def output_ids(self, run):
        return [o["id"] for o in (self.record(run).get("final") or {}).get("outputs", [])]

    def info(self, blob):
        return http("GET", self.cl.url(1) + f"apps/{self.app}/files/{blob}", headers=self.client.h)

    def until_final(self, run, timeout=WAIT):
        return self.until(f"run {run} final", lambda: self.record(run)["state"] in ("done", "failed", "cancelled"), timeout)

    def done(self):
        return int(self.client.view(1, "done", {})["result"])

    def until(self, what, pred, timeout=60):
        deadline = time.time() + timeout
        while time.time() < deadline:
            v = pred()
            if v:
                return v
            time.sleep(0.1)
        raise TimeoutError(what)

    def compute_series(self):
        leader = self.cl.app_leader(self.app) or 1
        text = self.cl.ops_text(leader, "ops/metrics")
        return [line for line in text.splitlines() if line.startswith(("calimero_app_compute_", "calimero_app_calls_total"))
                and (self.app in line) and ("compute" in line)]


def sha256_file(path):
    return hashlib.sha256(Path(path).read_bytes()).hexdigest()


def only_compute_reaches_job_nodes(cl, rig):
    say("\n== 10 a job node is only ever given the compute component")
    app, compute = rig.components["app"], rig.components["compute"]
    logs = {j: (cl.workdir / f"node{j}.log").read_text(errors="replace") for j in JOBS}
    prepared = {j: [line for line in text.splitlines() if "job node prepared a component" in line]
                for j, text in logs.items()}
    held = {j: sorted({h for h in (app, compute) if any(h in line for line in lines)}) for j, lines in prepared.items()}
    anywhere = [j for j, text in logs.items() if app in text]
    check("10 job nodes hold only the compute component",
          compute != app and any(compute in h for h in held.values()) and not anywhere
          and all(set(h) <= {compute} for h in held.values()),
          f"app component {app[:12]}, compute component {compute[:12]}",
          "; ".join(f"job node {j} prepared {[h[:12] for h in held[j]]} ({len(prepared[j])} log lines)" for j in JOBS)
          + f"; the app's hash appears in job logs of {anywhere or 'none'}")


def stuck_cancel(cl, rig):
    say("\n== 7 stuck cancel: the job node is frozen, the leader still ends the run")
    run = rig.start("startRun", {"method": "spin"})
    node = rig.until("assigned", lambda: (rig.record(run).get("attempts") or [{}])[0].get("node"))
    pid = cl.procs[node].pid
    cl.pause(node)
    before_results = rig.done()
    before = f"run {rig.record(run)['state']} on job node {node} (pid {pid}, SIGSTOP), results {before_results}"
    try:
        t0 = time.time()
        rig.client.call(1, "cancel", {"run": run})
        out = rig.outcome(run)
        took = time.time() - t0
    finally:
        cl.resume(node)
    results = rig.done()
    time.sleep(SETTLE)
    rec = rig.record(run)
    after_out = rig.outcome(run)
    check("7 stuck cancel", out["status"] == "cancelled" and took <= CANCEL_DEADLINE + 15
          and results == before_results + 1 and rec["state"] == "cancelled"
          and after_out == out and rig.done() == results,
          before,
          f"cancelled after {took:.1f}s (deadline {CANCEL_DEADLINE}s), fuel {out['fuel']}, results {results}; "
          f"{SETTLE}s after SIGCONT state {rec['state']}, results {rig.done()}, outcome unchanged {after_out == out}")


def unkept_output(cl, rig, in_process):
    say("\n== 8 an output the result method does not store")
    file8, _ = upload(cl, rig.client.h["authorization"][7:], rig.app, length=VIEW_BYTES)
    before_done = rig.done()
    run = rig.start("startUnkept", {"inputs": [file8]})
    rig.until_final(run)
    rec = rig.record(run)
    out = rig.output_ids(run)
    info = rig.info(out[0]) if out else {}
    check("8 unkept output is registered, then left to the blob lifecycle", rec["state"] == "done" and len(out) == 1
          and info.get("size") == VIEW_BYTES and rig.done() == before_done + 1,
          f"startUnkept on input {file8[:12]}, results {before_done}",
          f"state {rec['state']}, output {out[0][:12] if out else None} registered (size {info.get('size')}), "
          f"results {rig.done()}")
    for label in ("kept output", "unkept output"):
        t = in_process.get(label)
        if not t:
            say(f"  {label}: skipped (--skip-cargo-tests)")
            continue
        say("  BLOB_IDLE_MS is an hour of entry time, so the collection after it (bytes dropped on every")
        say("  replica, quota released) is proved by the in-process test named here:")
        say(f"  cargo test --release -p calimero-node --test {t[0]} {t[1]}: {'ok' if t[2] else 'FAILED'}")
        check(f"8 {label} (in-process)", t[2], t[1], "; ".join(t[3][-2:]))


def quota(cl, rig):
    say("\n== 9 quota: an output that would pass the organization's file quota")
    key = rig.client.h["authorization"][7:]
    # The usage is read after the upload: a file is named by its bytes, so an input of bytes the
    # app already holds is that file, charged nothing new. The headroom left is below the output.
    file9, _ = upload(cl, key, rig.app, SMALL_MIB)
    used = sum(http("GET", cl.url(1) + "auth/usage", headers=rig.client.h)["fileBytes"].values())
    cap = used + (1 << 20)
    cl.operate("set-quotas", json.dumps({"maxFileBytesPerOrg": cap}))
    run = rig.start("startDigest", {"inputs": [file9]})
    out = rig.outcome(run)
    check("9 quota", out["status"] == "failed" and out["reason"] == "quota" and out["outputs"] == 0,
          f"input uploaded, {used} bytes charged, quota {cap}, digest started",
          f"status {out['status']} reason {out['reason']} outputs {out['outputs']}")
    cl.operate("set-quotas", json.dumps({"maxFileBytesPerOrg": ORG_QUOTA}))


def fake_people(seed, rows):
    """`rows` CSV records of invented people, from a fixed seed: the same bytes on every run."""
    rng = random.Random(seed)
    names = [f"{rng.choice(FIRST)} {rng.choice(LAST)}" for _ in range(300)]
    for i in range(rows):
        name = rng.choice(names)
        email = f"{name.lower().replace(' ', '.')}{rng.randrange(100)}@{rng.choice(['acme.com', 'mail.org', 'corp.example.net'])}"
        phone = rng.choice([f"+1 {rng.randrange(200, 999)} {rng.randrange(200, 999)} {rng.randrange(1000, 9999)}",
                            f"({rng.randrange(200, 999)}) {rng.randrange(200, 999)}-{rng.randrange(1000, 9999)}",
                            f"{rng.randrange(200, 999)}-{rng.randrange(200, 999)}-{rng.randrange(1000, 9999)}"])
        card = " ".join(f"{rng.randrange(10000):04d}" for _ in range(4))
        ssn = f"{rng.randrange(100, 999)}-{rng.randrange(10, 99)}-{rng.randrange(1000, 9999)}"
        note = rng.choice([f"please reach me at {email}", f"call {phone} after 5", f"paid with card {card} today",
                           "no contact details", f"{name} asked for a refund, ping {email} or {phone}"])
        yield [str(i), name, email, phone, card, ssn, note + " lorem ipsum" * rng.randrange(8, 14)]


def people_csv(seed, rows):
    out = io.StringIO()
    writer = csv.writer(out, lineterminator="\n")
    writer.writerow(["id", "name", "email", "phone", "card", "ssn", "note"])
    writer.writerows(fake_people(seed, rows))
    return out.getvalue().encode()


def sign_up(cl, wd, name):
    """A person: a meroctl home with a file passkey, and the account's id."""
    home = wd / "accounts" / name
    passkey = home / "dev-passkey.json"
    cl.cli(1, "login", "--dev-passkey", str(passkey), "--name", name, "--origin", ORIGIN, home=home)
    return {"home": home, "passkey": passkey, "id": cl.cli(1, "whoami", home=home)["accountId"]}


def join_org(cl, owner, person, org, role):
    token = cl.cli(1, "raw", "post", f"orgs/{org}/invites", json.dumps({"role": role, "teams": []}),
                   "--dev-passkey", str(owner["passkey"]), home=owner["home"])["token"]
    cl.cli(1, "raw", "post", f"invites/{token}/redeem", "{}", home=person["home"])
    return cl.cli(1, "account", "api-key", "create", "--label", role, "--dev-passkey", str(person["passkey"]),
                  home=person["home"])["key"]


def refused_with(code, call):
    """Whether `call` is an app error named `code`."""
    try:
        call()
    except HttpError as e:
        return isinstance(e.body, dict) and e.body.get("details", {}).get("code") == code
    return False


def local_part(wd, compute, csv_path, policy, start, rows):
    """What `meroctl local compute run` makes of one part on this machine: its output bytes and cells redacted."""
    out = wd / f"local-{start}"
    args = wd / f"local-{start}.json"
    args.write_text(json.dumps({"policy": policy, "job": "local", "start": start, "rows": rows}))
    shutil.rmtree(out, ignore_errors=True)
    run = subprocess.run([str(BIN / "meroctl"), "local", "compute", "run", str(compute), "--method", "redact", "--args", f"@{args}",
                          "--input", str(csv_path), "--out", str(out)], capture_output=True, text=True, check=True)
    result = json.loads(base64.b64decode(re.search(r"result \(base64\): (\S+)", run.stdout).group(1)))
    return (out / "output-0").read_bytes(), int(result["cells"])  # a decimal string: exact past 2^53


def download(cl, app, blob, grant=None, key=None):
    """A published blob through its grant, with no session; `key` signs in instead, as any caller."""
    url = cl.url(1) + f"apps/{app}/blobs/{blob}" + (f"?grant={urllib.parse.quote(grant)}" if grant else "")
    req = urllib.request.Request(url, headers={"authorization": f"Bearer {key}"} if key else {})
    with urllib.request.urlopen(req, timeout=120) as r:
        return r.read()


def status_of(call):
    """The HTTP status `call` is refused with, or 200."""
    try:
        call()
    except urllib.error.HTTPError as e:
        return e.code
    return 200


def killed_mid_run(cl, member, app):
    """Kills the job node of the first `redact` run seen running, `KILL_AFTER` seconds in: its run and node."""
    deadline = time.time() + WAIT
    while time.time() < deadline:
        runs = http("GET", cl.url(1) + f"apps/{app}/runs?limit=100", headers=member.h)["runs"]
        for r in runs:
            if r["method"] == "redact" and r["state"] == "running" and r["attempts"]:
                time.sleep(KILL_AFTER)
                run, node = r["run"], r["attempts"][0]["node"]
                if http("GET", cl.url(1) + f"apps/{app}/runs/{run}", headers=member.h)["state"] != "running":
                    raise RuntimeError(f"run {run} ended before its job node could be killed")
                cl.kill(node)
                return run, node
        time.sleep(0.05)
    raise TimeoutError("no redact run started")


def pseudonym(salt, value):
    return "P-" + hmac.new(salt.encode(), value.encode(), hashlib.sha256).hexdigest()[:12]


def redact_job(cl):
    say("\n== 11 compute-redact: an admin's policy, a member's CSV, a job node killed mid-run, a shared output")
    wd = cl.workdir
    for j in JOBS:
        if cl.procs.get(j) is None:
            cl.start_job(j, cl.identity)
    app_wasm, compute_wasm = wd / "redact-app.wasm", wd / "redact-compute.wasm"
    subprocess.run([str(BIN / "meroctl"), "app", "build", "apps/compute-redact", "--out", str(app_wasm), "--compute-out", str(compute_wasm),
                    "--target-dir", str(wd / "build-redact")], cwd=ROOT, check=True)
    mpk = wd / f"{REDACT_PACKAGE}-{VERSION}.mpk"
    subprocess.run([str(BIN / "meroctl"), "app", "pack", "--wasm", str(app_wasm), "--compute",
                    str(compute_wasm), "--package", REDACT_PACKAGE, "--app-version", VERSION, "--out", str(mpk)],
                   cwd=ROOT, check=True)
    package, version = cl.registry.publish(mpk)
    cl.cli(1, "app", "install", f"{package}@{version}")
    org = cl.cli(1, "org", "create", "Redact")["orgId"]
    app = cl.cli(1, "instance", "create", "--name", "redact", "--package", package, "--version", version,
                 "--org", org)["appId"]
    owner = {"home": wd / "cfg", "passkey": wd / "dev-passkey.json"}
    admin, member, other = sign_up(cl, wd, "ada"), sign_up(cl, wd, "bob"), sign_up(cl, wd, "cyd")
    admin_client = Client(cl, app, join_org(cl, owner, admin, org, "admin"))
    member_key = join_org(cl, owner, member, org, "member")
    member_client = Client(cl, app, member_key)
    other_client = Client(cl, app, join_org(cl, owner, other, org, "member"))
    policy = {"salt": REDACT_SALT, "columns": REDACT_COLUMNS}
    refused = refused_with("AdminsOnly", lambda: member_client.call(1, "setPolicy", {"policy": policy}))
    admin_client.call(1, "setPolicy", {"policy": policy})

    data = people_csv(REDACT_SEED, REDACT_ROWS)
    csv_path = wd / "people.csv"
    csv_path.write_bytes(data)
    file, _ = upload(cl, member_key, app, data=data)
    not_theirs = refused_with("NotYourFile", lambda: other_client.call(1, "submit", {"file": file}))
    submit = member_client.call(1, "submit", {"file": file, "rowsPerPart": REDACT_PER_PART})
    job = submit["result"]
    killed_run, killed_node = killed_mid_run(cl, member_client, app)
    view = None
    deadline = time.time() + WAIT
    while time.time() < deadline:
        view = member_client.view(1, "job", {"id": job})["result"]
        if view["status"] in ("done", "failed"):
            break
        time.sleep(0.5)
    cl.start_job(killed_node, cl.identity)
    rec = http("GET", cl.url(1) + f"apps/{app}/runs/{killed_run}", headers=member_client.h)
    attempts = [a["node"] for a in rec["attempts"]]
    parts = len(view["parts"])
    check("11a job done after its job node was killed mid-run",
          view["status"] == "done" and rec["state"] == "done" and len(attempts) >= 2 and attempts[-1] != killed_node
          and int(view["totalRows"]) == REDACT_ROWS and int(view["rowsDone"]) == REDACT_ROWS and parts == 3
          and refused and not_theirs,
          f"{REDACT_ROWS} rows in {len(data)} bytes, parts of {REDACT_PER_PART}; admin set the policy, a member "
          f"was refused it: {refused}; another member was refused the uploader's file: {not_theirs}; "
          f"job node {killed_node} killed {KILL_AFTER}s into run {killed_run[:12]}",
          f"job {view['status']}, {view['rowsDone']}/{view['totalRows']} rows in {parts} parts; the killed run "
          f"{rec['state']} after attempts on nodes {attempts}")

    shared = member_client.call(1, "share", {"job": job})["result"]
    blobs = [p["published"] for p in shared["parts"]]
    texts, grants = [], []
    for i, blob in enumerate(blobs):
        grant = member_client.call(1, "link", {"job": job, "part": i, "ttlSecs": 600})["result"]
        grants.append(grant)
        texts.append(download(cl, app, blob, grant))
    refs = []
    for i in range(parts):
        start = i * REDACT_PER_PART
        refs.append(local_part(wd, compute_wasm, csv_path, policy, start, min(REDACT_PER_PART, REDACT_ROWS - start)))
    identical = [text == ref[0] for text, ref in zip(texts, refs)]
    check("11b published parts equal meroctl local compute run's output, retried part included", all(identical) and parts == len(refs),
          f"each part rerun locally with meroctl local compute run; part of the killed run among {parts}",
          f"parts byte-identical to the local runs: {identical}; sizes {[len(t) for t in texts]}")

    body = b"".join(texts).decode()
    leaks = [name for name, pattern in (("email", EMAIL), ("phone", PHONE), ("card", CARD)) if pattern.search(body)]
    rows = [r for t in texts for r in list(csv.reader(io.StringIO(t.decode())))[1:]]
    originals = list(fake_people(REDACT_SEED, REDACT_ROWS))
    tokens = {}
    stable = len(rows) == len(originals)
    for out, src in zip(rows, originals):
        stable = stable and tokens.setdefault(src[1], out[1]) == out[1] and out[1] == pseudonym(REDACT_SALT, src[1])
        stable = stable and out[5] == "" and out[2] != src[2] and out[3] != src[3] and out[4] != src[4]
    cells = sum(c for _, c in refs)
    check("11c no email, phone or card is left, pseudonyms are stable across rows and parts, counts match",
          not leaks and stable and len(set(tokens.values())) == len(tokens) and int(view["cellsRedacted"]) == cells,
          f"{len(originals)} source rows, {len(tokens)} distinct names, columns {REDACT_COLUMNS}",
          f"patterns left: {leaks or 'none'}; {len(rows)} rows out, {len(tokens)} pseudonyms each the HMAC of its name; "
          f"cells redacted {view['cellsRedacted']} (local runs {cells})")

    plain = status_of(lambda: download(cl, app, blobs[0], key=member_key))
    revoke = f"apps/{app}/blobs/{blobs[0]}/revoke"
    http("POST", cl.url(1) + revoke, {}, headers=admin_client.h)
    stale = status_of(lambda: download(cl, app, blobs[0], grants[0]))
    fresh = member_client.call(1, "link", {"job": job, "part": 0, "ttlSecs": 600})["result"]
    again = download(cl, app, blobs[0], fresh) == texts[0]
    check("11d a published part downloads only through a grant, which the admin can revoke",
          plain == 404 and stale == 404 and again,
          "a signed-in member's plain download, then the admin revokes part 0 and its old grant is used",
          f"plain download {plain}, revoked grant {stale}, a new grant gives the same bytes: {again}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--skip-cargo-tests", action="store_true")
    ap.add_argument("--workdir", default=os.environ.get("COMPUTE_E2E_DIR", str(ROOT / "target" / "compute-e2e")))
    args = ap.parse_args()
    offset = int(os.environ.get("WORKFLOW_PORT_OFFSET", "0"))
    wd = Path(args.workdir)
    shutil.rmtree(wd, ignore_errors=True)
    wd.mkdir(parents=True)
    in_process = {} if args.skip_cargo_tests else cargo_tests()
    app_wasm, compute_wasm = build_components(wd)
    mpk = pack(wd, app_wasm, compute_wasm)
    registry = PackageRegistry(wd / "registry")
    cl = E2E(wd, base_port=BASE_PORT + offset, cluster="computee2e", registry=registry)
    try:
        cl.start()
        (wd / "cfg").mkdir(parents=True, exist_ok=True)
        (wd / "operator.key").write_text(OPERATOR_SEED)
        cl.cli(1, "login", "--dev-passkey", str(wd / "dev-passkey.json"), "--name", "owner", "--origin", ORIGIN)
        org = cl.cli(1, "org", "create", "Acme")["orgId"]
        package, version = registry.publish(mpk)
        cl.cli(1, "app", "install", f"{package}@{version}")
        app = cl.cli(1, "instance", "create", "--name", "compute", "--package", package, "--version", version,
                     "--org", org)["appId"]
        key = cl.cli(1, "account", "api-key", "create", "--label", "compute-e2e",
                      "--dev-passkey", str(wd / "dev-passkey.json"))["key"]
        identity = cl.ops(1, "ops/cluster")["identity"]
        for j in JOBS:
            cl.start_job(j, identity)
            cl.operate("add-node", str(j), cl.url(j), "--role", "job")
        time.sleep(3)
        rig = Rig(cl, app, key)
        rig.components = {"app": sha256_file(app_wasm), "compute": sha256_file(compute_wasm)}
        scenarios(cl, rig, in_process)
    finally:
        cl.stop()
        registry.stop()
        say("\nSUMMARY")
        for name, ok in RESULTS:
            say(f"  {'PASS' if ok else 'FAIL'} {name}")
    if not RESULTS or not all(ok for _, ok in RESULTS):
        raise SystemExit(1)


def scenarios(cl, rig, in_process):
    say("\n== 1 happy path: 5 MiB input, digest on a job node")
    file1, plain_sha = upload(cl, rig.client.h["authorization"][7:], rig.app, SMALL_MIB)
    before = {"done": rig.done(), "series": len(rig.compute_series())}
    run = rig.start("startDigest", {"inputs": [file1]})
    out1 = rig.outcome(run)
    rec = rig.record(run)
    say(f"  run record: {json.dumps(rec)[:600]}")
    # Every node settles what it owes the meter on its next round of run driving after the final
    # applies, so the series can trail the outcome by a poll.
    try:
        series = rig.until("compute series", rig.compute_series, timeout=30)
    except TimeoutError:
        series = []
    for line in series:
        say(f"  series: {line}")
    check("1 happy path", out1["status"] == "done" and out1.get("sha256") and out1["outputs"] == 1
          and rec["state"] == "done" and rig.done() == 1 and series,
          f"results recorded {before['done']}, input sha256 {plain_sha[:16]}",
          f"status {out1['status']} attempt {out1['attempt']} output sha256 {out1.get('sha256')} results {rig.done()}")

    say("\n== 1b a run reads a kept output back")
    small, _ = upload(cl, rig.client.h["authorization"][7:], rig.app, length=VIEW_BYTES)
    run_b = rig.start("startDigest", {"inputs": [small]})
    out_b = rig.outcome(run_b)
    kept = rig.output_ids(run_b)
    again = rig.start("startDigest", {"inputs": kept}) if kept else None
    out_again = rig.outcome(again) if again else {}
    check("1b kept output read back by a run", out_b["status"] == "done" and out_again.get("status") == "done"
          and out_again.get("outputs") == 1,
          f"{VIEW_BYTES} byte input, result method stores the output's BlobRef",
          f"output {kept[0][:12] if kept else None} taken as the input of a second run, "
          f"status {out_again.get('status')}, output sha256 {str(out_again.get('sha256'))[:16]}")

    say("\n== 2 kill the assigned job node mid-run")
    big, _ = upload(cl, rig.client.h["authorization"][7:], rig.app, BIG_MIB)
    done0 = rig.done()
    run2 = rig.start("startDigest", {"inputs": [big]})
    rig.until("attempt assigned", lambda: rig.record(run2).get("attempts"))
    first = rig.record(run2)["attempts"][0]["node"]
    before = f"attempt 1 on job node {first} (pid {cl.procs[first].pid}), results {rig.done()}"
    cl.kill(first)
    out2 = rig.outcome(run2)
    rec2 = rig.record(run2)
    nodes = [a["node"] for a in rec2["attempts"]]
    check("2 kill assigned job node", out2["status"] == "done" and len(nodes) == 2 and nodes[1] != first
          and rig.done() == done0 + 1, before,
          f"attempts on nodes {nodes}, status {out2['status']}, results {rig.done()} (one new)")

    say("\n== 3 restart determinism")
    say("  digest XORs a keystream seeded per run (noise_seed of the app file key and the run id), so two")
    say("  run ids never produce equal bytes and the sha256 of scenario 2 is not comparable to scenario 1.")
    say("  The restart-with-the-same-seed property is proved in process by the test named here:")
    t = in_process.get("seed determinism")
    if t:
        say(f"  cargo test --release -p calimero-node --test {t[0]} {t[1]}: {'ok' if t[2] else 'FAILED'}")
        check("3 byte-identical restart (in-process)", t[2], "two job nodes, one assignment", "; ".join(t[3][-2:]))
    else:
        say("  (skipped: --skip-cargo-tests)")

    say("\n== 4 cancel")
    run4 = rig.start("startRun", {"method": "spin"})
    node4 = rig.until("assigned", lambda: (rig.record(run4).get("attempts") or [{}])[0].get("node"))
    before = f"run on job node {node4}, load {cl.job_load(node4)}"
    rig.client.call(1, "cancel", {"run": run4})
    out4 = rig.outcome(run4)
    load = rig.until("load 0", lambda: cl.job_load(node4)["running"] == 0 or None, timeout=30) if cl.job_load(node4)["running"] else True
    check("4 cancel", out4["status"] == "cancelled" and out4["fuel"] != "0" and load, before,
          f"status {out4['status']} fuel {out4['fuel']} load {cl.job_load(node4)}")

    say("\n== 5 caps")
    # A wall clock that ran out ends the run timeout on its first attempt, charged what its job node
    # signed and never retried: CA25 in
    # https://calimero-network.github.io/core/protocol/compute-actions/#decisions
    for method, reason, attempts in (("spin", "timeout", 1), ("hog", "memory", None), ("burn", "fuel", None)):
        r = rig.start("startRun", {"method": method})
        o = rig.outcome(r)
        made = len(rig.record(r).get("attempts") or [])
        check(f"5 cap {method}",
              o["status"] == "failed" and o["reason"] == reason and o["outputs"] == 0 and attempts in (None, made),
              f"{method} started", f"status {o['status']} reason {o['reason']} outputs {o['outputs']} attempts {made}")

    say("\n== 6 forged final, unassigned-node decryption and a retired job node (in-process: a forger or a")
    say("  release the operator retired must sit inside the cluster)")
    for label in ("forged final", "key isolation", "retired job node"):
        t = in_process.get(label)
        if not t:
            say(f"  {label}: skipped (--skip-cargo-tests)")
            continue
        say(f"  cargo test --release -p calimero-node --test {t[0]} {t[1]}: {'ok' if t[2] else 'FAILED'}")
        check(f"6 {label} (in-process)", t[2], t[1], "; ".join(t[3][-2:]))

    stuck_cancel(cl, rig)
    unkept_output(cl, rig, in_process)
    quota(cl, rig)
    redact_job(cl)
    only_compute_reaches_job_nodes(cl, rig)


if __name__ == "__main__":
    main()
