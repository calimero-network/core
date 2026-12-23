"""
`Client.app(id)`: an app's methods, built at run time from the ABI its node
serves. Runs on the stand-in native client of test_openapi_client.py: no node.
"""

import importlib.util
import inspect
import json

import pytest

from calimero_client_py import CloudError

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
