"""Deep cases: pipeline runs of a compute-only package (fan-out, collect, receipts, the step cache)."""

from __future__ import annotations

import hashlib
import json
import random
import tarfile

from rv2 import CliError
from upgrade_deep import (DeepCase, Failed, check, decision, eq, join, kv_wasm, new_org, ops, pack, person, refused,
                          release_key, scratch, signed_ops, until)
from upgrade_deep import not_covered
from upgrade_path import OLD_JOB, case

PIPELINE = "fanout"
PACKAGE = "com.calimero.upgrade.pipelines"  # `scripts/upgrade-path.sh` packs it
CALLER = "com.calimero.upgrade.pipeline-caller"
SIZES = (300_000, 120_000, 70_000)
LIVE_SIZES = (50_000, 40_000, 30_000)  # new content, so the step cache cannot answer the in-flight run
REFUSED = ("FORBIDDEN", "NOT_FOUND")
AMPLE_COST = "1000000000"  # a cap no run here reaches: an app and an API key must give one
PRICES = {"version": 1, "fuelPerVcpuSecond": 1_000_000_000, "vcpuSecond": 100, "gibSecond": 10, "connectorGib": 0,
          "storageGibMonth": 0, "egressGib": 0}
RECIPIENT = "09" + "00" * 31  # a usable X25519 public key (the base point); the answer is only listed
# The first release that logs each job's evidence (its report) with a run (#5077): a run seeded on an older
# release has none, and this tree's meroctl will not call its receipt verified.
JOB_EVIDENCE_SINCE = "1.0.0-rc.26"


def _data(seed, size):
    return random.Random(seed).randbytes(size)


def _ended(view):
    if view["state"] == "running":
        raise Failed("the run is still going")
    return view


def _price(w):
    """The operator's price table, which a capped start needs."""
    if "version" not in ops(w, "GET", "ops/prices"):
        signed_ops(w, "POST", "ops/prices", {"table": PRICES})


def _summary(view):
    return {"state": view["state"],
            "steps": {n: {k: s[k] for k in ("status", "runs", "cached")} | {"outputs": [o["id"] for o in s["outputs"]]}
                      for n, s in view["steps"].items()}}


