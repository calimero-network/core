"""Unit tests of the upgrade-path runner itself, with no cluster:

    python3 -I crates/node/tests/fault/upgrade_runner_test.py
"""

from __future__ import annotations

import ast
import contextlib
import io
import json
import signal
import subprocess
import sys
import tarfile
import tempfile
import threading
import time
import unittest
from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from types import SimpleNamespace
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
import rollout  # noqa: E402
import rv2  # noqa: E402
import upgrade_deep  # noqa: E402
import upgrade_path  # noqa: E402
import upgrade_relay  # noqa: E402


def world(jobs):
    return upgrade_path.World(None, None, {}, upgrade_path.say, jobs=jobs)


def fake(name, body=None, group="", exclusive=False, step="seed"):
    """A case whose `step` runs `body(world)`."""
    attrs = {"name": name, "group": group, "exclusive": exclusive, step: lambda self, w: body and body(w)}
    return type(f"Fake_{name}", (upgrade_path.Case,), attrs)()


def run(cases, jobs, step="seed", fatal=False):
    """(results, what the run printed, whether it raised) of `step` over `cases`."""
    out, results, raised = io.StringIO(), [], None
    with contextlib.redirect_stdout(out):
        try:
            upgrade_path.run_step(world(jobs), cases, step, results, fatal=fatal)
        except upgrade_path.Failed as e:
            raised = str(e)
    return results, out.getvalue(), raised


class Spans:
    """When each case ran, from inside it."""

    def __init__(self):
        self.span, self.lock = {}, threading.Lock()

    def case(self, name, seconds=0.2, **kw):
        def body(w):
            start = time.time()
            time.sleep(seconds)
            with self.lock:
                self.span[name] = (start, time.time())
        return fake(name, body, **kw)

    def overlap(self, a, b):
        (a0, a1), (b0, b1) = self.span[a], self.span[b]
        return a0 < b1 and b0 < a1


class ListShapes(unittest.TestCase):
    """A list route answers `items`/`cursor` on this tree and a per-route key/`after` on a released node."""

    def test_rows_come_from_either_shape(self):
        self.assertEqual(rv2.items({"items": [1], "next": None}, "runs"), [1])
        self.assertEqual(rv2.items({"runs": [2], "next": None}, "runs"), [2])

    def test_the_next_page_uses_the_shape_the_page_came_in(self):
        self.assertEqual(rv2.next_page({"items": [], "next": "c"}, "after"), "cursor=c")
        self.assertEqual(rv2.next_page({"groups": [], "next": "c"}, "after"), "after=c")
        self.assertIsNone(rv2.next_page({"items": [], "next": None}, "after"))

    def test_an_upgrade_runs_apps_come_from_either_shape(self):
        here = {"items": [{"app": "a", "status": "done"}, {"app": "b", "status": "failed", "error": {}},
                          {"app": "c", "status": "pending", "target": {"package": "p", "version": "1"}}]}
        old = {"apps": ["a", "b", "c"], "done": ["a"], "failed": {"b": {}}, "targets": {"c": {"package": "p", "version": "1"}}}
        for run in (here, old):
            self.assertEqual(rv2.run_apps(run, "done"), ["a"])
            self.assertEqual(rv2.run_apps(run, "failed"), ["b"])
            self.assertEqual(rv2.run_apps(run, "pending"), ["c"])
            self.assertEqual(rv2.run_targets(run), {"c": {"package": "p", "version": "1"}})


class Concurrency(unittest.TestCase):
    def test_cases_of_a_phase_run_at_once_up_to_the_jobs(self):
        sp = Spans()
        t0 = time.time()
        run([sp.case(f"c{i}", 0.3) for i in range(4)], jobs=4)
        self.assertLess(time.time() - t0, 0.9)
        self.assertTrue(sp.overlap("c0", "c3"))

    def test_one_job_runs_them_one_by_one_in_order(self):
        sp = Spans()
        run([sp.case(f"c{i}", 0.05) for i in range(3)], jobs=1)
        self.assertFalse(sp.overlap("c0", "c1"))
        self.assertEqual(sorted(sp.span, key=lambda n: sp.span[n][0]), ["c0", "c1", "c2"])

    def test_the_jobs_bound_the_cases_at_once(self):
        now, peak, lock = [0], [0], threading.Lock()
        def body(w):
            with lock:
                now[0] += 1
                peak[0] = max(peak[0], now[0])
            time.sleep(0.1)
            with lock:
                now[0] -= 1
        run([fake(f"c{i}", body) for i in range(6)], jobs=2)
        self.assertEqual(peak[0], 2)

    def test_a_phase_can_take_fewer_jobs_than_the_world(self):
        now, peak, lock = [0], [0], threading.Lock()
        def body(w):
            with lock:
                now[0] += 1
                peak[0] = max(peak[0], now[0])
            time.sleep(0.05)
            with lock:
                now[0] -= 1
        with contextlib.redirect_stdout(io.StringIO()):
            upgrade_path.run_step(world(8), [fake(f"c{i}", body) for i in range(6)], "seed", [], jobs=3)
        self.assertEqual(peak[0], 3)

    def test_a_group_runs_in_order_and_never_at_once(self):
        sp = Spans()
        run([sp.case("a1", 0.1, group="a"), sp.case("a2", 0.1, group="a"), sp.case("b", 0.1)], jobs=4)
        self.assertFalse(sp.overlap("a1", "a2"))
        self.assertLess(sp.span["a1"][1], sp.span["a2"][0] + 1e-3)
        self.assertTrue(sp.overlap("a1", "b"))

    def test_an_exclusive_case_runs_alone_after_the_others(self):
        sp = Spans()
        run([sp.case("alone", 0.1, exclusive=True), sp.case("x", 0.2), sp.case("y", 0.2)], jobs=4)
        self.assertFalse(sp.overlap("alone", "x") or sp.overlap("alone", "y"))
        self.assertGreaterEqual(sp.span["alone"][0], max(sp.span["x"][1], sp.span["y"][1]) - 1e-3)

    def test_results_come_back_in_case_order(self):
        results, _, _ = run([fake("slow", lambda w: time.sleep(0.2)), fake("fast")], jobs=2)
        self.assertEqual([r["case"] for r in results], ["slow", "fast"])


