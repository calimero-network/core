"""
`Client.app(id)`: an app's methods, built at run time from the ABI its node
serves. Runs on the stand-in native client of test_openapi_client.py: no node.
"""

import base64
import importlib.util
import inspect
import json
from urllib.parse import parse_qs

import pytest

from calimero_client_py import CloudError, SoftPasskey

from test_byte_calls import METHOD_RESULT, VALID, client_on_stream, stream
from test_openapi_client import ROOT, Native, answer, client_on, refusal

APP_ABI = ROOT.parents[2] / "crates" / "app-abi" / "tests"
FIXTURES = sorted(p.name[: -len(".abi.json")] for p in APP_ABI.glob("fixtures/*.json"))


def app_with(methods, *answers):
    """An app of `methods` on a client, and what the client sent after its ABI."""
    native = Native(answer(200, {"abi": {"abiVersion": 1, "methods": methods}}))
    app = client_on(native).app("a 1")
    assert [(r["method"], r["path"]) for r in native.sent] == [
        ("GET", "/apps/a%201/abi")
    ]
    native.sent.clear()
    native.answers = list(answers)
    return app, native.sent


def view(*params, **flags):
    return {"kind": "view", "params": list(params), "returns": "string", **flags}


def call(*params, **flags):
    return {"kind": "call", "params": list(params), "returns": "string", **flags}


def shape(method):
    """A signature without its annotations, which only a generated client has."""
    return [
        (p.name, p.kind, p.default)
        for p in inspect.signature(method).parameters.values()
    ]


@pytest.mark.parametrize("name", FIXTURES)
def test_it_has_the_methods_of_the_client_codegen_writes(name):
    path = APP_ABI / "golden" / f"{name}.py"
    spec = importlib.util.spec_from_file_location(
        "golden_" + name.replace("-", "_"), path
    )
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    (cls,) = [
        c
        for n, c in vars(module).items()
        if n.endswith("Client") and c.__module__ == module.__name__
    ]
    generated = cls(None, "a")
    abi = json.loads((APP_ABI / "fixtures" / f"{name}.abi.json").read_text())
    app, _ = app_with(abi["methods"])

    def methods(of):
        return {n: shape(getattr(of, n)) for n in dir(of) if not n.startswith("_")}

    assert methods(app) == methods(generated)


def test_a_view_and_a_call_send_the_apps_own_names():
    app, sent = app_with(
        {
            "roomCount": view(["roomId", "string"], ["maxAge", "option<u32>"]),
            "book": call(["roomId", "string"]),
        },
        answer(200, {"index": 1, "result": "3", "receipt": {}}),
        answer(200, {"index": 2, "result": "b-1", "events": [], "receipt": {}}),
    )
    assert app.room_count("r", consistency="stale", min_index=4) == "3"
    assert app.book(room_id="r", idempotency_key="k") == "b-1"
    assert [(r["path"], r["body"]) for r in sent] == [
        (
            "/apps/a%201/views",
            {
                "method": "roomCount",
                "args": {"roomId": "r"},
                "consistency": "stale",
                "minIndex": 4,
            },
        ),
        (
            "/apps/a%201/intents",
            {"method": "book", "args": {"roomId": "r"}, "idempotencyKey": "k"},
        ),
    ]


def test_a_confirm_method_is_answered_with_the_passkey_given():
    challenge = refusal(
        412, "CONFIRM_REQUIRED", {"challengeId": "c", "challenge": "aGk"}
    )
    app, sent = app_with(
        {"wipe": call(confirm=True)},
        challenge,
        answer(200, {"index": 1, "result": "gone", "receipt": {}}),
    )
    assert app.wipe(passkey=SoftPasskey(), idempotency_key="k") == "gone"
    first, second = [r["body"] for r in sent]
    assert first == {"method": "wipe", "args": {}, "idempotencyKey": "k"}
    assert second["confirm"]["challengeId"] == "c"
    assert second["idempotencyKey"] == "k"


def test_a_method_that_takes_a_body_sends_the_bytes():
    app, sent = app_with(
        {"putFile": call(["fileName", "string"], acceptsBody=True)},
        answer(200, {**METHOD_RESULT, "result": "f-1"}),
    )
    assert app.put_file("a.txt", b"\x00bytes", idempotency_key="k") == "f-1"
    (r,) = sent
    assert r["path"] == "/apps/a%201/methods/putFile"
    assert r["raw"] == b"\x00bytes"
    assert r["headers"]["idempotency-key"] == "k"
    args = base64.urlsafe_b64decode(r["headers"]["x-calimero-args"] + "==")
    assert json.loads(args) == {"fileName": "a.txt"}


