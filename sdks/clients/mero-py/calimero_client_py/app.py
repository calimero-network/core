"""`client.app(id)`: an app's methods as Python methods, built from the
[ABI](https://calimero-network.github.io/core/build/app-abi/) its node serves.

The names, the arguments and the values are those of the client
`meroctl app codegen --lang python` writes for the same app
(`crates/app-abi/src/codegen/python.rs`), so code moves from one to the other
unchanged; only the generated one is typed.
"""

import difflib
import inspect
import json
import keyword
from typing import Any, Callable, Dict, Iterator, List, Optional, Set, Tuple

__all__ = ["App"]

_POSITIONAL = inspect.Parameter.POSITIONAL_OR_KEYWORD
_KEYWORD = inspect.Parameter.KEYWORD_ONLY


def _snake(name: str) -> str:
    """`roomId` as `room_id`, kept clear of Python's keywords."""
    out = ""
    for i, c in enumerate(name):
        if c.isupper():
            out += ("_" if i > 0 and not out.endswith("_") else "") + c.lower()
        else:
            out += c if c.isalnum() or c == "_" else "_"
    if not out or out[0].isdigit():
        out = "_" + out
    return out + "_" if keyword.iskeyword(out) or out == "self" else out


def _free(name: str, taken: Set[str]) -> str:
    """`name`, with `_` appended until it is not in `taken`, which it joins."""
    while name in taken:
        name += "_"
    taken.add(name)
    return name


def _client_callable(method: Dict[str, Any]) -> bool:
    """Whether a client calls it: not the node's or the app's own to call."""
    return method.get("kind") in ("call", "view") and not any(
        method.get(flag) for flag in ("computeResult", "jobDelivery", "allowAction")
    )


def _sender(
    client: Any, app: str, name: str, method: Dict[str, Any]
) -> Tuple[Callable[..., Any], List[str], bool]:
    """What sends `method`, given its `args` and the options given of those
    named, and whether it takes the request's body as `data`."""
    confirm = bool(method.get("confirm"))
    apps = client.json.apps
    if method["kind"] == "view" and not confirm:
        if not method.get("answersStream"):
            return (
                lambda args, **options: apps.view(
                    app=app, method=name, args=args, **options
                )["result"],
                ["consistency", "min_index"],
                False,
            )
        if method.get("publicView"):
            return (
                lambda args, **options: apps.public_view_read(
                    app=app,
                    method=name,
                    args=json.dumps(args, separators=(",", ":")),
                    **options,
                ),
                ["min_index"],
                False,
            )
        return (
            lambda args, **options: client.view_stream(app, name, args, **options),
            ["min_index"],
            False,
        )
    if method["kind"] == "call" and method.get("acceptsBody") and not confirm:
        return (
            lambda args, data, **options: client.call_with_body(
                app, name, args, data, **options
            ).result,
            ["idempotency_key"],
            True,
        )
    return (
        lambda args, passkey=None, **options: apps.call(
            app=app, method=name, args=args, confirm=passkey, **options
        )["result"],
        (["passkey"] if confirm else []) + ["idempotency_key"],
        False,
    )


def _method(
    client: Any, app: str, name: str, python_name: str, method: Dict[str, Any]
) -> Callable[..., Any]:
    """The Python method that sends `method`."""
    send, options, takes_body = _sender(client, app, name, method)
    taken = set(options) | ({"data"} if takes_body else set())
    # Required parameters first: Python wants defaults last.
    params = sorted(
        method.get("params") or [], key=lambda p: p[1].startswith("option<")
    )
    wire: Dict[str, str] = {}  # the Python name of each argument to the app's
    required, optional, types = [], [], []
    for param, kind in params:
        arg = _free(_snake(param), taken)
        wire[arg] = param
        types.append(f"    {arg}: {kind}")
        if kind.startswith("option<"):
            optional.append(inspect.Parameter(arg, _POSITIONAL, default=None))
        else:
            required.append(inspect.Parameter(arg, _POSITIONAL))
    if takes_body:
        required.append(inspect.Parameter("data", _POSITIONAL))
        types.append("    data: the request's body, as bytes")
    signature = inspect.Signature(
        required
        + optional
        + [inspect.Parameter(o, _KEYWORD, default=None) for o in options]
    )

    def run(*args: Any, **kwargs: Any) -> Any:
        given = signature.bind(*args, **kwargs).arguments
        # An argument left out is not sent: the app reads it as none.
        sent = {
            wire[k]: v
            for k, v in given.items()
            if k in wire
            and (v is not None or signature.parameters[k].default is not None)
        }
        extra = {k: v for k, v in given.items() if k not in wire and v is not None}
        return send(sent, **extra)

    about = method["kind"] + (", asks for a passkey" if method.get("confirm") else "")
    returns = method.get("returns") or "nothing"
    run.__signature__ = signature  # type: ignore[attr-defined]
    run.__name__ = run.__qualname__ = python_name
    run.__doc__ = "\n\n".join(
        part
        for part in (
            method.get("doc"),
            f"The app's {about} `{name}`, answering {returns}.",
            "Args:\n" + "\n".join(types) if types else None,
        )
        if part
    )
    return run


class App:
    """An app's methods: `client.app(id).room_count("r")`.

    Each method the app lets clients call is an attribute, in snake_case, and
    an item under the app's own name (`app["roomCount"]`), which also reaches
    one whose name starts with `_`. Values are as on the wire: `u64` and `i64`
    are decimal strings, `bytes` base64url. The methods are the release's the
    app ran when this was made; make another after an upgrade.
    """

    def __init__(self, client: Any, app: str, abi: Optional[Dict[str, Any]] = None):
        self._app = app
        self._methods: Dict[str, Callable[..., Any]] = {}
        taken: Set[str] = set()
        if abi is None:
            abi = client.json.apps.abi(app=app)["abi"]
        if abi is None:
            raise ValueError(f"the bundle app {app} runs embeds no ABI")
        for name, method in sorted(abi["methods"].items()):
            if not _client_callable(method):
                continue
            python_name = _free(_snake(name), taken)
            run = _method(client, app, name, python_name, method)
            self._methods[name] = run
            if not python_name.startswith("_"):
                setattr(self, python_name, run)

        def events(
            start: int = 0, limit: int = 100, timeout: float = 5.0
        ) -> List[Dict[str, Any]]:
            """The app's events from log index `start`: each `{"id", "kind", "data"}`."""
            return client.events(app, start, limit, timeout)

        setattr(self, "app_events" if "events" in taken else "events", events)

    def __getattr__(self, name: str) -> Any:
        message = f"the app has no method {name!r}"
        if not name.startswith("_"):
            public = [n for n in vars(self) if not n.startswith("_")]
            near = difflib.get_close_matches(name, public)
            message += f"; did you mean {', '.join(near)}?" if near else ""
        raise AttributeError(message)

    def __getitem__(self, name: str) -> Callable[..., Any]:
        return self._methods[name]

    def __iter__(self) -> Iterator[str]:
        """The app's own names of its methods."""
        return iter(self._methods)

    def __repr__(self) -> str:
        lines = [f"<App {self._app}>"]
        for name, run in self._methods.items():
            shown = [
                str(p)
                for p in inspect.signature(run).parameters.values()
                if p.kind is _POSITIONAL
            ]
            about = (run.__doc__ or "").splitlines()[0]
            called = run.__name__ if not run.__name__.startswith("_") else f"[{name!r}]"
            lines.append(f"  {called}({', '.join(shown)}): {about}")
        return "\n".join(lines)
