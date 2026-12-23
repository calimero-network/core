"""
CloudClient against a real 3-node merod cluster (Calimero 1.0).

Needs `merod` and the kv component from the core this SDK lives in, built as
e2e.yml builds them (from core's root):

    cargo build --release -p merod -p meroctl
    target/release/meroctl app build apps/fixture-kv --out target/app-components/kv.wasm

Paths default to the core tree this SDK sits in (sdks/clients/mero-py);
override with MEROD_BINARY (or MEROD_V2_BINARY) and KV_STORE_WASM. Skipped when the binary is missing.
"""

import json
import os
import shutil
import socket
import subprocess
import tempfile
import time
import urllib.request
from pathlib import Path

import pytest

from calimero_client_py import CloudClient, CloudError, SoftPasskey

# The core tree this SDK lives in (sdks/clients/mero-py/tests/ is four below it).
CORE = Path(__file__).resolve().parents[4]
BINARY = (
    os.environ.get("MEROD_BINARY")
    or os.environ.get("MEROD_V2_BINARY")
    or str(CORE / "target/debug/merod")
)
# The kv component (apps/fixture-kv), where e2e.yml builds it:
# `meroctl app build apps/fixture-kv --out target/app-components/kv.wasm`.
KV_STORE_WASM = os.environ.get(
    "KV_STORE_WASM",
    str(CORE / "target/app-components/kv.wasm"),
)
ORIGIN = "http://localhost:3000"

pytestmark = pytest.mark.skipif(
    not (Path(BINARY).exists() and Path(KV_STORE_WASM).exists()),
    reason="merod or the kv-store fixture is not built",
)


# MEROD_PORT_BASE keeps the clusters' ports in a range of their own (the next
# free one from it, counting up) when other clusters share the machine;
# otherwise the OS picks each.
_next_port = (
    int(os.environ["MEROD_PORT_BASE"]) if os.environ.get("MEROD_PORT_BASE") else None
)


def free_port() -> int:
    global _next_port
    if _next_port is None:
        with socket.socket() as s:
            s.bind(("127.0.0.1", 0))
            return s.getsockname()[1]
    while True:
        port, _next_port = _next_port, _next_port + 1
        with socket.socket() as s:
            try:
                s.bind(("127.0.0.1", port))
            except OSError:
                continue
        return port


class Cluster:
    def __init__(self, n: int = 3, flags=()):
        """`flags` are added to every node's `merod run`."""
        ports = [free_port() for _ in range(n)]
        self.urls = [f"http://127.0.0.1:{p}" for p in ports]
        peers = ",".join(f"{i + 1}={u}/" for i, u in enumerate(self.urls))
        logs = None if os.environ.get("MEROD_V2_LOGS") else subprocess.DEVNULL
        self.procs = []
        self.dirs = [tempfile.mkdtemp(prefix="merod-") for _ in ports]
        for i, (port, url) in enumerate(zip(ports, self.urls)):
            # `merod run FLAGS`: a node from flags alone, no `init`.
            args = [
                BINARY,
                "run",
                "--node-id",
                str(i + 1),
                "--listen",
                f"127.0.0.1:{port}",
                "--public-url",
                f"{url}/",
                "--data-dir",
                self.dirs[i],
                "--peers",
                peers,
                "--cluster",
                "py-test",
                "--dev",
                "--origins",
                ORIGIN,
            ]
            args += list(flags)
            if i == 0:
                args.append("--bootstrap")
            self.procs.append(subprocess.Popen(args, stdout=logs, stderr=logs))
        deadline = time.time() + 30
        while True:
            try:
                with urllib.request.urlopen(f"{self.urls[0]}/health", timeout=1) as r:
                    if json.load(r).get("systemLeader"):
                        break
            except OSError:
                pass
            if time.time() > deadline:
                self.stop()
                raise RuntimeError("cluster did not start")
            time.sleep(0.2)
        # Let the leader register nodes and mint the first session key.
        time.sleep(1.5)

    def client(self, i: int, allow_mock: bool = True) -> CloudClient:
        return CloudClient(self.urls[i], allow_mock=allow_mock)

    def stop(self, i=None):
        for j in range(len(self.procs)) if i is None else [i]:
            p = self.procs[j]
            if p is not None:
                p.kill()
                p.wait()
                self.procs[j] = None
        # The whole cluster stopped: its data goes too (a single node stopped
        # for a failover test keeps its directory).
        if i is None:
            for d in self.dirs:
                shutil.rmtree(d, ignore_errors=True)