class Reporting(unittest.TestCase):
    def test_a_failure_names_its_case_and_phase_and_the_others_still_run(self):
        def boom(w):
            raise upgrade_path.Failed("the roles differ")
        results, out, raised = run([fake("good"), fake("bad", boom), fake("also-good")], jobs=3)
        self.assertEqual({r["case"]: r["status"] for r in results}, {"good": "pass", "bad": "fail", "also-good": "pass"})
        self.assertIn("FAIL bad.seed (seed) in", out)
        self.assertIn("the roles differ", out)
        self.assertIsNone(raised)

    def test_a_case_log_is_printed_whole(self):
        def chatty(name):
            def body(w):
                for i in range(4):
                    w.note(f"{name} line {i}")
                    time.sleep(0.02)
            return fake(name, body)
        _, out, _ = run([chatty("p"), chatty("q"), chatty("r")], jobs=3)
        lines = [l.strip() for l in out.splitlines() if " line " in l]
        for name in "pqr":
            at = [i for i, l in enumerate(lines) if l.startswith(f"{name} ")]
            self.assertEqual(at, list(range(at[0], at[0] + 4)), lines)

    def test_a_fatal_step_stops_the_run_naming_the_case(self):
        ran = []
        def boom(w):
            raise upgrade_path.Failed("no seed")
        _, out, raised = run([fake("first", boom), fake("second", lambda w: ran.append(1))], jobs=1, fatal=True)
        self.assertIn("first.seed failed, so the run stops: Failed: no seed", raised)
        self.assertEqual(ran, [])

    def test_an_unexpected_error_prints_its_traceback_with_the_case(self):
        def broken(w):
            {}["missing"]
        _, out, _ = run([fake("odd", broken)], jobs=2)
        self.assertIn("KeyError", out)
        self.assertIn("FAIL odd.seed (seed)", out)


class Names(unittest.TestCase):
    def claims(self, a, b, group_a="", group_b=""):
        def claim(name, wait):
            def body(w):
                time.sleep(wait)
                w.claim(name)
            return body
        results, out, _ = run([fake("one", claim(a, 0), group=group_a), fake("two", claim(b, 0.1), group=group_b)], jobs=2)
        return {r["case"]: r for r in results}, out

    def test_two_cases_claiming_one_name_fail_naming_both(self):
        results, _ = self.claims("rob", "rob")
        self.assertEqual(results["one"]["status"], "pass")
        self.assertEqual(results["two"]["status"], "fail")
        self.assertRegex(results["two"]["error"], r"'rob' is used by both one and two")

    def test_different_names_do_not_collide(self):
        results, _ = self.claims("rob", "ron")
        self.assertEqual({r["status"] for r in results.values()}, {"pass"})

    def test_cases_of_one_group_may_share_a_name(self):
        results, _ = self.claims("rob", "rob", "g", "g")
        self.assertEqual({r["status"] for r in results.values()}, {"pass"})


def literal_names_by_case():
    """account name -> the cases (or groups) whose class bodies name it in `person`, `people` or `account`."""
    users: dict[str, set] = {}
    for path in sorted((Path(__file__).resolve().parent / "upgrade_cases").glob("[0-9]*.py")):
        for cls in [n for n in ast.parse(path.read_text()).body if isinstance(n, ast.ClassDef)]:
            group = next((n.value.value for n in cls.body if isinstance(n, ast.Assign)
                          and any(getattr(t, "id", "") == "group" for t in n.targets)), "")
            for call in [n for n in ast.walk(cls) if isinstance(n, ast.Call)]:
                f = call.func
                if getattr(f, "id", getattr(f, "attr", "")) in ("person", "people", "account"):
                    for a in call.args:
                        if isinstance(a, ast.Constant) and isinstance(a.value, str):
                            users.setdefault(a.value, set()).add(group or f"{path.name}:{cls.name}")
    return users


