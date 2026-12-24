"""Deep cases: compute runs, jobs (their steps, pins, deliveries and receipts) and API keys held
to some of a compute app's methods.

Each reads back what a run or a job meant, not only that a row is there: a run's record, its
outcome as the result method recorded it and its output's bytes; a job's state, the files it
delivered and what its final delivery said, and its signed receipt's body (sealed at apply, so a
roll changes none of it); a key held to some methods still calls only those.
"""

from __future__ import annotations

import base64
import hashlib
import json

from rv2 import items, next_page
from upgrade_deep import (DeepCase, check, compute_app, decisions, eq, not_covered, person,
                          refused, same_decisions, scrub, subset, until)
from upgrade_path import case

AREA = "Compute and jobs"
# A finite job's budget, as a caller states it (`maxUsage`): more than its ticks and steps take.
BUDGET = {"fuel": "1000000000000", "wallMs": "900000"}
# The budget of a job that runs until it is cancelled: `endless` starts a `linger` step on every
# tick, each cut by its wall cap; this covers the whole run, well under `MAX_JOB_RUNS`.
ENDLESS_BUDGET = {"fuel": "1000000000000000", "wallMs": "86400000"}
JOB_WAIT = 240  # a job's ticks and steps on a job node, and its final delivery
RUN_WAIT = 300  # a run to its wall cap (`linger`: 120 s), retried once on another job node
ACTIVE = ("queued", "running")


def payload(tag: str, size: int) -> bytes:
    """`size` deterministic bytes named by `tag` (sha256 counter stream)."""
    out, n = bytearray(), 0
    while len(out) < size:
        out += hashlib.sha256(tag.encode() + n.to_bytes(8, "big")).digest()
        n += 1
    return bytes(out[:size])


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def exported(p, app, file_id) -> str:
    """The SHA-256 of the app's file `file_id` as its owner exports it (`POST /apps/{app}/export/{ref}`):
    the fixture's release declares no bytes egress, so its own views may not read a file's bytes."""
    return p.a.file_info(app, file_id)["sha256"]


def reading(w) -> bool:
    """Whether this phase reads the rolled cluster (after the roll, or after the restart): a check
    waits there for what may still be in flight to end, rather than accepting it in flight."""
    return w.phase.startswith("verify") or w.phase == "extend"


# ------------------------------------------------------------------ runs


def run_record(p, app, run) -> dict:
    """`GET /apps/{app}/runs/{run}` as the app's owner reads it, without what moves while it runs."""
    return scrub(p.get(f"apps/{app}/runs/{run}"), frozenset({"progress", "queue"}))


def outcome(p, app, run):
    """What the fixture's result method recorded for `run` (JSON), or None before it ran."""
    said = p.result(app, "outcome", {"run": run})
    return json.loads(said) if said else None


def ended_run(p, app, run, what) -> tuple[dict, dict]:
    """`run`'s record and recorded outcome, once it ended and the result method ran."""
    def ended():
        rec = run_record(p, app, run)
        check(rec["state"] not in ACTIVE, f"{what} is still {rec['state']}")
        said = outcome(p, app, run)
        check(said is not None, f"{what}'s result method has not run yet")
        return rec, said

    return until(f"{what} ends", ended, RUN_WAIT, every=1)


def returned(said: dict):
    """What a run's method returned, as its recorded outcome carries it (base64 of the JSON bytes)."""
    return json.loads(base64.b64decode(said["result"]))


def run_ids(p, app) -> list:
    """The ids `GET /apps/{app}/runs` lists, newest first (every page)."""
    ids, more = [], None
    while True:
        page = p.get(f"apps/{app}/runs" + (f"?{more}" if more else ""))
        ids += [r["run"] for r in items(page, "runs")]
        more = next_page(page, "before")
        if more is None:
            return ids


