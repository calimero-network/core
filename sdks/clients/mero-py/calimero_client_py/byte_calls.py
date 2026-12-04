"""Calls with a byte body and views read as a stream, as core's
`Client::call_with_body` and `Client::view_stream_to` do them. Both go through
the client's sealed channel and its error path; what is added here is the
byte body's headers and a `429`'s `Retry-After`. A stream is verified in the
native extension (core's `StreamReader`), a piece at a time."""

import base64
import io
import json
import secrets
import time
from typing import Any, Callable, Dict, Iterator, Mapping, NamedTuple, Optional
from urllib.parse import quote

from .openapi.api.apps import app_method
from .openapi.models import MethodResult
from .openapi.types import File
from .sealed import error_from
from .stream import STREAM_CONTENT_TYPE, StreamError

__all__ = ["ViewStream", "call_with_body", "view_stream"]

RETRY_AFTER_TRIES = 4  # sends of a request a `429` with `Retry-After` is retried across
RETRY_AFTER_MAX_SECS = 30  # the longest single wait; a longer `Retry-After` is raised


class _Answer(NamedTuple):
    status: int
    headers: Mapping[str, str]  # names lowercase
    body: Any  # the answer's bytes, or a stream


def _b64url(data: bytes) -> str:
    return base64.urlsafe_b64encode(data).rstrip(b"=").decode()


def _segment(value: str) -> str:
    return quote(value, safe="")


def _retry_after(answer: _Answer) -> Optional[int]:
    """The seconds a `429` asks to wait, when it names a bearable whole number."""
    value = answer.headers.get("retry-after", "")
    if answer.status != 429 or not value.isascii() or not value.isdigit():
        return None
    seconds = int(value)
    return seconds if seconds <= RETRY_AFTER_MAX_SECS else None


def _send(send: Callable[[], _Answer]) -> _Answer:
    """The answer to `send`, sent again after a `429` that says when; a
    refusal is raised as the client raises it."""
    for tries in range(1, RETRY_AFTER_TRIES + 1):
        answer = send()
        wait = _retry_after(answer)
        if wait is None or tries == RETRY_AFTER_TRIES:
            break
        time.sleep(wait)
    if answer.status >= 400:
        raise error_from(answer.status, answer.body)
    return answer


def call_with_body(
    client: Any,
    app: str,
    method: str,
    args: Any,
    data: bytes,
    idempotency_key: Optional[str] = None,
) -> MethodResult:
    """Call `method` of `app` with `data` as the request's byte body (at most
    16 MiB). The args travel in a header; the one idempotency key, minted when
    none is given, is sent again on every retry."""
    key = idempotency_key or f"node:c-{_b64url(secrets.token_bytes(16))}"
    header = _b64url(json.dumps(args, separators=(",", ":")).encode())
    # A `503` is sent again to the same node, then the next: the key makes it run once.
    http = client.api(repeatable=True, retry_unavailable=True).get_httpx_client()

    def send() -> _Answer:
        request = app_method._get_kwargs(
            _segment(app),
            _segment(method),
            body=File(payload=io.BytesIO(data)),
            x_calimero_args=header,
            idempotency_key=key,
        )
        response = http.request(**request)
        return _Answer(response.status_code, response.headers, response.content)

    return MethodResult.from_dict(json.loads(_send(send).body))


class ViewStream:
    """The parts of a streamed view, each yielded as it verifies. Yielded bytes
    may be a prefix until the iteration ends, when `size` and `sha256` (hex)
    hold what the record and trailer proved; discard them if it raises. A
    failed check is a `StreamError`, the node's refusal a `CloudError`."""

    size: Optional[int] = None
    sha256: Optional[str] = None

    def __init__(
        self,
        client: Any,
        app: str,
        method: str,
        args: Any,
        min_index: Optional[int],
    ):
        body: Dict[str, Any] = {"method": method, "args": args}
        if min_index is not None:
            body.update(minIndex=min_index, consistency="stale")
        path = f"/apps/{_segment(app)}/views"
        self._parts = self._read(client, path, json.dumps(body).encode())

    def __iter__(self) -> "ViewStream":
        return self

    def __next__(self) -> bytes:
        return next(self._parts)

    def _read(self, client: Any, path: str, body: bytes) -> Iterator[bytes]:
        headers = [("content-type", "application/json")]

        def send() -> _Answer:
            status, answered, content = client._native.open_stream(
                "POST", path, headers, body
            )
            return _Answer(status, {k.lower(): v for k, v in answered}, content)

        answer = _send(send)
        if answer.headers.get("content-type") != STREAM_CONTENT_TYPE:
            raise StreamError("BAD_ANSWER", "the view answered a value, not a stream")
        stream = answer.body
        while True:
            part = stream.read()
            if part is None:
                break
            yield part
        self.size, self.sha256 = stream.size, stream.sha256


def view_stream(
    client: Any,
    app: str,
    method: str,
    args: Any,
    min_index: Optional[int] = None,
) -> ViewStream:
    """Call the view `method` of `app`, which answers byte parts, and read them
    as each one verifies: `for part in view_stream(...)`. `min_index` reads on
    a node that applied it, else `503 NOT_CAUGHT_UP`."""
    return ViewStream(client, app, method, args, min_index)