class CaseNames(unittest.TestCase):
    def test_no_two_cases_name_one_account(self):
        shared = {n: sorted(c) for n, c in literal_names_by_case().items() if len(c) > 1}
        self.assertEqual(shared, {}, "cases run at once: give each its own account names")

    def test_every_case_is_registered(self):
        left_out = []
        for path in sorted((upgrade_path.HERE / "upgrade_cases").rglob("[0-9]*.py")):
            classes = [c for c in ast.parse(path.read_text()).body if isinstance(c, ast.ClassDef)]
            for c in classes:
                named = any(ast.unparse(a).startswith("name = ") for a in c.body)
                if named and "case" not in {ast.unparse(d) for d in c.decorator_list}:
                    left_out.append(f"{path.name}: {c.name}")
        self.assertEqual(left_out, [], "a case without `@case` never runs")


class FakeFleet:
    """`placement` and `operate("move")` of a `Fleet`, over apps on nodes 1-3 and new nodes 4-6."""

    def __init__(self, apps, failing=()):
        self.replicas = {a: [1, 2, 3] for a in apps}
        self.failing = set(failing)
        self.lock = threading.Lock()
        self.inflight = self.peak = 0
        self.move_requests = Counter()

    def placement(self):
        with self.lock:
            return {"apps": [{"app": a, "replicas": list(r)} for a, r in self.replicas.items()],
                    "nodes": [{"id": i, "apps": 0} for i in range(1, 7)]}

    def operate(self, *args, node=None):
        _, app, _, target = args
        with self.lock:
            self.inflight += 1
            self.peak = max(self.peak, self.inflight)
        try:
            time.sleep(0.05)
            if app in self.failing:
                raise rv2.CliError(args, "refused\n")
            with self.lock:
                self.replicas[app] = [int(n) for n in target.split(",")]
        finally:
            with self.lock:
                self.inflight -= 1

    def on_new(self):
        return sorted(a for a, r in self.replicas.items() if set(r) <= {4, 5, 6})


class MoveApps(unittest.TestCase):
    def move(self, fleet, jobs, mixed=None):
        return rollout.move_apps(fleet, {1, 2, 3}, [4, 5, 6], lambda s: None, mixed, jobs=jobs)

    def test_the_first_app_moves_alone_then_the_mixed_checks_run_then_the_rest_move_at_once(self):
        fleet = FakeFleet([f"a{i:02}" for i in range(12)])
        seen = []
        moved = self.move(fleet, 4, lambda: seen.append((fleet.on_new(), fleet.inflight)))
        self.assertEqual(seen, [(["a00"], 0)])
        self.assertEqual(sorted(moved), sorted(fleet.replicas))
        self.assertEqual(len(fleet.on_new()), 12)
        self.assertEqual(fleet.peak, 4)

    def test_one_job_moves_them_one_by_one(self):
        fleet = FakeFleet([f"a{i}" for i in range(5)])
        self.move(fleet, 1)
        self.assertEqual(fleet.peak, 1)
        self.assertEqual(len(fleet.on_new()), 5)

    def test_a_refused_move_fails_the_roll_naming_the_app_after_the_others_moved(self):
        fleet = FakeFleet(["a0", "a1", "a2", "a3"], failing=["a2"])
        with mock.patch.object(rollout, "MOVE_TIMEOUT_S", 0.3), self.assertRaisesRegex(rollout.RolloutError, "a2"):
            self.move(fleet, 4)
        self.assertEqual(fleet.on_new(), ["a0", "a1", "a3"])
        self.assertEqual(fleet.move_requests["a0"], 1)
        self.assertGreater(fleet.move_requests["a2"], 1)

    def test_with_no_app_to_move_the_mixed_checks_still_run_once(self):
        ran = []
        self.move(FakeFleet([]), 4, lambda: ran.append(1))
        self.assertEqual(ran, [1])

    def test_each_choice_counts_toward_the_load_of_the_next(self):
        apps = [{"app": f"a{i}", "replicas": [1, 2, 3]} for i in range(4)]
        placement = {"nodes": [{"id": i, "apps": 0} for i in range(1, 8)]}
        plan = rollout._plan(apps, [4, 5, 6, 7], placement)
        loads = [sum(n in target for _, target in plan) for n in (4, 5, 6, 7)]
        self.assertEqual(loads, [3, 3, 3, 3])


class ThisTree(unittest.TestCase):
    def test_the_build_is_waited_for_once_however_many_cases_ask(self):
        calls = []
        w = upgrade_path.World(None, None, {}, upgrade_path.say, build=lambda: calls.append(1))
        w.this_tree()
        w.this_tree()
        self.assertEqual(calls, [1])

    def test_a_failed_build_fails_every_case_that_needs_it(self):
        def failed():
            raise upgrade_path.Failed("this tree's build failed (exit 101)")
        w = upgrade_path.World(None, None, {}, upgrade_path.say, build=failed)
        for _ in range(2):
            with self.assertRaisesRegex(upgrade_path.Failed, "exit 101"):
                w.this_tree()

    def test_a_tree_built_already_needs_no_wait(self):
        upgrade_path.World(None, None, {}, upgrade_path.say).this_tree()