def test_a_streamed_view_is_read_in_parts():
    methods = {"readFile": view(["fileName", "string"], answersStream=True)}
    native, client = client_on_stream(stream(VALID))
    app = client.app("a", abi={"methods": methods})
    parts = app.read_file("a.txt", min_index=3)
    assert len(b"".join(parts)) == parts.size > 0
    assert native.sent[0]["path"] == "/apps/a/views"
    assert native.sent[0]["body"] == {
        "method": "readFile",
        "args": {"fileName": "a.txt"},
        "minIndex": 3,
        "consistency": "stale",
    }


def test_a_public_streamed_view_is_read_by_its_public_route():
    app, sent = app_with(
        {"logo": view(["pageId", "string"], answersStream=True, publicView=True)},
        (200, [("content-type", "application/octet-stream")], b"\x89PNG"),
    )
    assert app.logo("p 1") == b"\x89PNG"
    path, _, query = sent[0]["path"].partition("?")
    assert (sent[0]["method"], path) == ("GET", "/apps/a%201/public/logo")
    assert parse_qs(query) == {"args": ['{"pageId":"p 1"}']}


@pytest.mark.parametrize("method", [{"kind": "view"}, {"kind": "view", "params": None}])
def test_a_method_whose_abi_lists_no_params_takes_none(method):
    app, sent = app_with(
        {"count": method}, answer(200, {"index": 1, "result": "3", "receipt": {}})
    )
    assert app.count() == "3"
    assert sent[0]["body"] == {"method": "count", "args": {}}


def test_wrong_arguments_send_nothing():
    app, sent = app_with({"get": view(["key", "string"])})
    with pytest.raises(TypeError, match="missing a required argument: 'key'"):
        app.get()
    with pytest.raises(TypeError, match="unexpected keyword argument 'kye'"):
        app.get("a", kye="b")
    assert sent == []


def test_an_unknown_method_names_the_near_ones():
    app, _ = app_with({"roomCount": view()})
    with pytest.raises(AttributeError, match="room_count"):
        app.room_cuont
    with pytest.raises(AttributeError) as e:
        app.methods
    assert "_methods" not in str(e.value)
    assert not hasattr(app, "_repr_html_")


def test_a_name_python_keeps_is_reached_by_index_only():
    app, sent = app_with(
        {"__class__": view(), "_client": view()},
        answer(200, {"index": 1, "result": "x", "receipt": {}}),
    )
    assert type(app).__name__ == "App"
    assert [n for n in dir(app) if not n.startswith("_")] == ["events"]
    assert app["__class__"]() == "x"
    assert sent[0]["body"]["method"] == "__class__"


def test_a_notebook_reads_the_docs_of_a_method_and_of_the_app():
    app, _ = app_with(
        {
            "query": view(
                ["sql", "string"], ["limit", "option<u32>"], doc="One statement.\nMore."
            ),
            "tick": {"kind": "timer", "params": [], "every": "1m"},
        }
    )
    assert app.query.__doc__.startswith("One statement.\nMore.")
    assert "sql: string" in app.query.__doc__
    assert "query(sql, limit=None)" in repr(app)
    assert "One statement." in repr(app) and "tick" not in repr(app)


def test_the_nodes_refusal_is_raised_as_it_is():
    client = client_on(Native(refusal(404, "NOT_FOUND")))
    with pytest.raises(CloudError) as e:
        client.app("nope")
    assert e.value.args[1:3] == (404, "NOT_FOUND")


def test_a_given_abi_is_used_without_reading_the_nodes():
    # A key scoped to methods may call them but not read the ABI.
    native = Native(answer(200, {"index": 1, "result": "x", "receipt": {}}))
    app = client_on(native).app("a", abi={"methods": {"get": view(["key", "string"])}})
    assert app.get("k") == "x"
    assert [r["path"] for r in native.sent] == ["/apps/a/views"]


def test_an_app_without_an_abi_is_refused():
    client = client_on(Native(answer(200, {"bundle": "b", "abi": None})))
    with pytest.raises(ValueError, match="embeds no ABI"):
        client.app("a")
