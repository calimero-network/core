#!/usr/bin/env python3
"""Prove every per-app usage counter on a real cluster counts what it should, in one command.

    scripts/metering-e2e.py --api https://node.example [--home DIR] [--key FILE] [--org ORG] [--keep]
    scripts/metering-e2e.py --local            # starts 3 replicas and a job node of this tree's merod

Installs two apps from packages it builds and signs: fixture-kv (an app component) and the compute
fixture's compute-only app with its pipelines plus `capped` (one `spin` step, whose 2 s wall cap it
always hits). Then each check reads the `calimero_app_*` counters for that app's label only, summed
over every node, before and after one action, and compares the delta with what the action must cost
(observability.mdx, "Usage metering" and "Egress"):

 1. memory: a view that grows linear memory by 900 pages adds at least 900 pages x its CPU time to
    `calimero_app_wasm_memory_byte_seconds_total`, and more than twice what the same view growing
    nothing adds (bounds: the meter is peak x wall, and neither is visible outside the node);
 2. action: starting `explode` (an action that fails at once, so one attempt) counts exactly one
    `calimero_app_calls_total{kind="action"}`, adds CPU, and adds 3 runs to the usage book;
 3. a call that hits its limit (`spin`) is counted once: one run in the usage book, its CPU in the
    counter, and as a call only if its answer stood (a fuel-out does; a TIMEOUT counts in no kind).
    On a node's default call budget `spin` runs out of fuel (422 TRAP) long before the 2 s wall
    clock, so this proves the fuel-limit path; the TIMEOUT branch runs only on a node that slow;
 4. compute wall cap: a `spin` step ends the run timed out after exactly one attempt, the compute
    counters are charged it (one compute call, nothing unaccounted, CPU within the cap, fuel at
    least a loop's), and its compute CPU, GiB-second and fuel deltas equal the usage the run's
    signed receipt states (its job's signed `timeout` report), to the unit;
 5. compute exactness: a fan-out run's compute CPU, GiB-second and fuel deltas equal the sums of its
    signed receipt's step usages, and its compute calls the steps that ran;
 6-8. egress: a view answering ~50 KB, a 300 KB blob download and a request with a bad credential add
    exactly the body bytes the client received to `calimero_app_egress_bytes_total` under
    `via="api",status="2xx"`, `via="blobs",status="2xx"` and `via="api",status="4xx"`, and nothing
    elsewhere;
 9. outbound: SKIP unless the node reports `[outbound]` enabled (`GET /ops/status`); then an `enrich`
    action's request is counted and its sent body bytes are the same in both outbound families.
Each step prints PASS, FAIL or SKIP; a check that is a bound says so in its name, every other is
exact. The exit code is 1 if any step failed.

App requests go through `meroctl proxy` (one sealed session, plain HTTP on loopback), so the bytes
the script reads are the plaintext the node counted; the bad credential of check 8 is passed through
as given.

Credentials are meroctl's, as in pipeline-e2e.py: CALIMERO_API_KEY in the environment (never an
argument), or the session saved under `--home` by `meroctl login`; with an API key give `--max-cost`.
The cluster needs a job node and a publisher key it trusts for `--key`. Binaries come from
RV2_BIN_DIR (default target/release; `cargo build --release -p merod -p meroctl`).

Where the counters are read:
- `--local`: each replica's `GET /ops/metrics` with the local cluster's ops token.
- `--api` with CALIMERO_OPS_TOKEN in the environment: `meroctl ops metrics` against every replica
  `meroctl ops status` lists (or each `--node-url`), through meroctl's sealed channel
  (CALIMERO_TEE_PROFILES as for any meroctl command). Immediate, like `--local`.
- `--api` with `--metrics-url URL` instead: a Prometheus/VictoriaMetrics query endpoint (the base
  that `/api/v1/query` hangs off, e.g. `https://vm.example/select/0/prometheus`), with a bearer token
  from CALIMERO_METRICS_TOKEN if set. Each read is `sum by (kind, via, status, direction)` of one
  family for `app="<id>"`, so it sums every node scraped. Scrapes come about once a minute, so each
  snapshot waits `--scrape-wait` seconds (default 90) first: a full run takes about half an hour.
  A node restarted during the run resets its counters and makes that check wrong.
"""

from __future__ import annotations