@case
class ComputeRuns(DeepCase):
    name = "compute-runs"
    area = AREA
    # Runs existed before, but 1.0.0-rc.46 changed their rows under a declared hard cutover (see the
    # `not_covered` below): it is the first release whose runs this tree reads, so a roll from an
    # earlier release seeds them after the roll.
    since = "1.0.0-rc.46"
    seeds = ("a compute app's runs, each ended: one done (its output kept by the result method), one failed by "
             "an app error, one stopped by its wall cap")
    verifies = ("each run's record (`GET /apps/{app}/runs/{run}`: method, state, inputs, attempts, final outcome, "
                "outputs, usage) and what the result method recorded, unchanged; the run list names the same runs "
                "in the same order; the done run's output reads the same bytes; on the new release a run over the "
                "old input hashes it as the old run did, and is listed first")

    def populate(self, w):
        runa = person(w, "runa")
        app = compute_app(runa, w, self.since, "runs")
        good = payload("compute-runs-good", 300_000)
        s = {"app": app, "input": runa.a.put_file(app, good), "runs": {}, "order": []}
        bad = runa.a.put_file(app, b"this input makes `check` fail")
        self._run(w, s, "done", "startDigest", {"inputs": [s["input"]["id"]]})
        self._run(w, s, "failed", "startCheck", {"inputs": [bad["id"]]})
        self._run(w, s, "wall-cap", "startRun", {"method": "spin"})
        r = s["runs"]
        eq(returned(r["done"]["outcome"]), [s["input"]["sha256"]], "the done run's result (its input's SHA-256)")
        eq((r["done"]["record"]["state"], r["failed"]["record"]["state"], r["wall-cap"]["record"]["state"]),
           ("done", "failed", "failed"), "how the three runs ended")
        return s

    def _run(self, w, s, label, method, args):
        runa = person(w, "runa")
        run = runa.call(s["app"], method, args)["result"]
        rec, said = ended_run(runa, s["app"], run, f"the {label} run")
        eq(said["status"], rec["state"], f"the {label} run's recorded outcome against its record")
        s["runs"][label] = {"run": run, "record": rec, "outcome": said}
        if rec["state"] == "done":
            s["runs"][label]["output"] = exported(runa, s["app"], said["output"])
            eq(s["runs"][label]["output"], said["sha256"], f"the {label} run's output against its recorded SHA-256")
        s["order"].insert(0, run)

    def check(self, w, s):
        runa = person(w, "runa")
        for label, r in s["runs"].items():
            subset(run_record(runa, s["app"], r["run"]), r["record"], f"the {label} run's record")
            eq(outcome(runa, s["app"], r["run"]), r["outcome"], f"the {label} run's recorded outcome")
            if "output" in r:
                eq(exported(runa, s["app"], r["outcome"]["output"]), r["output"],
                   f"the {label} run's output")
        eq(run_ids(runa, s["app"]), s["order"], "the app's runs, newest first")

    def exercise(self, w, s):
        self._run(w, s, "new-over-old", "startDigest", {"inputs": [s["input"]["id"]]})
        eq(returned(s["runs"]["new-over-old"]["outcome"]), returned(s["runs"]["done"]["outcome"]),
           "a run on the new release hashing the old release's input")


# ------------------------------------------------------------------ jobs


def submit(p, app, runner, yaml_id, budget=BUDGET) -> str:
    """A job of `runner` over the app's file `yaml_id`, submitted by `p` under `budget`: its id."""
    job = p.call(app, "submitJob", {"runner": runner, "yaml": yaml_id, "inputs": []}, max_usage=budget)["result"]
    check(isinstance(job, str) and job.startswith("j"), f"submitting a {runner} job answered {job!r}")
    return job


def job_state(p, app, job) -> str:
    return p.result(app, "jobState", {"job": job})


def receipt(p, app, job, version=1) -> dict:
    """`GET /apps/{app}/jobs/{job}/receipt` as the app's owner in a passkey session."""
    return p.get(f"apps/{app}/jobs/{job}/receipt?version={version}")


def ended_job(p, app, job, what) -> dict:
    """What job `job` reads once it ended and its final delivery reached the app: its state, what
    that delivery said (`end`), each file delivery and the file's SHA-256, and its receipt's bodies."""
    def ended():
        state = job_state(p, app, job)
        check(state not in ("running",), f"{what} is still {state}")
        said = p.result(app, "jobEnd", {"job": job})
        check(said is not None, f"{what}'s final delivery has not reached the app yet")
        return state, json.loads(said)

    state, end = until(f"{what} ends", ended, JOB_WAIT, every=1)
    eq(end["state"], state, f"{what}'s final delivery against its state")
    deliveries = []
    for index in range(end["delivered"]):
        said = json.loads(p.result(app, "delivery", {"job": job, "index": index}))
        deliveries.append({"said": said, "sha256": exported(p, app, said["files"][0])})
    r1 = until(f"{what}'s receipt", lambda: receipt(p, app, job), 60)
    r2 = receipt(p, app, job, 2)
    return {"id": job, "state": state, "end": end, "deliveries": deliveries, "receipt": r1["receipt"],
            "evidence": r2["receipt"]}