class KvOfThisTree(unittest.TestCase):
    def test_a_case_reads_the_component_whole_while_another_unpacks_it(self):
        wasm = b"component"
        with tempfile.TemporaryDirectory() as d:
            mpk = Path(d) / "kv.mpk"
            with tarfile.open(mpk, "w") as tar:
                info = tarfile.TarInfo("app.wasm")
                info.size = len(wasm)
                tar.addfile(info, io.BytesIO(wasm))
            w = SimpleNamespace(fleet=SimpleNamespace(workdir=d), fixtures={"from_version": "1.0.0", "kv_next": mpk})
            opened = threading.Event()

            def slowly(path, data):
                with open(path, "wb") as f:
                    opened.set()
                    time.sleep(0.3)
                    f.write(data)

            def read():
                return upgrade_deep.kv_wasm(w, "1.0.1").read_bytes()

            with mock.patch.object(Path, "write_bytes", slowly), ThreadPoolExecutor(1) as pool:
                first = pool.submit(read)
                self.assertTrue(opened.wait(5))
                self.assertEqual([read(), first.result()], [wasm, wasm])


class WaitForBuild(unittest.TestCase):
    def status(self, text=None):
        path = Path(tempfile.mkdtemp()) / "build.status"
        if text is not None:
            path.write_text(text)
        return path

    def test_a_build_that_exits_zero_lets_the_roll_go_on(self):
        upgrade_path.wait_for_build(self.status("0\n"), timeout=1)

    def test_a_failed_build_fails_the_run_with_its_exit_status(self):
        with self.assertRaisesRegex(upgrade_path.Failed, r"build failed \(exit 101\)"):
            upgrade_path.wait_for_build(self.status("101\n"), timeout=1)

    def test_a_build_that_never_ends_fails_the_run(self):
        with self.assertRaisesRegex(upgrade_path.Failed, "did not end within"):
            upgrade_path.wait_for_build(self.status(), timeout=0.1)


class CarriedSession(unittest.TestCase):
    def test_one_address_holds_the_session_also_after_a_command_that_failed(self):
        with tempfile.TemporaryDirectory() as home:
            path = Path(home) / "meroctl" / "sessions.json"
            path.parent.mkdir()
            path.write_text(json.dumps({"u1": "first"}))

            def cli(node, *args, home):
                saved = json.loads(path.read_text())
                self.assertEqual(list(saved), [f"u{node}"])
                if node == 2:  # refreshed on the way, then refused
                    path.write_text(json.dumps({"u2": "refreshed"}))
                    raise rv2.CliError(args, "refused")
                return saved

            a = upgrade_path.Account.__new__(upgrade_path.Account)
            a.home, a.c = Path(home), mock.Mock(cli=cli, url=lambda n: f"u{n}")
            a.cli("whoami", node=1)
            with self.assertRaises(rv2.CliError):
                a.cli("whoami", node=2)
            self.assertEqual(a.cli("whoami", node=3), {"u3": "refreshed"})


class ViewRetry(unittest.TestCase):
    def person(self, outcomes):
        p = upgrade_deep.Person.__new__(upgrade_deep.Person)
        calls = iter(outcomes)

        def http(*a, **kw):
            o = next(calls)
            if isinstance(o, Exception):
                raise o
            return o

        p.http = http
        return p

    def test_timeout_is_retried(self):
        timeout = rv2.HttpError(503, {"error": "TIMEOUT"})
        with mock.patch.object(upgrade_deep.time, "sleep"):
            self.assertEqual(self.person([timeout, {"result": 1}]).view("app", "m"), {"result": 1})

    def test_other_refusal_is_not_retried(self):
        refused = rv2.HttpError(503, {"error": "CLUSTER_NOT_UPGRADED"})
        with self.assertRaises(rv2.HttpError):
            self.person([refused, {"result": 1}]).view("app", "m")

    def test_gives_up_after_the_tries(self):
        timeout = rv2.HttpError(503, {"error": "TIMEOUT"})
        with mock.patch.object(upgrade_deep.time, "sleep"), self.assertRaises(rv2.HttpError):
            self.person([timeout] * upgrade_deep.VIEW_TRIES).view("app", "m")


class BusyRetry(unittest.TestCase):
    def run_with(self, outcomes):
        calls = iter(outcomes)

        def f():
            o = next(calls)
            if isinstance(o, Exception):
                raise o
            return o

        with mock.patch.object(upgrade_deep.time, "sleep"):
            return upgrade_deep.retry_busy(f)

    def busy(self):
        return rv2.CliError(["raw"], "Error: 503 BUSY: too many components compiling at once: retry in a second")

    def test_busy_is_retried(self):
        self.assertEqual(self.run_with([self.busy(), "ok"]), "ok")

    def test_other_refusal_is_not_retried(self):
        with self.assertRaises(rv2.CliError):
            self.run_with([rv2.CliError(["raw"], "Error: 503 UNAVAILABLE: x"), "ok"])

    def test_gives_up_after_the_tries(self):
        with self.assertRaises(rv2.CliError):
            self.run_with([self.busy()] * upgrade_deep.BUSY_TRIES)