@pytest.fixture(scope="module")
def cluster():
    c = Cluster(3)
    yield c
    c.stop()


@pytest.fixture(scope="module")
def wasm() -> bytes:
    return Path(KV_STORE_WASM).read_bytes()


def person(cluster, i, name):
    c = cluster.client(i)
    pk = SoftPasskey("localhost", ORIGIN)
    c.sign_up(pk, name)
    return c, pk


def code(e: CloudError) -> str:
    return e.args[2]


def test_refuses_a_mock_quote_unless_allowed(cluster):
    with pytest.raises(CloudError, match="mock quote refused"):
        cluster.client(0, allow_mock=False).post("auth/passkey/login/begin")


def test_sign_up_deploy_call_view_confirm(cluster, wasm):
    alice, pk = person(cluster, 0, "alice")
    me = alice.json.auth.me()
    assert me["via"] == "session"

    # The same passkey signs in on another node.
    again = cluster.client(1)
    s = again.sign_in(pk)
    assert s["accountId"] == me["accountId"]

    bundle = alice.json.packages.bundle_put(body=wasm)["hash"]
    # `confirmMethods` is not in core's document for `POST /apps`, so the
    # facade cannot send it: the generic path call does.
    app = alice.post(
        "apps", {"name": "kv", "bundle": bundle, "confirmMethods": ["clear"]}
    )["appId"]

    r = alice.json.apps.call(
        app=app, method="set", args={"key": "a", "value": "1"}, idempotency_key="k1"
    )
    assert r["index"] > 0
    assert len(r["events"]) == 1
    replay = alice.json.apps.call(
        app=app, method="set", args={"key": "a", "value": "1"}, idempotency_key="k1"
    )
    assert replay["index"] == r["index"]
    # The key spent on other arguments is refused.
    with pytest.raises(CloudError) as e:
        alice.json.apps.call(
            app=app,
            method="set",
            args={"key": "a", "value": "other"},
            idempotency_key="k1",
        )
    assert code(e.value) == "IDEMPOTENCY_KEY_REUSED"

    assert (
        again.json.apps.view(app=app, method="get", args={"key": "a"})["result"] == "1"
    )
    assert (
        again.json.apps.view(
            app=app,
            method="get",
            args={"key": "a"},
            consistency="stale",
            min_index=r["index"],
        )["result"]
        == "1"
    )

    events = alice.events(app, limit=1, timeout=5)
    assert len(events) == 1 and events[0]["kind"]

    # Past the 10 000 events a node keeps: the reset takes no place of the limit, so a reader
    # that asks for one event at a time from behind the ring still gets one.
    for _ in range(10):
        alice.json.apps.call(app=app, method="fill", args={"n": 1000, "size": 1})
    reset, event = alice.events(app, limit=1, timeout=5)
    assert reset == {"id": "", "kind": "events-reset", "data": {}}
    assert event["id"] and event["kind"] == "Inserted"

    # A confirm method needs a fresh passkey assertion over the exact call.
    with pytest.raises(CloudError) as e:
        alice.json.apps.call(app=app, method="clear", args={})
    assert code(e.value) == "CONFIRM_REQUIRED"
    alice.json.apps.call(app=app, method="clear", args={}, confirm=pk)
    assert alice.json.apps.view(app=app, method="len")["result"] == 0

    # Others cannot reach an owner-only app.
    bob, _ = person(cluster, 2, "bob")
    with pytest.raises(CloudError) as e:
        bob.json.apps.call(app=app, method="set", args={"key": "x", "value": "y"})
    assert code(e.value) == "NOT_FOUND"

    # A read-only API key reads, never writes.
    # An API key is approved with the account's passkey (412 first).
    with pytest.raises(CloudError) as e:
        alice.post("auth/apikeys", {"readOnly": True, "apps": [app]})
    assert code(e.value) == "CONFIRM_REQUIRED"
    key = alice.json.auth.apikey_create(read_only=True, apps=[app], confirm=pk)["key"]
    agent = cluster.client(2)
    agent.use_api_key(key)
    agent.json.apps.view(app=app, method="len")
    with pytest.raises(CloudError) as e:
        agent.json.apps.call(app=app, method="set", args={"key": "x", "value": "y"})
    assert code(e.value) == "FORBIDDEN"

    # Refresh rotates the session, and a saved session can be reused.
    fresh = alice.refresh()
    assert fresh["sessionToken"] != s["sessionToken"]
    later = cluster.client(1)
    later.use_session(fresh)
    assert later.json.auth.me()["accountId"] == me["accountId"]