def check_job(p, app, j, what):
    """Job `j` reads as it did: its state; once ended, its final delivery, its delivered files and
    their bytes, and its receipt (version 1 and 2, which the app also reads in a view)."""
    eq(job_state(p, app, j["id"]), j["state"], f"{what}'s state")
    if j["state"] == "running":
        refused("JOB_NOT_ENDED", lambda: receipt(p, app, j["id"]), f"{what}'s receipt while it runs")
        return
    eq(json.loads(p.result(app, "jobEnd", {"job": j["id"]})), j["end"], f"{what}'s final delivery")
    for index, d in enumerate(j["deliveries"]):
        eq(json.loads(p.result(app, "delivery", {"job": j["id"], "index": index})), d["said"],
           f"{what}'s delivery {index}")
        eq(exported(p, app, d["said"]["files"][0]), d["sha256"], f"{what}'s delivered file {index}")
    subset(receipt(p, app, j["id"])["receipt"], j["receipt"], f"{what}'s receipt")
    subset(receipt(p, app, j["id"], 2)["receipt"], j["evidence"], f"{what}'s receipt with evidence")
    viewed = json.loads(p.result(app, "jobReceipt", {"job": j["id"], "evidence": False}))
    subset(viewed.get("receipt", viewed), j["receipt"], f"{what}'s receipt as the app reads it")