class IntoNewOrg(unittest.TestCase):
    def run_with(self, outcomes, clock=None):
        calls = mock.Mock(side_effect=[rv2.CliError(["raw"], f"Error: {o}") if o != "moved" else o for o in outcomes])
        with mock.patch.object(upgrade_deep, "time") as time:
            time.time.side_effect = clock or (lambda: 0)
            return upgrade_deep.into_new_org(calls)

    def test_both_answers_of_an_organization_not_ready_are_retried(self):
        self.assertEqual(self.run_with([*upgrade_deep.NEW_ORG_NOT_READY, "moved"]), "moved")

    def test_any_other_refusal_is_not_retried(self):
        for other in ("403 FORBIDDEN: only its manager may move an app", "503 UNAVAILABLE: x"):
            with self.assertRaises(rv2.CliError):
                self.run_with([other, "moved"])

    def test_gives_up_after_its_time(self):
        late = upgrade_deep.NEW_ORG_WAIT_S + 1
        with self.assertRaises(rv2.CliError):
            self.run_with([upgrade_deep.NEW_ORG_NOT_READY[0], "moved"], clock=[0, late])


class CallRetry(unittest.TestCase):
    """A call's `503 TIMEOUT` is sent again, under the same idempotency key, only to a node of the release
    rolled from: on this tree's nodes it fails the case, so a regression there is not hidden."""

    def person(self, release, outcomes):
        sent = []
        calls = iter(outcomes)

        def http(method, url, body, bearer, timeout):
            sent.append(body)
            o = next(calls)
            if isinstance(o, Exception):
                raise o
            return o

        p = upgrade_deep.Person.__new__(upgrade_deep.Person)
        p.key = "k"
        p.w = mock.Mock(fleet=mock.Mock(release={1: release}, url=lambda n: f"http://node{n}/"))
        p.a = mock.Mock(_send=lambda node, f, about=None: f(1))
        return p, sent, http

    def call(self, release, outcomes):
        p, sent, http = self.person(release, outcomes)
        with mock.patch.object(upgrade_deep, "_http", http), mock.patch.object(upgrade_deep.time, "sleep") as slept:
            try:
                return p.call("app", "m"), sent, slept
            except rv2.HttpError as e:
                return e, sent, slept

    TIMEOUT = rv2.HttpError(503, {"error": "TIMEOUT", "details": {"retryAfter": 2}})

    def test_a_timeout_on_the_release_rolled_from_is_sent_again_with_the_same_key(self):
        got, sent, slept = self.call(upgrade_path.FROM_RELEASE, [self.TIMEOUT, self.TIMEOUT, {"result": 1}])
        self.assertEqual(got, {"result": 1})
        keys = {b.get("idempotencyKey") for b in sent}
        self.assertEqual(len(sent), 3)
        self.assertEqual(len(keys), 1, sent)
        self.assertIsNotNone(keys.pop())
        slept.assert_called_with(2.0)

    def test_it_gives_up_after_the_tries(self):
        got, sent, _ = self.call(upgrade_path.FROM_RELEASE, [self.TIMEOUT] * upgrade_deep.OLD_RUN_TRIES)
        self.assertIsInstance(got, rv2.HttpError)
        self.assertEqual(len(sent), upgrade_deep.OLD_RUN_TRIES)

    def test_a_timeout_on_this_trees_node_is_not_sent_again(self):
        got, sent, _ = self.call(upgrade_path.TO_RELEASE, [self.TIMEOUT, {"result": 1}])
        self.assertIsInstance(got, rv2.HttpError)
        self.assertEqual(sent, [{"method": "m", "args": {}}])

    def test_another_refusal_on_the_release_rolled_from_is_not_sent_again(self):
        got, sent, _ = self.call(upgrade_path.FROM_RELEASE,
                                 [rv2.HttpError(503, {"error": "UNAVAILABLE"}), {"result": 1}])
        self.assertIsInstance(got, rv2.HttpError)
        self.assertEqual(len(sent), 1)


ORG_A, ORG_B, APP_A = "A" * 22, "B" * 22, "a" * 22