@case
class Pipelines(DeepCase):
    name = "pipeline-runs"
    exclusive = True  # it stops the old job node
    area = "Pipelines"
    since = "1.0.0-rc.19"
    seeds = ("a compute-only package registering a fan-out (batch 2) and collect pipeline, installed as an app; "
             "three sealed input files; a run to completion and a re-run of the same inputs; the cluster's job "
             "node stopped, then a run over three new files that waits unplaced across the roll")
    verifies = ("the finished run's state, step states, runs and outputs; its receipt verifies against its outputs "
                "on the old release, and on the new one still verifies when the old release logged job evidence (1.0.0-rc.26 on) "
                "and is otherwise refused for its jobs; "
                "its outputs download byte for byte; the re-run's steps came from the step cache; a stranger is "
                "refused starting a run, the receipt, the events and the run's export; on the new release a run recorded "
                "on the old one answers every output under one export; the run left in flight is still running "
                "mid-roll, then ends succeeded on the new release with each item run once, its outputs byte for "
                "byte and its receipt verifying; on the new release a run over a new file completes and a re-run "
                "is still answered from the cache; a retry of the run seeded on the old release, whose inputs the old "
                "release holds until its record is dropped, and of the run made on the new one, whose inputs it holds for "
                "24 hours, both succeed; the app's result retention reads 7 days, is set to 30 by its owner, refused for "
                "91 days and for a stranger; the run made on the new release wraps its inputs and intermediates under its own "
                "key, so its retry reads them through that key, and the run seeded on the old release, whose files "
                "carry the app's file key, still downloads after the roll; on the new release a member who did not start a run sees its status only, "
                "reads it once the owner grants that run to them, and no more once the grant is taken back")

    def _retry(self, p, s, run):
        started = p.cli("cloud", "compute", "pipeline", "retry", s["app"], run["id"])["run"]
        view = until("the retried run ends", lambda: _ended(p.cli("cloud", "compute", "pipeline", "get", s["app"], started)), 180)
        eq(view["state"], "succeeded", f"the retry {started} of {run['id']}")

    def _begin(self, p, s, files):
        return p.cli("cloud", "compute", "pipeline", "run", s["app"], PIPELINE, "--input", "docs=" + ",".join(s["files"][i]["id"] for i in files))["run"]

    def _upload(self, p, s, seed, size):
        up = p.a.upload_file(s["app"], _data(seed, size))
        s["files"].append({"id": up["id"], "size": size, "sha256": up["sha256"], "seed": seed})

    def _start(self, p, s, files):
        started = {"run": self._begin(p, s, files)}
        view = until("the pipeline run ends", lambda: _ended(p.cli("cloud", "compute", "pipeline", "get", s["app"], started["run"])), 180)
        eq(view["state"], "succeeded", f"pipeline run {started['run']}")
        s["runs"].append({"id": started["run"], "files": files, "summary": _summary(view)})

    def populate(self, w):
        pax = person(w, "pax")
        w.this_tree()
        package, version = w.registry.publish(w.fixtures["pipelines"])
        pax.raw("post", "packages/install", {"package": package, "version": version})
        app = pax.raw("post", "apps", {"name": "pipes", "package": package, "version": version})["appId"]
        s = {"app": app, "files": [], "runs": [], "out": {}}
        for i, size in enumerate(SIZES):
            self._upload(pax, s, i, size)
        self._start(pax, s, [0, 1, 2])
        self._start(pax, s, [0, 1, 2])
        s["out"] = self._outputs(w, pax, s, s["runs"][0])
        for i, size in enumerate(LIVE_SIZES):
            self._upload(pax, s, 10 + i, size)
        # A run no job node answers for waits unplaced, spending no attempt: it is recorded on this release
        # and finished by the next once the new job node serves. The node stays registered (the pool counts it).
        w.fleet.kill(OLD_JOB)
        s["live"] = {"id": self._begin(pax, s, [3, 4, 5]), "files": [3, 4, 5]}
        return s

    def _outputs(self, w, pax, s, run):
        """The run's downloaded outputs by file name, each judged against the inputs; the collect output's digest."""
        out = scratch(w, "pipeline-" + run["id"])
        pax.cli("cloud", "compute", "pipeline", "download", s["app"], run["id"], "--out", str(out))
        data = [_data(s["files"][i]["seed"], s["files"][i]["size"]) for i in run["files"]]
        want = {"each-0.bin": data[0] + data[1], "each-1.bin": data[2]}
        for name, bytes_ in want.items():
            check((out / name).read_bytes() == bytes_, f"{name} of run {run['id']} is not its inputs' bytes")
        collected = (out / "all-0.bin").read_bytes()
        eq(len(collected), sum(len(d) for d in data), f"all-0.bin of run {run['id']}")
        return hashlib.sha256(collected).hexdigest()

    def _check_live(self, w, pax, s):
        """No job node serves until the roll is done, so until then the run is still going; after it the
        new release finishes what the old one began: each item run once, outputs and receipt intact."""
        live = s["live"]
        if w.phase in ("seed", "mixed"):
            eq(pax.cli("cloud", "compute", "pipeline", "get", s["app"], live["id"])["state"], "running", f"in-flight run {live['id']}")
            return
        if "summary" not in live:
            view = until("the in-flight run ends", lambda: _ended(pax.cli("cloud", "compute", "pipeline", "get", s["app"], live["id"])), 240)
            eq(view["state"], "succeeded", f"in-flight run {live['id']}")
            each = view["steps"]["each"]["runs"]
            eq(len(each), 2, "the in-flight run's item runs")
            eq(len(set(each)), 2, "the in-flight run's item runs are distinct")
            live["summary"] = _summary(view)
            live["out"] = self._outputs(w, pax, s, live)
            got = pax.cli("cloud", "compute", "pipeline", "receipt", s["app"], live["id"], "--verify")
            check(got["verified"] is True and len(got["outputs"]) == 3 and all(o["matches"] for o in got["outputs"]),
                  f"the receipt of the in-flight run {live['id']}: {got}")
        eq(_summary(pax.cli("cloud", "compute", "pipeline", "get", s["app"], live["id"])), live["summary"], f"in-flight run {live['id']}")
        eq(self._outputs(w, pax, s, live), live["out"], "the in-flight run's collect output")

    def check(self, w, s):
        pax, zeb = person(w, "pax"), person(w, "zeb")
        self._check_live(w, pax, s)
        for r in s["runs"]:
            eq(_summary(pax.cli("cloud", "compute", "pipeline", "get", s["app"], r["id"])), r["summary"], f"pipeline run {r['id']}")
        first, rerun = s["runs"][0], s["runs"][1]
        reused = len(s["runs"]) > 2  # the new release's runs reused its inputs and cached outputs
        check(not any(st["cached"] for st in first["summary"]["steps"].values()), "the first run ran its steps")
        check(all(st["cached"] for st in rerun["summary"]["steps"].values()), f"the re-run answered from the cache: {rerun['summary']}")
        if w.phase == "mixed":  # the app's attested nodes are changing; the receipt is only fetched
            check(pax.cli("cloud", "compute", "pipeline", "receipt", s["app"], first["id"]).get("signature"), "a signed receipt")
        elif w.phase == "seed":
            got = pax.cli("cloud", "compute", "pipeline", "receipt", s["app"], first["id"], "--verify")
            check(got["verified"] is True and len(got["outputs"]) == 3 and all(o["matches"] for o in got["outputs"]),
                  f"the receipt of {first['id']}: {got}")
        elif release_key(w.fixtures["from_version"]) >= release_key(JOB_EVIDENCE_SINCE):
            # The old release logged each job's evidence with the run, so its receipt still verifies after the roll.
            got = pax.cli("cloud", "compute", "pipeline", "receipt", s["app"], first["id"], "--verify")
            # `exercise` ran a run of the new release over the same inputs, which answered from this run's cached
            # outputs: they are then files of a run that hands none out, so only the receipt's signature is checked.
            want = 0 if reused else 3
            check(got["verified"] is True and len(got["outputs"]) == want and all(o["matches"] for o in got["outputs"]),
                  f"the receipt of {first['id']}, seeded on {w.fixtures['from_version']}: {got}")
        else:
            # The old release logged no job attestation, so this tree's meroctl will not call it verified. A replica
            # that replayed the log rebuilt the job evidence (the final carries the report); one from a snapshot did not.
            try:
                got = pax.cli("cloud", "compute", "pipeline", "receipt", s["app"], first["id"], "--verify")
            except CliError as e:
                check(any(why in e.stderr for why in ("carries no attestation", "no job evidence")),
                      f"the receipt of {first['id']} is refused for its jobs: {e.stderr}")
            else:
                raise Failed(f"the receipt of {first['id']}, with no job evidence, verified: {got}")
        if not reused:
            eq(self._outputs(w, pax, s, first), s["out"], "the collect step's output")
        if w.phase not in ("seed", "mixed"):  # the old release has no run export
            export = f"apps/{s['app']}/pipeline-runs/{first['id']}/export"
            got = pax.raw("post", export, {"recipient": RECIPIENT})
            eq(sorted(f["id"] for f in got["files"]),
               sorted(o for step in first["summary"]["steps"].values() for o in step["outputs"]),
               f"the export of run {first['id']}")
            refused(REFUSED, lambda: zeb.http("POST", export, {"recipient": RECIPIENT}), "a stranger's export")
        ids = [f["id"] for f in s["files"][:3]]
        refused(REFUSED, lambda: zeb.http("POST", f"apps/{s['app']}/pipelines/{PIPELINE}/runs",
                                          {"inputs": {"docs": ids}, "params": {}}), "a stranger's start")
        refused(REFUSED, lambda: zeb.http("GET", f"apps/{s['app']}/pipeline-runs/{first['id']}/receipt"),
                "a stranger's receipt")
        refused(REFUSED, lambda: zeb.http("GET", f"apps/{s['app']}/pipeline-runs/{first['id']}/events"),
                "a stranger's events")

    def exercise(self, w, s):
        pax = person(w, "pax")
        self._upload(pax, s, 20, 90_000)
        self._start(pax, s, [0, 1, 2])
        self._start(pax, s, [6])
        check(all(st["cached"] for st in s["runs"][2]["summary"]["steps"].values()), "the cache survived the roll")
        check(not any(st["cached"] for st in s["runs"][3]["summary"]["steps"].values()), "a new file ran its steps")
        got = pax.cli("cloud", "compute", "pipeline", "receipt", s["app"], s["runs"][3]["id"], "--verify")
        check(got["verified"] is True, f"the receipt of the run on the new release: {got}")
        # The run started on the new release holds its inputs and outputs (the fan-out declares no `outputs`),
        # while the run the old release made still downloads (`check`).
        out = scratch(w, "pipeline-new-" + s["runs"][3]["id"])
        pax.cli("cloud", "compute", "pipeline", "download", s["app"], s["runs"][3]["id"], "--out", str(out))
        eq(sorted(p.name for p in out.iterdir()), [], "the files of a run started on the new release")
        listed = {f["id"] for f in pax.raw("get", f"apps/{s['app']}/files")["files"]}
        check(s["files"][6]["id"] not in listed, "the input of a run started on the new release is listed")
        self._retry(pax, s, s["runs"][0])
        self._retry(pax, s, s["runs"][3])
        self._share(w, pax, s, s["runs"][3]["id"])
        self._result_days(w, pax, s)

    def _share(self, w, pax, s, run):
        """A member who did not start the run sees its status only, until the owner grants that run to them."""
        sal = person(w, "sal")
        join(pax, pax.get(f"apps/{s['app']}")["org"], sal)
        path = f"apps/{s['app']}/pipeline-runs/{run}"

        def private(view):
            return [n for n, st in view["steps"].items() if st.get("outputs") or st.get("result")] + list(view["inputs"])

        check(not private(sal.get(path)), f"a member who did not start the run reads its files: {sal.get(path)}")
        check(private(pax.get(path)), "the starter reads its run")
        pax.raw("put", f"{path}/readers/{sal.id}")
        check(private(sal.get(path)), "a granted member reads the run")
        pax.raw("delete", f"{path}/readers/{sal.id}")
        check(not private(sal.get(path)), "a member whose grant was taken back reads the run")

    def _result_days(self, w, pax, s):
        zeb = person(w, "zeb")
        url = f"apps/{s['app']}/pipeline-settings"
        eq(pax.get(url), {"resultDays": 7}, "the default result retention")
        refused(("BAD_RESULT_DAYS",), lambda: pax.raw("put", url, {"resultDays": 91}), "91 days")
        refused(REFUSED, lambda: zeb.raw("put", url, {"resultDays": 30}), "a stranger's setting")
        pax.raw("put", url, {"resultDays": 30})
        eq(pax.get(url), {"resultDays": 30}, "the set result retention")