import argparse
import importlib.util
import json
import os
import random
import re
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
from decimal import Decimal
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
_spec = importlib.util.spec_from_file_location("pipeline_e2e", ROOT / "scripts" / "pipeline-e2e.py")
pe = importlib.util.module_from_spec(_spec)
_spec.loader.exec_module(pe)
E2E, OPERATOR_SEED, ORIGIN, PackageRegistry, stop_all = pe.E2E, pe.OPERATOR_SEED, pe.ORIGIN, pe.PackageRegistry, pe.stop_all
BIN, CLI, step, need, say = pe.BIN, pe.CLI, pe.step, pe.need, pe.say

KV = ROOT / "apps" / "fixture-kv"
KV_PACKAGE = "com.calimero.metering-e2e-kv"
COMPUTE_PACKAGE = "com.calimero.metering-e2e-compute"
CAPPED = """apiVersion: compute.calimero.network/v1
kind: Pipeline
name: capped
steps:
  a: { method: spin }
"""
SPIN_WALL_SECS = 2  # fixture-compute's `spin`
DEADLINE_GRACE_SECS = 60  # a job report may come this long after the wall cap (component/runs.rs)
# Fuel a loop spends per CPU second, at the least: a wasm operator costs 1 and a core retires
# billions a second, so 1e8 is ten times under any real loop (a trivial method spends ~5e4 in all).
MIN_SPIN_FUEL_PER_CPU_SECOND = 100_000_000
PAGE = 65_536
PAGES = 900  # under the 1,024 pages a call may hold, with room for the module's own
BIG_VALUE = 50_000  # bytes of the value the egress view answers
BLOB_BYTES = 300_000  # several 64 KiB slices
BASE_PORT = 7690  # 7691-7694 locally, inside rv2's 7600-7699 range
JOB = 4
FAMILIES = (
    "calimero_app_calls_total",
    "calimero_app_wasm_cpu_seconds_total",
    "calimero_app_wasm_memory_byte_seconds_total",
    "calimero_app_compute_cpu_seconds_total",
    "calimero_app_compute_gib_seconds_total",
    "calimero_app_compute_fuel_total",
    "calimero_app_compute_unaccounted_attempts_total",
    "calimero_app_outbound_requests_total",
    "calimero_app_egress_bytes_total",
    "calimero_app_outbound_bytes_total",
)
SKIPPED: list[str] = []
LINE = re.compile(r'^(calimero_app_\w+)\{(.*)\}\s+(\S+)$')
LABEL = re.compile(r'(\w+)="((?:[^"\\]|\\.)*)"')


def skip(name, why):
    SKIPPED.append(name)
    say(f"SKIP {name}: {why}")


# ---- reading the counters


def parse(texts, app):
    """`{(family, ((label, value), ...)): Decimal}` for `app`'s counter series, summed over `texts`
    (one Prometheus text per node), labels other than app/org/developer kept. Decimal keeps the
    printed value exact: a compute counter prints micros / 1e6, which parses back to its micros."""
    out: dict = {}
    for text in texts:
        for line in text.splitlines():
            m = LINE.match(line)
            if not m or m.group(1) not in FAMILIES:
                continue
            labels = dict(LABEL.findall(m.group(2)))
            if labels.pop("app", None) != app:
                continue
            labels.pop("org", None)
            labels.pop("developer", None)
            key = (m.group(1), tuple(sorted(labels.items())))
            out[key] = out.get(key, Decimal(0)) + Decimal(m.group(3))
    return out


def total(snap, family, **match):
    return sum((v for (f, labels), v in snap.items()
                if f == family and all(dict(labels).get(k) == w for k, w in match.items())), Decimal(0))


def delta(before, after, family, **match):
    return total(after, family, **match) - total(before, family, **match)


def micros(seconds: Decimal) -> int:
    return int((seconds * 1_000_000).to_integral_value())


class NodeTexts:
    """Each node's metrics text, read at once (local ops token, or meroctl with CALIMERO_OPS_TOKEN)."""

    settle_secs = 1.0

    def __init__(self, read_all):
        self.read_all = read_all  # () -> list of (node, text)

    def snap(self, app):
        return parse([t for _, t in self.read_all()], app)

    def per_node(self, app, family, **match):
        return {n: total(parse([t], app), family, **match) for n, t in self.read_all()}

    def settle(self):
        time.sleep(self.settle_secs)