class HoldingFleet:
    """Five replica nodes: `ORG_A` held by 1-3, `ORG_B` by 3-5, app `APP_A` in `ORG_A`."""

    members = [1, 2, 3, 4, 5]
    paused: set = set()
    held = {ORG_A: {1, 2, 3}, ORG_B: {3, 4, 5}}

    def running(self):
        return self.members

    def ops_get(self, path, node=None):
        limit = int(path.split("limit=")[1].split("&")[0]) if "limit=" in path else 100
        if not 1 <= limit <= 100:  # the node's MAX_REPORT_PAGE
            raise rv2.HttpError(400, {"error": "BAD_LIMIT", "message": "limit is 1 to 100"})
        if path.startswith("ops/groups"):
            return {"items": [{"family": "tenant", "key": org, "role": "voter"}
                               for org, nodes in self.held.items() if node in nodes]
                    + [{"family": "root", "key": "", "role": "voter"}], "next": None}
        if path.startswith("ops/apps"):
            return {"items": [{"app": APP_A, "scope": {"kind": "org", "org": ORG_A}}], "next": None}
        raise AssertionError(path)


class Holders(unittest.TestCase):
    """The five-node leg sends a request about an organization first to a node holding no copy."""

    def holders(self):
        return upgrade_relay.Holders(HoldingFleet())

    def test_an_organizations_route_goes_first_to_a_node_without_a_copy(self):
        h = self.holders()
        self.assertEqual(h.order([1, 2, 3, 4, 5], f"orgs/{ORG_A}/members", "g"), [4, 5, 1, 2, 3])
        self.assertEqual(h.order([3, 4, 5, 1, 2], f"orgs/{ORG_B}", "g"), [1, 2, 3, 4, 5])
        self.assertEqual(h.steered, {"g": 2})

    def test_an_apps_route_goes_to_a_node_without_its_organization(self):
        self.assertEqual(self.holders().order([2, 3, 4, 5, 1], f"apps/{APP_A}/views", None), [4, 5, 2, 3, 1])

    def test_meroctl_arguments_naming_an_id_are_steered(self):
        h = self.holders()
        self.assertEqual(h.order([1, 2, 3, 4, 5], ("app", "export", APP_A, "--ref", "x"), "g"), [4, 5, 1, 2, 3])
        self.assertEqual(h.order([1, 2, 3, 4, 5], ("raw", "get", f"orgs/{ORG_B}/teams"), "g"), [1, 2, 3, 4, 5])

    def test_a_request_naming_two_organizations_goes_where_both_are_held(self):
        h = self.holders()
        move = ("raw", "post", f"apps/{APP_A}/move", f'{{"toOrg": "{ORG_B}", "bringMembers": true}}')
        self.assertEqual(h.order([1, 2, 3, 4, 5], move, "g"), [3, 1, 2, 4, 5])
        self.assertEqual(h.order([5, 4, 3, 2, 1], [f"apps/{APP_A}/move", f'{{"toOrg": "{ORG_B}"}}'], "g"),
                         [3, 5, 4, 2, 1])
        self.assertEqual(h.steered, {})

    def test_once_only_this_trees_nodes_run_a_request_naming_two_organizations_is_relayed(self):
        fleet = HoldingFleet()
        fleet.release = {n: "new" for n in fleet.members}
        h = upgrade_relay.Holders(fleet, ours="new")
        move = ("raw", "post", f"apps/{APP_A}/move", f'{{"toOrg": "{ORG_B}"}}')
        self.assertEqual(h.order([1, 2, 3, 4, 5], move, "g"), [4, 5, 1, 2, 3])
        fleet.release[1] = "old"
        self.assertEqual(h.order([1, 2, 3, 4, 5], move, "g"), [3, 1, 2, 4, 5])

    def test_an_organization_a_body_names_is_waited_for_until_it_is_placed(self):
        fleet = HoldingFleet()
        fleet.held = {ORG_A: {1, 2, 3}}  # ORG_B is made a moment ago: no node lists it yet
        h = upgrade_relay.Holders(fleet)
        calls = []

        def placed(_s):
            calls.append(1)
            fleet.held = {ORG_A: {1, 2, 3}, ORG_B: {3, 4, 5}}

        move = ("raw", "post", f"apps/{APP_A}/move", f'{{"toOrg": "{ORG_B}"}}')
        with mock.patch.object(upgrade_relay.time, "sleep", placed):
            self.assertEqual(h.order([1, 2, 3, 4, 5], move, "g"), [3, 1, 2, 4, 5])
        self.assertTrue(calls)

    def test_a_request_naming_nothing_keeps_the_accounts_order(self):
        h = self.holders()
        for about in (None, "auth/me", ("whoami",), "orgs/" + "Z" * 22):
            self.assertEqual(h.order([3, 4, 5, 1, 2], about, "g"), [3, 4, 5, 1, 2])
        self.assertEqual(h.steered, {})

    def test_a_refused_query_is_raised_not_read_as_holding_nothing(self):
        h = self.holders()
        with mock.patch.object(upgrade_relay, "PAGE", 1000), self.assertRaises(rv2.HttpError):
            h.order([1, 2, 3, 4, 5], f"orgs/{ORG_A}", "g")

    def test_relays_count_from_zero_after_a_restart_and_name_a_node_judging_without_a_copy(self):
        before = {1: (10, 0), 2: (5, 0), 3: (7, 1)}
        after = {1: (12, 0), 2: (1, 0), 3: (7, 3)}  # node 2 restarted
        self.assertEqual(upgrade_relay.since(before, after), (3, {3: 2}))