def _calling_kv(w, since):
    """The kv component whose `pipelineStart` and `pipelineGet` make the calls: the old release's own once it
    has them, else this tree's (the case is then seeded on the rolled cluster)."""
    if release_key(w.fixtures["from_version"]) >= release_key(since):
        return kv_wasm(w).read_bytes()
    w.this_tree()
    with tarfile.open(w.fixtures["kv_next"]) as tar:
        member = next(m for m in tar.getmembers() if m.name.lstrip("./") == "app.wasm")
        return tar.extractfile(member).read()


@case
class AppPipelineRuns(DeepCase):
    name = "app-pipeline-runs"
    area = "Pipelines"
    since = "1.0.0-rc.40"
    seeds = ("an app whose release `uses` the fan-out pipeline package with `mode = \"attach\"`, attached to an "
             "instance of it, and a second instance of that app with nothing attached; three sealed files in the "
             "pipeline app; a run the attached app's own method starts over them, with an idempotency key")
    verifies = ("the run read through the pipeline app, its caller the app that started it, and read by that app; "
                "the start repeated with its key answers the same run; the app with nothing attached is refused "
                "starting and reading it; on the new release the app starts another run, which succeeds")

    def populate(self, w):
        w.this_tree()
        calum = person(w, "calum")
        package, version = w.registry.publish(w.fixtures["pipelines"])
        calum.raw("post", "packages/install", {"package": package, "version": version})
        wasm = _calling_kv(w, self.since)
        mpk = pack(calum, w, CALLER, "1.0.0", wasm,
                   {"uses": {"jobs": {"package": PACKAGE, "range": "^1", "version": "1.0.0", "mode": "attach"}}})
        w.registry.publish(mpk)
        calum.raw("post", "packages/install", {"package": CALLER, "version": "1.0.0"})
        org = new_org(calum, "Pipeline Callers")

        def create(name, of, v):
            return calum.raw("post", "apps", {"name": name, "package": of, "version": v, "org": org})["appId"]

        s = {"pipes": create("caller-pipes", PACKAGE, version), "app": create("caller", CALLER, "1.0.0"),
             "unlinked": create("caller-unlinked", CALLER, "1.0.0"), "runs": []}
        calum.raw("put", f"apps/{s['app']}/links/jobs", {"app": s["pipes"]})
        _price(w)
        s["files"] = [calum.a.upload_file(s["pipes"], _data(30 + i, size))["id"] for i, size in enumerate(SIZES)]
        self._start(calum, s, "upgrade-1")
        return s

    def _call(self, p, s, app, key):
        args = {"app": s["pipes"], "pipeline": PIPELINE, "inputs": {"docs": s["files"]}, "key": key,
                "maxCost": AMPLE_COST}
        return p.call(app, "pipelineStart", args)["result"]

    def _start(self, p, s, key):
        run = self._call(p, s, s["app"], key)
        view = until("the app's pipeline run ends",
                     lambda: _ended(p.cli("cloud", "compute", "pipeline", "get", s["pipes"], run)), 180)
        eq(view["state"], "succeeded", f"the app's pipeline run {run}")
        s["runs"].append({"id": run, "key": key, "summary": _summary(view)})

    def check(self, w, s):
        calum = person(w, "calum")
        for r in s["runs"]:
            view = calum.cli("cloud", "compute", "pipeline", "get", s["pipes"], r["id"])
            eq(_summary(view), r["summary"], f"pipeline run {r['id']}")
            eq(view["caller"], {"kind": "app", "app": s["app"]}, f"the caller of run {r['id']}")
            seen = json.loads(calum.result(s["app"], "pipelineGet", {"app": s["pipes"], "run": r["id"]}))
            eq(_summary(seen), r["summary"], f"run {r['id']} as the app reads it")
        first = s["runs"][0]
        if w.phase != "mixed":  # a start is refused until every node runs the release that has it
            eq(self._call(calum, s, s["app"], first["key"]), first["id"], "the start repeated with its key")
        for what, f in (("start", lambda: self._call(calum, s, s["unlinked"], "upgrade-2")),
                        ("read", lambda: calum.result(s["unlinked"], "pipelineGet",
                                                    {"app": s["pipes"], "run": first["id"]}))):
            check(decision(f) != "ok", f"an app with nothing attached could {what} a run")

    def exercise(self, w, s):
        calum = person(w, "calum")
        self._start(calum, s, "upgrade-3")
        check(s["runs"][-1]["id"] != s["runs"][0]["id"], "a new key started a new run")
        self.check(w, s)