class Scraped:
    """A Prometheus/VictoriaMetrics query endpoint: what the last scrape of every node saw."""

    def __init__(self, url, token, wait):
        self.url, self.token, self.settle_secs = url.rstrip("/"), token, wait

    def query(self, q):
        req = urllib.request.Request(f"{self.url}/api/v1/query?" + urllib.parse.urlencode({"query": q}))
        if self.token:
            req.add_header("authorization", f"Bearer {self.token}")
        with urllib.request.urlopen(req, timeout=60) as r:
            body = json.loads(r.read())
        if body.get("status") != "success":
            raise RuntimeError(f"query {q}: {body}")
        return body["data"]["result"]

    def snap(self, app):
        out = {}
        for family in FAMILIES:
            for row in self.query(f'sum by (kind, via, status, direction) ({family}{{app="{app}"}})'):
                labels = tuple(sorted((k, v) for k, v in row["metric"].items() if k != "__name__"))
                out[(family, labels)] = Decimal(row["value"][1])
        return out

    def per_node(self, app, family, **match):
        return None  # a scrape's instance label is the collector's, not the node id

    def settle(self):
        time.sleep(self.settle_secs)


def settled(src, app, before, done, timeout):
    """A snapshot once `done(before, snap)` holds (a counter that settles after the answer, such as
    a compute run's, settled each round), then another after a pause: the one the check uses, so a
    count that arrives late, or twice, is seen."""
    deadline = time.time() + timeout
    while True:
        src.settle()
        after = src.snap(app)
        if done(before, after) or time.time() > deadline:
            break
    src.settle()
    return src.snap(app)


# ---- app requests through `meroctl proxy`


class Proxy:
    def __init__(self, ctl):
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            port = s.getsockname()[1]
        self.proc = subprocess.Popen(ctl.base + ["proxy", "--listen", f"127.0.0.1:{port}"],
                                     stdout=subprocess.PIPE, stderr=subprocess.DEVNULL, text=True)
        line = self.proc.stdout.readline()
        if "listening" not in line:
            raise RuntimeError(f"meroctl proxy did not start: {line!r}")
        self.base = f"http://127.0.0.1:{port}/"

    def request(self, method, path, body=None, headers=None, timeout=180):
        """`(status, body bytes as received, seconds)`."""
        data = body if isinstance(body, bytes) or body is None else json.dumps(body).encode()
        req = urllib.request.Request(self.base + path, data=data, method=method)
        req.add_header("content-type", "application/octet-stream" if isinstance(body, bytes) else "application/json")
        for k, v in (headers or {}).items():
            req.add_header(k, v)
        start = time.time()
        try:
            with urllib.request.urlopen(req, timeout=timeout) as r:
                return r.status, r.read(), time.time() - start
        except urllib.error.HTTPError as e:
            return e.code, e.read(), time.time() - start

    def json(self, method, path, body=None):
        status, raw, _ = self.request(method, path, body)
        if status >= 300:
            raise RuntimeError(f"{method} {path}: {status} {raw[:300]!r}")
        return json.loads(raw) if raw else None

    def stop(self):
        self.proc.terminate()
        self.proc.wait(timeout=10)


def book(px, app):
    """The app's usage book: (runs, fuel) over today and the 30 days before it."""
    u = px.json("GET", f"apps/{app}/usage")
    days = u["days"] + [u["today"]]
    return sum(int(d["runs"]) for d in days), sum(int(d["fuel"]) for d in days)


# ---- the checks


def show(**values):
    say("  " + ", ".join(f"{k} {v}" for k, v in values.items()))