def test_organizations_gate_apps(cluster, wasm):
    alice, alice_pk = person(cluster, 0, "alice-org")
    bob, _ = person(cluster, 1, "bob-org")
    bob_id = bob.json.auth.me()["accountId"]
    org = alice.post("orgs", {"name": "Acme"})["orgId"]
    team = alice.post(f"orgs/{org}/teams", {"name": "eng", "join": "invite"})["teamId"]
    # An invite grants access: the node asks for the inviter's passkey first.
    with pytest.raises(CloudError) as e:
        alice.post(f"orgs/{org}/invites", {"role": "member", "teams": [team]})
    assert code(e.value) == "CONFIRM_REQUIRED"
    token = alice.post_confirmed(
        f"orgs/{org}/invites", {"role": "member", "teams": [team]}, alice_pk
    )["token"]
    bob.post(f"invites/{token}/redeem")

    app = alice.json.apps.create(
        name="team-kv",
        bundle=alice.json.packages.bundle_put(body=wasm)["hash"],
        **{"org": org},
    )["appId"]
    bob.json.apps.call(app=app, method="set", args={"key": "from", "value": "bob"})

    # A DELETE with no body is asked for the passkey; one carrying a proof
    # (here a stale one) is judged on that proof: the body reaches the node.
    with pytest.raises(CloudError) as e:
        alice.delete(f"orgs/{org}/members/{bob_id}")
    assert code(e.value) == "CONFIRM_REQUIRED"
    stale = {"confirm": {"challengeId": "1.none", "assertion": {}}}
    with pytest.raises(CloudError) as e:
        alice.delete(f"orgs/{org}/members/{bob_id}", stale)
    assert code(e.value) != "CONFIRM_REQUIRED", e.value.args
    alice.delete_confirmed(f"orgs/{org}/members/{bob_id}", alice_pk)
    time.sleep(0.3)
    with pytest.raises(CloudError) as e:
        bob.json.apps.call(app=app, method="set", args={"key": "x", "value": "y"})
    assert code(e.value) == "NOT_FOUND"


def test_a_second_passkey_is_another_device(cluster):
    laptop, laptop_key = person(cluster, 0, "alice-devices")
    phone_key = SoftPasskey()
    # Approved by a passkey the account already has, never the new one.
    with pytest.raises(ValueError):
        laptop.add_passkey(phone_key, phone_key)
    cred = laptop.add_passkey(phone_key, laptop_key)
    phone = cluster.client(1)
    phone.sign_in(phone_key)
    a, b = laptop.json.auth.me(), phone.json.auth.me()
    assert a["accountId"] == b["accountId"]
    assert b["passkeyId"] == cred != a["passkeyId"]


def test_keeps_serving_after_a_node_dies(cluster, wasm):
    alice, pk = person(cluster, 1, "alice-failover")
    app = alice.json.apps.create(
        name="kv-ha", bundle=alice.json.packages.bundle_put(body=wasm)["hash"]
    )["appId"]
    alice.json.apps.call(app=app, method="set", args={"key": "k", "value": "v"})
    cluster.stop(0)
    other = cluster.client(2)
    other.sign_in(pk)
    for _ in range(40):
        try:
            other.json.apps.call(
                app=app,
                method="set",
                args={"key": "k2", "value": "v2"},
                idempotency_key="after-failover",
            )
            break
        except CloudError:
            time.sleep(0.25)
    else:
        pytest.fail("no write after failover")
    assert (
        other.json.apps.view(app=app, method="get", args={"key": "k"})["result"] == "v"
    )