@case
class Jobs(DeepCase):
    name = "jobs"
    area = AREA
    since = "1.0.0-rc.46"
    seeds = ("a compute app's jobs: one finished over two steps (`chain`: its steps, its pin of the app's "
             "compute component, a delivered file and its final delivery), one failed by its runner, one still "
             "running (`endless`); in the mixed cluster, a compute run started and still in flight while the "
             "apps move")
    verifies = ("each job's state; a finished or failed job's final delivery (state, reason, counts), its delivered "
                "file as the app keeps it (name, submitter, bytes) and its receipt (runs, modules, deliveries, "
                "usage, state and reason, with and without evidence, over HTTP and in a view) unchanged; the "
                "running job still running with no receipt; the in-flight run ends and its result method records "
                "how; the app's run list holds no job run. On the new release: the running job cancelled by its "
                "submitter (cancelled, its receipt), the failed job resumed once (the new job names it, a second "
                "resume refused), and a new two-step job over the old release's file delivers the same bytes")

    def populate(self, w):
        joss = person(w, "joss")
        app = compute_app(joss, w, self.since, "jobs")
        files = {tag: joss.a.put_file(app, data) for tag, data in
                 (("chain", b"two steps"), ("bad", b"not the runner's yaml"), ("endless", b"endless"))}
        s = {"app": app, "files": files, "jobs": {}}
        endless = submit(joss, app, "endless", files["endless"]["id"], ENDLESS_BUDGET)
        s["jobs"]["finished"] = ended_job(joss, app, submit(joss, app, "chain", files["chain"]["id"]), "the chain job")
        s["jobs"]["failed"] = ended_job(joss, app, submit(joss, app, "runner", files["bad"]["id"]), "the failed job")
        s["jobs"]["running"] = {"id": endless, "state": "running"}
        self._meant(w, s)
        return s

    def _meant(self, w, s):
        """What the seeded jobs must mean, judged once when they are made (`check` then holds them to it)."""
        joss = person(w, "joss")
        done, failed = s["jobs"]["finished"], s["jobs"]["failed"]
        eq((done["state"], done["end"]), ("finished", {"state": "finished", "reason": None, "delivered": 1,
                                                       "dropped": 0, "droppedCodes": []}), "the chain job's end")
        said = done["deliveries"][0]["said"]
        eq((said["name"], said["submitter"], said["via"]), ("out.txt", joss.id, None), "the chain job's delivery")
        eq(done["deliveries"][0]["sha256"], sha256(b"two steps!!"), "the chain job's file: each step appended once")
        r = done["receipt"]
        eq((r["state"], r["runner"], [d["name"] for d in r["deliveries"]]), ("finished", "chain", ["out.txt"]),
           "the chain job's receipt")
        eq([x["run"].split(":")[1] for x in r["runs"]], ["t0", "s0.0", "t1", "s1.0", "t2"],
           "the chain job's runs in its receipt: three ticks and two steps")
        check(set(r["modules"]) == {"self"}, f"the chain job's pins: {r['modules']}")
        eq((failed["state"], failed["end"]["reason"], failed["receipt"].get("reason")),
           ("failed", "RUNNER_FAILED", "RUNNER_FAILED"), "the failed job")
        eq(job_state(joss, s["app"], s["jobs"]["running"]["id"]), "running", "the endless job")

    def check(self, w, s):
        joss = person(w, "joss")
        for label, j in s["jobs"].items():
            check_job(joss, s["app"], j, f"the {label} job")
        listed = run_ids(joss, s["app"])
        check(not [r for r in listed if ":" in r], f"a job's run is listed among the app's runs: {listed}")
        if "inflight" in s:
            self._inflight(w, s, listed)

    def during_mix(self, w, s):
        self.check(w, s)
        if "inflight" not in s:
            # Started while the apps move, so it is in flight across the rest of the roll (`linger`
            # runs until its wall cap ends it).
            joss = person(w, "joss")
            s["inflight"] = {"run": joss.call(s["app"], "startRun", {"method": "linger"})["result"]}
            rec = run_record(joss, s["app"], s["inflight"]["run"])
            eq(rec["method"], "linger", "the in-flight run")
            w.note(f"jobs: started the in-flight run {rec['run']} in the mixed cluster ({rec['state']})")

    def _inflight(self, w, s, listed):
        joss = person(w, "joss")
        f = s["inflight"]
        check(f["run"] in listed, f"the in-flight run {f['run']} is not listed: {listed}")
        if "record" not in f:
            rec = run_record(joss, s["app"], f["run"])
            if rec["state"] in ACTIVE and not reading(w):
                return
            rec, said = ended_run(joss, s["app"], f["run"], "the in-flight run")
            w.note(f"jobs: the in-flight run {f['run']} ended {rec['state']} ({rec.get('final')}), "
                   f"attempts on job nodes {[a['node'] for a in rec['attempts']]}")
            check(rec["state"] in ("failed", "cancelled"), f"the in-flight run never returns, yet: {rec}")
            eq(said["status"], rec["state"], "the in-flight run's recorded outcome against its record")
            f["record"], f["outcome"] = rec, said
        subset(run_record(joss, s["app"], f["run"]), f["record"], "the in-flight run's record")
        eq(outcome(joss, s["app"], f["run"]), f["outcome"], "the in-flight run's recorded outcome")

    def exercise(self, w, s):
        joss = person(w, "joss")
        app, jobs = s["app"], s["jobs"]
        # The job that ran across the roll: cancelled by its submitter on the new release.
        eq(joss.call(app, "cancelJob", {"job": jobs["running"]["id"]})["result"], "ok", "cancelling the endless job")
        jobs["running"] = ended_job(joss, app, jobs["running"]["id"], "the endless job")
        eq((jobs["running"]["state"], jobs["running"]["end"]["state"], jobs["running"]["receipt"]["state"]),
           ("cancelled",) * 3, "the endless job, cancelled")
        ran = jobs["running"]["receipt"]["runs"]
        w.note(f"jobs: the endless job ran {len(ran)} runs on job nodes {sorted({x.get('node') for x in ran}, key=str)}")
        # The old release's failed job, resumed once: its files and record outlived the roll.
        resumed = joss.call(app, "resumeJob", {"job": jobs["failed"]["id"]}, max_usage=BUDGET)["result"]
        check(isinstance(resumed, str) and resumed.startswith("j"), f"resuming the failed job answered {resumed!r}")
        jobs["resumed"] = ended_job(joss, app, resumed, "the resumed job")
        eq((jobs["resumed"]["state"], jobs["resumed"]["receipt"].get("resumedFrom")),
           ("failed", jobs["failed"]["id"]), "the resumed job")
        eq(joss.call(app, "resumeJob", {"job": jobs["failed"]["id"]}, max_usage=BUDGET)["result"],
           "JOB_NOT_RESUMABLE", "resuming the failed job again")
        # A new job over the old release's file.
        jobs["new"] = ended_job(joss, app, submit(joss, app, "chain", s["files"]["chain"]["id"]), "the new chain job")
        eq(jobs["new"]["deliveries"][0]["sha256"], sha256(b"two steps!!"), "the new chain job's file")