class RunningNodes(unittest.TestCase):
    def test_a_node_added_while_a_person_asks_which_run_is_no_error(self):
        fleet = object.__new__(rollout.Fleet)
        fleet.procs = {1: SimpleNamespace(poll=lambda: fleet.procs.setdefault(2, None))}
        self.assertEqual(fleet.running(), [1])


class DrainingRemoval(unittest.TestCase):
    """Removing an old node waits while its drain makes progress, and fails once it stalls."""

    class Fleet:
        def __init__(self, counts):
            self.counts = list(counts)

        def remove(self, i):
            if not self.counts:
                return
            n = self.counts.pop(0)
            raise rv2.CliError(("ops", "remove-node", str(i)),
                               f"Error: 409: node {i} is draining: {n} tenant or session groups still vote on it")

    def run_drain(self, counts, timeout):
        with mock.patch.object(rollout, "STEP_TIMEOUT_S", timeout), contextlib.redirect_stdout(io.StringIO()):
            rollout._remove_draining(self.Fleet(counts), 1, every=0.01)

    def test_a_drain_that_keeps_falling_is_waited_for_past_the_step_timeout(self):
        t0 = time.time()
        self.run_drain([9, 9, 8, 7, 6, 5, 4, 3, 2, 1], timeout=0.03)  # ten tries take longer than 0.03 s
        self.assertGreater(time.time() - t0, 0.03)

    def test_a_drain_that_stalls_fails(self):
        with self.assertRaises(rollout.RolloutError):
            self.run_drain([3] * 1000, timeout=0.05)

    def test_a_stalled_drain_names_how_each_node_sees_the_groups_left(self):
        class Hosting(self.Fleet):
            members = (5, 6)

            def remove(self, i):
                raise rv2.CliError(("ops", "remove-node", str(i)), f"Error: 503 UNAVAILABLE: node {i} is draining: "
                                   "2 tenant or session groups still vote on it (groups 4294967297, 4294967300); "
                                   "they are moving off it: retry in a moment")

            def ops_get(self, path, node=None):
                if node == 5:
                    raise rv2.HttpError(503, "down")
                return {"groups": [{"group": 4294967297, "role": "leader", "leader": 6, "term": 3,
                                    "voters": [6, 7, 8], "learners": [5]},
                                   {"group": 1, "role": "voter"}]}

        with mock.patch.object(rollout, "STEP_TIMEOUT_S", 0.02), contextlib.redirect_stdout(io.StringIO()), \
                self.assertRaises(rollout.RolloutError) as e:
            rollout._remove_draining(Hosting([]), 5, every=0.01)
        said = str(e.exception)
        self.assertIn("group 4294967297: 5: HttpError; 6: leader leader 6 term 3 voters [6, 7, 8] learners [5]", said)
        self.assertIn("group 4294967300: 5: HttpError", said)


class PeopleAtWork(unittest.TestCase):
    """What this tree's nodes fail a person fails the roll; what the release rolled from does is printed."""

    def world(self, up, call=lambda *_a, **_kw: None, view=lambda *_a, **_kw: {"result": "9"}):
        owner = SimpleNamespace(raw=lambda *_a: {"appId": "app"}, call=call, view=view)
        return SimpleNamespace(account=lambda _name: owner, members=lambda: list(up), phase="rollout",
                               registry=SimpleNamespace(publish=lambda _mpk: ("kv", "1.0.0")),
                               fixtures={"kv_from": "kv.mpk", "from_version": "1.0.0-old"},
                               fleet=SimpleNamespace(release={1: upgrade_path.FROM_RELEASE,
                                                              6: upgrade_path.TO_RELEASE}))

    def judged(self, asked, failures, kept="9", failure=None, served=True):
        """The result once one person was failed `failures` times with only node `asked` up."""
        failure = failure or rv2.HttpError(503, "app not hosted here")
        up = [1]
        w = self.world(up, call=mock.Mock(side_effect=failure), view=lambda *_a, **_kw: {"result": kept})
        people, requests = upgrade_path.people_at_work(w)
        up[:] = [asked]
        for _ in range(failures):
            with self.assertRaises(type(failure)):
                people.write(0, "app", "key", "1")
        people.acked["app", "key"] = 9
        if served:  # a new node answered somebody before an old one was last asked
            requests += [upgrade_path.Asked(0.0, at, 1, node, "get key of app", None) for at, node in ((1, 6), (2, 1))]
        out, results = io.StringIO(), []
        with contextlib.redirect_stdout(out):
            upgrade_path.people_served(w, people, requests, results)
        return results[0], out.getvalue()

    def test_two_failures_by_this_trees_node_fail_and_are_named(self):
        result, _ = self.judged(asked=6, failures=2)
        self.assertEqual(result["status"], "fail")
        self.assertIn("this tree's nodes, by person: {0: 2}", result["error"])
        self.assertRegex(result["error"], r"person 0 at node 6, [0-9:]{8}, set key of app: HttpError")

    def test_a_connection_this_trees_node_cut_counts(self):
        result, _ = self.judged(asked=6, failures=2, failure=ConnectionResetError("cut"))
        self.assertEqual(result["status"], "fail")

    def test_one_failure_passes(self):
        result, _ = self.judged(asked=6, failures=1)
        self.assertEqual(result["status"], "pass")

    def test_failures_by_the_release_rolled_from_are_printed(self):
        result, said = self.judged(asked=1, failures=2)
        self.assertEqual(result["status"], "pass")
        self.assertIn("failed by nodes of 1.0.0-old, by person: {0: 2}", said)

    def test_new_nodes_that_answer_nobody_beside_the_old_ones_fail(self):
        result, _ = self.judged(asked=1, failures=0, served=False)
        self.assertIn("answered nobody while the old ones were up", result["error"])

    def test_the_slowest_requests_are_printed(self):
        _, said = self.judged(asked=1, failures=1)
        self.assertRegex(said, r"slowest: 0\.0 s: person 0 at node 1, [0-9:]{8}, set key of app: HttpError")

    def test_a_lost_write_fails_whichever_release_took_it(self):
        result, _ = self.judged(asked=1, failures=0, kept="8")
        self.assertIn("acknowledged writes lost", result["error"])

    def test_every_other_person_goes_to_a_new_node_once_it_answers(self):
        up, joined = [1], []

        def view(*_a, node, **_kw):
            if node == 6 and not joined:
                raise rv2.HttpError(503, "this node could not catch up with the cluster")
            return {"result": "9"}

        people, requests = upgrade_path.people_at_work(self.world(up, view=view))
        up.append(6)
        people.read(1, "app", "key")
        joined.append(6)
        people.read(1, "app", "key")
        people.read(0, "app", "key")
        self.assertEqual([(a.who, a.node, a.failure) for a in requests], [(1, 1, None), (1, 6, None), (0, 1, None)])