def check_memory(src, px, app):
    def hold(pages):
        before = src.snap(app)
        status, raw, elapsed = px.request("POST", f"apps/{app}/views", {"method": "hold", "args": {"pages": pages}})
        need(status == 200 and json.loads(raw)["result"] == str(pages * PAGE), f"hold({pages}): {status} {raw[:200]!r}")
        after = settled(src, app, before,
                        lambda b, a: delta(b, a, "calimero_app_wasm_memory_byte_seconds_total") > 0, 30)
        return (float(delta(before, after, "calimero_app_wasm_memory_byte_seconds_total")),
                float(delta(before, after, "calimero_app_wasm_cpu_seconds_total")), elapsed)

    def grown():
        memory, cpu, elapsed = hold(PAGES)
        show(byte_seconds=f"{memory:.1f}", cpu_s=f"{cpu:.6f}", request_s=f"{elapsed:.3f}",
             floor=f"{PAGES * PAGE * cpu:.1f}")
        need(cpu > 0, "no CPU counted for the view")
        # Peak x wall, the peak at least the pages grown and the wall at least the thread's CPU time.
        need(memory >= PAGES * PAGE * cpu, f"{memory} byte-seconds < {PAGES} pages x {cpu} s of CPU")
        return memory

    grow = step(f"1 memory: hold({PAGES}) adds >= {PAGES} pages x its CPU seconds (bound)", grown)

    def control():
        memory, _cpu, elapsed = hold(0)
        show(byte_seconds=f"{memory:.1f}", request_s=f"{elapsed:.3f}", grown=f"{grow:.1f}")
        need(memory > 0, "no memory counted for the control")
        need(memory < PAGES * PAGE / 2 * elapsed, f"{memory} byte-seconds for a view holding nothing")
        need(grow > 2 * memory, f"grown {grow} is not clearly more than the control's {memory}")

    if grow is not None:
        step("1 memory: hold(0) adds under half of that and less than half the grown view (bound)", control)


def check_action(src, px, app):
    def run():
        runs0, _ = book(px, app)
        before = src.snap(app)
        px.json("POST", f"apps/{app}/intents", {"method": "explode", "args": {}})
        deadline = time.time() + 60
        while "explode" not in px.json("POST", f"apps/{app}/views", {"method": "actionFailures", "args": {}})["result"]:
            need(time.time() < deadline, "the action did not end within 60 s")
            time.sleep(0.5)
        after = settled(src, app, before, lambda b, a: delta(b, a, "calimero_app_calls_total", kind="action") >= 1, 60)
        runs1, _ = book(px, app)
        actions = delta(before, after, "calimero_app_calls_total", kind="action")
        cpu = delta(before, after, "calimero_app_wasm_cpu_seconds_total")
        nodes = src.per_node(app, "calimero_app_calls_total", kind="action")
        show(action_calls=actions, mutations=delta(before, after, "calimero_app_calls_total", kind="mutation"),
             cpu_s=cpu, book_runs=runs1 - runs0)
        need(actions == 1, f"{actions} action calls for one attempt")
        need(cpu > 0, "no CPU counted")
        need(runs1 - runs0 == 3, f"{runs1 - runs0} runs in the book, not 3 (the call, the attempt, onActionFailed)")
        if nodes is not None:
            show(action_calls_by_node={n: str(v) for n, v in nodes.items() if v})
            need(sum(1 for v in nodes.values() if v) == 1, "the attempt is counted on more than one node")

    step("2 action: one attempt is one calls_total{kind=action} on one node, with CPU and 3 book runs (exact)", run)


def check_timed_out(src, px, app):
    def run():
        runs0, fuel0 = book(px, app)
        before = src.snap(app)
        status, raw, elapsed = px.request("POST", f"apps/{app}/intents",
                                          {"method": "spin", "args": {}, "idempotencyKey": f"metering-spin-{time.time_ns()}"})
        need(status >= 400, f"spin answered {status}: {raw[:200]!r}")
        code = (json.loads(raw) if raw.startswith(b"{") else {}).get("error")
        after = settled(src, app, before, lambda b, a: delta(b, a, "calimero_app_wasm_cpu_seconds_total") > 0, 30)
        runs1, fuel1 = book(px, app)
        calls = {k: delta(before, after, "calimero_app_calls_total", kind=k) for k in ("mutation", "view", "followup", "action")}
        cpu = delta(before, after, "calimero_app_wasm_cpu_seconds_total")
        show(answer=f"{status} {code}", request_s=f"{elapsed:.2f}", cpu_s=cpu, calls={k: str(v) for k, v in calls.items()},
             book_runs=runs1 - runs0, book_fuel=fuel1 - fuel0)
        need(cpu > 0, "no CPU counted")
        need(runs1 - runs0 == 1, f"{runs1 - runs0} runs in the book for one call")
        need(fuel1 > fuel0, "no fuel in the book")
        # A TIMEOUT is no call of any kind (observability.mdx); an answer that stood (a fuel-out) is a mutation.
        want = 0 if code == "TIMEOUT" else 1
        need(calls["mutation"] == want and sum(calls.values()) == want,
             f"calls {calls} for a {code} answer; want {want} mutation")

    step("3 a call that hits its limit (spin) is counted once: book run, CPU, its call kind (exact)", run)