# ------------------------------------------------------------------ keys


@case
class JobScopedKeys(DeepCase):
    name = "job-scoped-keys"
    area = "Keys"
    since = "1.0.0-rc.46"
    seeds = ("API keys on a compute app with a finished job: one held to the methods `jobState` and `jobEnd`, "
             "one read-only")
    verifies = ("each key allowed and refused exactly as before: the scoped key reads the job's state and end but "
                "neither another view, a submit, a cancel, a resume, the receipt route nor the cancel route; the "
                "read-only key reads and submits nothing; what the scoped key reads is the job as it ended")

    def populate(self, w):
        kes = person(w, "kes")
        app = compute_app(kes, w, self.since, "keyed-jobs")
        yaml = kes.a.put_file(app, b"steps: []")
        job = submit(kes, app, "runner", yaml["id"])
        until("the job finishes", lambda: eq(job_state(kes, app, job), "finished", "the job"), JOB_WAIT, every=1)
        until("its final delivery", lambda: check(kes.result(app, "jobEnd", {"job": job}), "no final delivery yet"),
              JOB_WAIT, every=1)

        def mk(label, **body):
            return kes.raw("post", "auth/apikeys", {"label": label, "allowConfirm": False, **body})["key"]

        s = {"app": app, "yaml": yaml["id"], "job": job,
             "keys": {"scoped": mk("job-reads", apps=[app], methods=["jobState", "jobEnd"], readOnly=False),
                      "ro": mk("job-ro", apps=[app], readOnly=True)}}
        s["end"] = kes.result(app, "jobEnd", {"job": job}, key=s["keys"]["scoped"])
        s["decisions"] = self._decide(w, s)
        for k in ("scoped reads jobState", "scoped reads jobEnd", "ro reads jobState"):
            eq(s["decisions"][k], "ok", k)
        for k in ("scoped reads outcome", "scoped submits", "scoped cancels", "scoped resumes", "ro submits"):
            check(s["decisions"][k] != "ok", f"{k}: allowed on the release it was made on")
        return s

    def _decide(self, w, s):
        kes = person(w, "kes")
        app, job, k = s["app"], s["job"], s["keys"]
        # The writes are judged at the gate, before the method runs; were one let through, a
        # `runner` job over this yaml finishes at once and the decision differs.
        submit_args = {"runner": "runner", "yaml": s["yaml"], "inputs": []}
        return decisions({
            "scoped reads jobState": lambda: kes.view(app, "jobState", {"job": job}, key=k["scoped"]),
            "scoped reads jobEnd": lambda: kes.view(app, "jobEnd", {"job": job}, key=k["scoped"]),
            "scoped reads outcome": lambda: kes.view(app, "outcome", {"run": "r0"}, key=k["scoped"]),
            "scoped submits": lambda: kes.call(app, "submitJob", submit_args, key=k["scoped"], max_usage=BUDGET),
            "scoped cancels": lambda: kes.call(app, "cancelJob", {"job": job}, key=k["scoped"]),
            "scoped resumes": lambda: kes.call(app, "resumeJob", {"job": job}, key=k["scoped"], max_usage=BUDGET),
            "scoped reads the receipt": lambda: kes.http("GET", f"apps/{app}/jobs/{job}/receipt", key=k["scoped"]),
            "scoped cancels by route": lambda: kes.http("POST", f"apps/{app}/jobs/{job}/cancel", key=k["scoped"]),
            "ro reads jobState": lambda: kes.view(app, "jobState", {"job": job}, key=k["ro"]),
            "ro submits": lambda: kes.call(app, "submitJob", submit_args, key=k["ro"], max_usage=BUDGET),
        })

    def check(self, w, s):
        kes = person(w, "kes")
        same_decisions(self._decide(w, s), s["decisions"], "keys held to a compute app's job methods")
        eq(kes.result(s["app"], "jobState", {"job": s["job"]}, key=s["keys"]["scoped"]), "finished",
           "the job's state, read with the scoped key")
        eq(kes.result(s["app"], "jobEnd", {"job": s["job"]}, key=s["keys"]["scoped"]), s["end"],
           "the job's final delivery, read with the scoped key")