@case
class PipelineKeys(DeepCase):
    name = "pipeline-keys"
    area = "Keys"
    since = "1.0.0-rc.40"
    seeds = ("an API key scoped to the fan-out pipeline of one instance (and its file uploads), a second instance "
             "of the package; a run the key starts over files it uploaded")
    verifies = ("the key reads the run, whose caller it is; it is refused another instance, a start without a cost "
                "cap and the account; on the new release it starts another run, which succeeds")

    def populate(self, w):
        w.this_tree()
        kira = person(w, "kira")
        package, version = w.registry.publish(w.fixtures["pipelines"])
        kira.raw("post", "packages/install", {"package": package, "version": version})
        pipes, other = (kira.raw("post", "apps", {"name": n, "package": package, "version": version})["appId"]
                        for n in ("keyed-pipes", "unkeyed-pipes"))
        made = kira.raw("post", "auth/apikeys", {"label": "ingest", "apps": [pipes], "pipelines": [PIPELINE],
                                                 "methods": ["__blob"], "readOnly": False, "allowConfirm": False})
        _price(w)
        files = [kira.a.upload_file(pipes, _data(40 + i, size), key=made["key"])["id"] for i, size in enumerate(SIZES)]
        s = {"pipes": pipes, "other": other, "key": made["key"], "files": files, "runs": []}
        self._start(kira, s)
        return s

    def _begin(self, p, s, app, **extra):
        body = {"inputs": {"docs": s["files"]}, **extra}
        return p.http("POST", f"apps/{app}/pipelines/{PIPELINE}/runs", body, key=s["key"])

    def _start(self, p, s):
        run = self._begin(p, s, s["pipes"], maxCost=AMPLE_COST)["run"]
        view = until("the key's pipeline run ends", lambda: _ended(
            p.http("GET", f"apps/{s['pipes']}/pipeline-runs/{run}", key=s["key"])), 180)
        eq(view["state"], "succeeded", f"the key's pipeline run {run}")
        s["runs"].append({"id": run, "summary": _summary(view)})

    def check(self, w, s):
        kira = person(w, "kira")
        for r in s["runs"]:
            view = kira.http("GET", f"apps/{s['pipes']}/pipeline-runs/{r['id']}", key=s["key"])
            eq(_summary(view), r["summary"], f"pipeline run {r['id']}")
            eq(view["caller"]["kind"], "apiKey", f"the caller of run {r['id']}")
        refused("FORBIDDEN", lambda: self._begin(kira, s, s["other"], maxCost=AMPLE_COST), "another instance")
        refused("PIPELINE_KEY_ONLY", lambda: kira.http("GET", "auth/me", key=s["key"]), "the account")
        if w.phase != "mixed":  # a node still on the old release takes a start without a cap
            refused("MAX_COST_REQUIRED", lambda: self._begin(kira, s, s["pipes"]), "a start without a cap")

    def exercise(self, w, s):
        self._start(person(w, "kira"), s)
        self.check(w, s)


# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered("Pipelines", "Live pipeline events (`meroctl cloud compute pipeline watch`)",
            "the stream is many lines and the suite's meroctl runner reads one JSON answer; a stranger's refusal "
            "is covered, the stream itself by the cluster tests")