def check_compute(src, ctl, px, app, args, wd):
    cap = ["--max-cost", args.max_cost] if args.max_cost else []

    def wait_run(run):
        deadline = time.time() + args.timeout
        while time.time() < deadline:
            view = ctl("cloud", "compute", "pipeline", "get", app, run)
            if view["state"] != "running":
                return view
            time.sleep(1)
        raise TimeoutError(f"run {run} still running after {args.timeout}s")

    def proofs(run):
        answer = ctl("cloud", "compute", "pipeline", "receipt", app, run)
        receipt = answer["receipt"]
        ran = [r for s in receipt["steps"].values() for r in s["runs"] if "usage" in r]
        used = {k: sum(int(r["usage"][k]) for r in ran) for k in ("cpuMicros", "gibMicros", "fuel")}
        return receipt, ran, used

    def deltas(before, after):
        return {
            "cpuMicros": micros(delta(before, after, "calimero_app_compute_cpu_seconds_total")),
            "gibMicros": micros(delta(before, after, "calimero_app_compute_gib_seconds_total")),
            "fuel": int(delta(before, after, "calimero_app_compute_fuel_total")),
            "calls": int(delta(before, after, "calimero_app_calls_total", kind="compute")),
            "unaccounted": int(delta(before, after, "calimero_app_compute_unaccounted_attempts_total")),
        }

    # 4: the wall cap
    capped = {}

    def wall_cap():
        before = src.snap(app)
        run = ctl("cloud", "compute", "pipeline", "run", app, "capped", *cap)["run"]
        view = wait_run(run)
        receipt, ran, used = proofs(run)
        after = settled(src, app, before,
                        lambda b, a: delta(b, a, "calimero_app_calls_total", kind="compute") >= 1
                        or delta(b, a, "calimero_app_compute_unaccounted_attempts_total") >= 1, 60)
        got = deltas(before, after)
        capped.update(view=view, ran=ran, used=used, got=got)
        show(state=view["state"], step_a=json.dumps(view["steps"].get("a"))[:300])
        show(proofs=json.dumps([{k: r.get(k) for k in ("outcome", "attempt", "usage")} for r in ran]))
        show(counters=got)
        need(view["state"] == "failed", f"state {view['state']}")
        need(len(ran) == 1 and ran[0]["outcome"] == "failed:timeout", f"proofs {ran}")
        need(ran[0]["attempt"] == 1, f"ended on attempt {ran[0]['attempt']}: a wall cap is not retried")
        # The usage it states is the job's own: its signed `timeout` report verifies.
        need(ran[0].get("signature"), f"the timeout's proof carries no signed report: {ran[0]}")
        verified = ctl("cloud", "compute", "pipeline", "receipt", app, run, "--verify")
        need(verified["verified"] is True, f"receipt: {verified}")

    step("4 compute wall cap: the spin step ends failed:timeout on its only attempt, its job's report signed (exact)",
         wall_cap)
    if "got" in capped:
        def charged():
            got = capped["got"]
            need(got["calls"] == 1 and got["unaccounted"] == 0, f"compute calls {got['calls']}, unaccounted {got['unaccounted']}")
            ceiling = (SPIN_WALL_SECS + DEADLINE_GRACE_SECS) * 1_000_000
            need(0 < got["cpuMicros"] <= ceiling, f"compute CPU {got['cpuMicros']} us, not in (0, {ceiling}]")
            need(got["fuel"] > 0, "no compute fuel charged")

        step("4 compute wall cap: charged one compute call, nothing unaccounted, CPU within wall cap + grace (bound)", charged)

        def fuel_spent():
            got = capped["got"]
            floor = got["cpuMicros"] * MIN_SPIN_FUEL_PER_CPU_SECOND // 1_000_000
            need(got["fuel"] >= floor, f"compute fuel {got['fuel']} for {got['cpuMicros']} us of a spinning loop; "
                 f"at least {floor} ({MIN_SPIN_FUEL_PER_CPU_SECOND:.0e} a CPU second)")

        step("4 compute wall cap: fuel charged is at least 1e8 per CPU second spun (bound)", fuel_spent)

        def matches_receipt():
            got, used = capped["got"], capped["used"]
            need(got["cpuMicros"] == used["cpuMicros"] and got["gibMicros"] == used["gibMicros"]
                 and got["fuel"] == used["fuel"],
                 f"counter charged {got['cpuMicros']} us, {got['gibMicros']} GiB-us, {got['fuel']} fuel; the receipt "
                 f"states {used['cpuMicros']} us, {used['gibMicros']} GiB-us, {used['fuel']} fuel")

        step("4 compute wall cap: compute CPU, GiB-s and fuel deltas == the receipt's usage (exact)", matches_receipt)

    # 5: a normal run
    def normal():
        ids = []
        for i in range(len(pe.SIZES)):
            f = wd / f"in-{i}.bin"
            f.write_bytes(pe.data(i))
            ids.append(ctl("file", "upload", str(f), "--instance", app)["id"])
        before = src.snap(app)
        run = ctl("cloud", "compute", "pipeline", "run", app, pe.PIPELINE, "--input", "docs=" + ",".join(ids), *cap)["run"]
        view = wait_run(run)
        need(view["state"] == "succeeded", f"state {view['state']}: {view}")
        verified = ctl("cloud", "compute", "pipeline", "receipt", app, run, "--verify")
        need(verified["verified"] is True, f"receipt: {verified}")
        _receipt, ran, used = proofs(run)
        after = settled(src, app, before,
                        lambda b, a: delta(b, a, "calimero_app_calls_total", kind="compute") >= len(ran), 60)
        got = deltas(before, after)
        show(steps_ran=len(ran), receipt=used, counters=got)
        need(got["cpuMicros"] == used["cpuMicros"], f"CPU: counter {got['cpuMicros']} us, receipt {used['cpuMicros']} us")
        need(got["gibMicros"] == used["gibMicros"], f"GiB-s: counter {got['gibMicros']}, receipt {used['gibMicros']}")
        need(got["fuel"] == used["fuel"], f"fuel: counter {got['fuel']}, receipt {used['fuel']}")
        need(got["calls"] == len(ran) and got["unaccounted"] == 0,
             f"compute calls {got['calls']} for {len(ran)} step runs, unaccounted {got['unaccounted']}")

    step("5 compute: a fan-out run's CPU, GiB-s and fuel deltas == its signed receipt's sums (exact)", normal)