@case
class PipelineScopedKeys(DeepCase):
    name = "pipeline-scoped-keys"
    area = "Keys"
    since = "1.0.0-rc.40"
    # 1.0.0-rc.46 removed pipelines: no release from it makes a key with a pipeline scope. On that
    # release such a key read back with every method, or not at all where its entry was replayed
    # (https://github.com/calimero-network/core/pull/6060 reads the scope again).
    until = "1.0.0-rc.46"
    seeds = ("API keys scoped to a compute app's pipelines (`pipelines`), one with no method and one with only "
             "`__blob`, as releases before 1.0.0-rc.46 made them")
    verifies = ("each key refused exactly as before, `403` by a key the node still knows, reading or writing the "
                "app or reaching another: a stored pipeline scope stays a restriction once the node runs no "
                "pipelines, neither dropped (every method allowed) nor lost with its entry (`401`)")

    def populate(self, w):
        pipa = person(w, "pipa")
        a = compute_app(pipa, w, self.since, "pipes-a")
        b = compute_app(pipa, w, self.since, "pipes-b")

        def mk(label, **body):
            return pipa.raw("post", "auth/apikeys", {"label": label, "apps": [a], "pipelines": ["nightly"],
                                                     "readOnly": False, "allowConfirm": False, **body})["key"]

        s = {"a": a, "b": b, "keys": {"pipelines": mk("pipelines"), "blob": mk("blob", methods=["__blob"])}}
        s["decisions"] = self._decide(w, s)
        allowed = sorted(name for name, d in s["decisions"].items() if d == "ok")
        check(not allowed, f"a key with a pipeline scope is allowed {allowed} on the release that made it")
        return s

    def _decide(self, w, s):
        pipa = person(w, "pipa")
        a, b, k = s["a"], s["b"], s["keys"]
        return decisions({
            "pipelines reads a": lambda: pipa.view(a, "done", key=k["pipelines"]),
            "pipelines writes a": lambda: pipa.call(a, "ping", key=k["pipelines"]),
            "pipelines reads b": lambda: pipa.view(b, "done", key=k["pipelines"]),
            "blob reads a": lambda: pipa.view(a, "done", key=k["blob"]),
            "blob writes a": lambda: pipa.call(a, "ping", key=k["blob"]),
        })

    def check(self, w, s):
        # Refused as before, by a key the node still knows: `403`, never `ok` (the scope dropped, every
        # method allowed) nor `401` (the key gone, its entry not replayed).
        same_decisions(self._decide(w, s), s["decisions"], "keys with a pipeline scope")
        eq(str(person(w, "pipa").result(s["a"], "done")), "0", "the app's count of results, as its owner reads it")


# What no case in this file seeds yet, and why (the matrix lists it as not covered).

not_covered(AREA, "A job submitted on 1.0.0-rc.45 or earlier (a runner's ticks only, its runs in the job's head "
            "`jobRuns` rows), read back or resumed after the roll",
            "1.0.0-rc.46 changed every row a job keeps (`jobSteps`, `jobPins`, `jobDeliveries`, `jobRuns`, the "
            "`slim` and `keptJobs` indexes) and the digest a job node signs its report over, under a declared hard "
            "cutover (`.github/upgrade-from`), so no cluster rolls across it with jobs; `jobs` seeds jobs from "
            "1.0.0-rc.46 on, and after the roll (this tree's compute fixture, `--compute-next`) when rolled from "
            "an earlier release")
not_covered(AREA, "A compute run made on 1.0.0-rc.45 or earlier (its record, its files and the run list) read back after "
            "the roll",
            "1.0.0-rc.46 dropped the runs' pipeline index and changed the rows a run keeps under a declared hard cutover "
            "(`.github/upgrade-from`): rolled from 1.0.0-rc.45 the old runs answer `404 no such run` and their inputs "
            "are no longer the app's files; `compute-runs` seeds runs from 1.0.0-rc.46 on")
not_covered(AREA, "Pipelines of the in-node pipeline engine: their definitions, runs, routes and package manifests",
            "1.0.0-rc.46 removed the engine under a declared hard cutover: no release from it makes or reads them, "
            "and no roll from an earlier release runs across the cutover; what a key's pipeline scope still means "
            "is `pipeline-scoped-keys`")
not_covered(AREA, "Compute you can test: `TestApp`'s compute runs (`take_compute_starts`, `deliver_compute`) and "
            "`merod local --job-nodes` / `meroctl local up --job-nodes`",
            "harness and local-cluster tooling: no stored data")