class ShutDown(unittest.TestCase):
    """A removed node gets SIGTERM, and is killed only when it does not stop."""

    def stopped(self, on_term):
        code = f"import signal, time; signal.signal(signal.SIGTERM, {on_term}); print(1, flush=True); time.sleep(60)"
        p = subprocess.Popen([sys.executable, "-c", code], stdout=subprocess.PIPE)
        p.stdout.readline()
        fleet = SimpleNamespace(procs={1: p}, kill=lambda _i: (p.kill(), p.wait()))
        out = io.StringIO()
        with p.stdout, contextlib.redirect_stdout(out), mock.patch.object(rollout, "STOP_S", 1):
            rollout.Fleet.shut_down(fleet, 1)
        return p.returncode, out.getvalue()

    def test_a_node_that_stops_is_not_killed(self):
        self.assertEqual(self.stopped("lambda *_: exit(7)"), (7, ""))

    def test_a_node_that_is_dead_already_is_left_alone(self):
        fleet = SimpleNamespace(procs={1: None}, kill=mock.Mock())
        rollout.Fleet.shut_down(fleet, 1)

    def test_a_node_that_does_not_stop_is_killed(self):
        code, said = self.stopped("signal.SIG_IGN")
        self.assertEqual(code, -signal.SIGKILL)
        self.assertIn("node 1 did not stop within 1 s of SIGTERM: killed", said)


class SeededBackup(unittest.TestCase):
    """`restore-backup` seeds until the directory holds all the app's leader applied."""

    def seed(self, answers):
        """What `populate` returns when the one node answers `POST /ops/backup` with `answers`, in turn."""
        with mock.patch.object(upgrade_path, "CASES", []):
            cases = upgrade_path.load_cases(upgrade_path.HERE / "upgrade_cases")
        case = next(c for c in cases if c.name == "restore-backup")()
        rowan = mock.MagicMock()
        rowan.deploy.return_value = "app"
        rowan.result.side_effect = ["before the backup", "after the backup"]
        w = mock.Mock()
        w.members.return_value = [1]
        names = {"person": lambda *a: rowan, "kv_wasm": lambda w: b"", "ops": mock.Mock(side_effect=answers)}
        with mock.patch.dict(type(case).populate.__globals__, names), \
                mock.patch.object(type(case), "_newest_backup", lambda *a: "newest"), \
                mock.patch.object(upgrade_deep.time, "sleep"):
            return case.populate(w), names["ops"].call_count

    held = {"written": 1, "backedUp": ["system", "app"]}

    def test_a_snapshot_that_comes_late_is_asked_for_again(self):
        late = {"written": 1, "backedUp": ["system", "app"], "behind": [{"subject": "app", "index": 3, "applied": 5}]}
        none = {"written": 0, "backedUp": ["system"]}
        seeded, asked = self.seed([none, late, self.held])
        self.assertEqual((seeded["backup"], asked), ("newest", 3))

    def test_a_backup_another_case_wrote_first_counts(self):
        _, asked = self.seed([dict(self.held, written=0)])
        self.assertEqual(asked, 1)


if __name__ == "__main__":
    unittest.main()