def check_egress(src, px, app):
    def only(before, after, via, status, want):
        cell = delta(before, after, "calimero_app_egress_bytes_total", via=via, status=status)
        every = delta(before, after, "calimero_app_egress_bytes_total")
        show(**{f"egress_{via}_{status}": cell, "egress_all": every, "client_received": want})
        need(cell == want, f"{via}/{status} counted {cell} bytes, the client received {want}")
        need(every == want, f"{every - cell} more bytes counted elsewhere")

    def api():
        px.json("POST", f"apps/{app}/intents", {"method": "put", "args": {"key": "big", "value": "x" * BIG_VALUE}})
        src.settle()
        before = src.snap(app)
        status, raw, _ = px.request("POST", f"apps/{app}/views", {"method": "get", "args": {"key": "big"}})
        need(status == 200, f"view answered {status}")
        only(before, settled(src, app, before, lambda b, a: True, 0), "api", "2xx", len(raw))

    step('6 egress: a view\'s answer adds its received bytes to via="api",status="2xx" (exact)', api)

    def blobs():
        content = random.Random(7).randbytes(BLOB_BYTES)
        blob = px.json("POST", f"apps/{app}/blobs", content)["id"]
        src.settle()
        before = src.snap(app)
        status, raw, _ = px.request("GET", f"apps/{app}/blobs/{blob}")
        need(status == 200 and raw == content, f"download answered {status}, {len(raw)} bytes")
        only(before, settled(src, app, before, lambda b, a: True, 0), "blobs", "2xx", BLOB_BYTES)

    step('7 egress: a blob download adds its size to via="blobs",status="2xx" (exact)', blobs)

    def errors():
        before = src.snap(app)
        status, raw, _ = px.request("POST", f"apps/{app}/views", {"method": "get", "args": {"key": "big"}},
                                    headers={"authorization": "Bearer not-a-credential"})
        need(400 <= status < 500, f"answered {status}")
        say(f"  answer {status} {raw[:120]!r}")
        only(before, settled(src, app, before, lambda b, a: True, 0), "api", "4xx", len(raw))

    step('8 egress: an unauthenticated request adds its answer to via="api",status="4xx" (exact)', errors)


def check_outbound(src, px, app, outbound):
    name = "9 outbound: an action's request is counted and its sent bytes agree across both families (exact)"
    if outbound is None:
        return skip(name, "no operator credentials to read [outbound] from GET /ops/status (fleet nodes do not enable it)")
    if not outbound.get("enabled"):
        return skip(name, "the node's [outbound] is off")

    def run():
        before = src.snap(app)
        px.json("POST", f"apps/{app}/intents", {"method": "startEnrich", "args": {"key": "metering"}})
        after = settled(src, app, before, lambda b, a: delta(b, a, "calimero_app_outbound_requests_total") >= 1, 120)
        requests = delta(before, after, "calimero_app_outbound_requests_total")
        sent = delta(before, after, "calimero_app_outbound_bytes_total", direction="sent")
        via = delta(before, after, "calimero_app_egress_bytes_total", via="outbound")
        show(requests=requests, sent=sent, egress_outbound=via)
        need(requests >= 1, "no outbound request counted")
        need(sent == via, f"sent {sent} bytes, egress via=outbound {via}")

    step(name, run)


# ---- set-up


def build_kv(wd, key, version):
    meroctl = str(BIN / "meroctl")
    wasm, mpk = wd / "kv.wasm", wd / "metering-e2e-kv.mpk"
    subprocess.run([meroctl, "app", "build", str(KV), "--out", str(wasm), "--target-dir", str(wd / "build")],
                   cwd=ROOT, check=True, capture_output=True)
    subprocess.run([meroctl, "app", "pack", "--wasm", str(wasm), "--key", str(key), "--package", KV_PACKAGE,
                    "--app-version", version, "--out", str(mpk)], cwd=ROOT, check=True, capture_output=True)
    return mpk


def ops_metrics_source(ctl, node_urls, home, allow_mock):
    """Every replica's metrics through meroctl, with CALIMERO_OPS_TOKEN from the environment."""
    if not node_urls:
        status = ctl("ops", "status")
        node_urls = [n["addr"] for n in status["nodes"] if n.get("role", "replica") == "replica"]

    def read_all():
        out = []
        for url in node_urls:
            base = pe.Meroctl(url, home, allow_mock).base
            r = subprocess.run(base + ["ops", "metrics"], capture_output=True, text=True, timeout=60)
            if r.returncode != 0:
                raise RuntimeError(f"ops metrics on {url}: {r.stderr.strip()[-300:]}")
            out.append((url, r.stdout))
        return out

    return NodeTexts(read_all)


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n\n")[0])
    ap.add_argument("--api", help="the node's URL (a cluster that has a job node)")
    ap.add_argument("--local", action="store_true", help="start a local cluster (3 replicas, 1 job node) instead")
    ap.add_argument("--home", help="meroctl's home, holding the saved session (default: a scratch one)")
    ap.add_argument("--allow-mock", action="store_true", help="trust mock attestation (a development cluster)")
    ap.add_argument("--org", help="create the apps in this organization")
    ap.add_argument("--key", help="the publisher key file to sign with (default: a generated one)")
    ap.add_argument("--metrics-url", help="a Prometheus/VictoriaMetrics query endpoint, when there is no CALIMERO_OPS_TOKEN")
    ap.add_argument("--node-url", action="append", default=[], help="a replica to read ops metrics from (default: all)")
    ap.add_argument("--scrape-wait", type=int, default=90, help="seconds before each read of --metrics-url")
    ap.add_argument("--timeout", type=int, default=300, help="seconds a run may take")
    ap.add_argument("--max-cost", help="each run's cap in micro-units; an API key must give one")
    ap.add_argument("--keep", action="store_true", help="leave the apps and the work directory in place")
    args = ap.parse_args()
    if bool(args.api) == args.local:
        ap.error("give --api URL or --local")
    if args.api and not os.environ.get("CALIMERO_OPS_TOKEN") and not args.metrics_url:
        ap.error("--api needs CALIMERO_OPS_TOKEN in the environment or --metrics-url to read the counters")

    wd = Path(tempfile.mkdtemp(prefix="metering-e2e-"))
    version = f"1.0.{int(time.time())}"
    cluster = registry = ctl = px = None
    apps: dict[str, str] = {}
    try:
        key = Path(args.key) if args.key else wd / "publisher.key"
        if not args.key:
            subprocess.run([str(BIN / "meroctl"), "app", "signer", "new", str(key)], check=True, capture_output=True)
        (wd / "capped.yaml").write_text(CAPPED)
        compute_mpk = step("build and sign the compute package", lambda: pe.build_package(
            wd, key, version, package=COMPUTE_PACKAGE, pipelines=(wd / "capped.yaml",)))
        kv_mpk = step("build and sign the kv package", lambda: build_kv(wd, key, version))
        if not (compute_mpk and kv_mpk):
            return 1
        if args.local:
            registry = PackageRegistry(wd / "registry")
            cluster = E2E(wd, base_port=BASE_PORT, cluster="meteringe2e", registry=registry)
            cluster.start()
            (wd / "operator.key").write_text(OPERATOR_SEED)
            args.api, args.allow_mock = cluster.url(1), True
        ctl = pe.Meroctl(args.api, args.home or wd / "cfg", args.allow_mock)
        if args.local:
            os.environ.pop("CALIMERO_API_KEY", None)
            ctl("login", "--dev-passkey", str(wd / "dev-passkey.json"), "--name", "owner", "--origin", ORIGIN)
            args.org = ctl("org", "create", "metering-e2e")["orgId"]
            cluster.start_job(JOB, cluster.ops(1, "ops/cluster")["identity"])
            cluster.operate("add-node", str(JOB), cluster.url(JOB), "--role", "job")
            time.sleep(3)
            src = NodeTexts(lambda: [(i, cluster.ops_text(i, "ops/metrics")) for i in cluster.ids])
            outbound = cluster.ops(1, "ops/status").get("outbound") or {}
        elif os.environ.get("CALIMERO_OPS_TOKEN"):
            src = ops_metrics_source(ctl, args.node_url, args.home or wd / "cfg", args.allow_mock)
            outbound = ctl("ops", "status").get("outbound") or {}
        else:
            src = Scraped(args.metrics_url, os.environ.get("CALIMERO_METRICS_TOKEN"), args.scrape_wait)
            outbound = None
        org = ["--org", args.org] if args.org else []
        suffix = version.split(".")[-1]

        def create(mpk, package, name):
            ctl("app", "install", "--path", str(mpk))
            return ctl("instance", "create", "--name", f"{name}-{suffix}", "--package", package,
                       "--version", version, *org)["appId"]

        kv = step("install fixture-kv and create its app", lambda: create(kv_mpk, KV_PACKAGE, "metering-kv"))
        compute = step("install the compute package and create the compute-only app",
                       lambda: create(compute_mpk, COMPUTE_PACKAGE, "metering-compute"))
        apps.update({k: v for k, v in ((KV_PACKAGE, kv), (COMPUTE_PACKAGE, compute)) if v})
        px = step("start meroctl proxy", lambda: Proxy(ctl))
        if px and kv:
            say(f"\nkv app {kv}")
            check_memory(src, px, kv)
            check_action(src, px, kv)
            check_timed_out(src, px, kv)
        if compute:
            say(f"\ncompute app {compute}")
            check_compute(src, ctl, px, compute, args, wd)
        if px and kv:
            say(f"\nkv app {kv}")
            check_egress(src, px, kv)
            check_outbound(src, px, kv, outbound)
    finally:
        if px:
            px.stop()
        if ctl and not args.keep:
            for package, app in apps.items():
                try:
                    ctl("instance", "delete", app)
                    ctl("app", "uninstall", package)
                except Exception as e:  # leaving a test app behind is reported, not fatal
                    say(f"note: cleanup of {package} incomplete: {str(e)[:200]}")
        stop_all()
        if registry:
            registry.stop()
        if not args.keep:
            shutil.rmtree(wd, ignore_errors=True)
    results = pe.RESULTS
    failed = [n for n, ok in results if not ok]
    say(f"\n{'PASS' if not failed else 'FAIL'}: {len(results) - len(failed)}/{len(results)} steps"
        + (f", {len(SKIPPED)} skipped" if SKIPPED else "") + (f"; failed: {', '.join(failed)}" if failed else ""))
    if args.keep:
        say(f"kept {wd}")
    return 1 if failed or not results else 0


if __name__ == "__main__":
    sys.exit(main())
