"""`call_with_body` and `view_stream` against the stream vectors core's
`calimero-client` builds (fixtures/stream-vectors.json): the same answers are
taken or refused here as there, each retry rule holds, and a long stream is
read in bounded memory.

The stream is verified by the native `VerifiedStream` (core's `StreamReader`),
fed here from Python chunks; the rest runs on the stand-in native client of
test_openapi_client.py: no node."""

import base64
import hashlib
import json
import os
import struct
import subprocess
import sys

import pytest

from calimero_client_py import CloudError, StreamError, byte_calls
from calimero_client_py._native import VerifiedStream
from calimero_client_py.stream import STREAM_CONTENT_TYPE

from test_openapi_client import ROOT, Native, _decoded, answer, client_on, refusal

VECTORS_PATH = ROOT / "tests" / "fixtures" / "stream-vectors.json"
VECTORS = json.loads(VECTORS_PATH.read_text())["vectors"]
VALID = bytes.fromhex(VECTORS[0]["wire"])
RECEIPT = {
    "app": "app",
    "index": 1,
    "resultHash": "00",
    "node": "n",
    "key": "k",
    "signature": "s",
}
METHOD_RESULT = {"index": 1, "result": None, "receipt": RECEIPT}


class StreamNative(Native):
    """As `Native`, and `open_stream` answers a scripted stream (a list of
    chunks) as the native client does: verified by `VerifiedStream`."""

    def open_stream(self, method, path, headers, body):
        status, answered, content = self._next(
            {
                "method": method,
                "path": path,
                "headers": dict((k.lower(), v) for k, v in headers),
                "body": _decoded(body),
            }
        )
        if isinstance(content, list):
            content = VerifiedStream.from_chunks(iter(content))
        return status, answered, content


def client_on_stream(*answers):
    native = StreamNative(*answers)
    return native, client_on(native)


def chunked(wire, size=1 << 20):
    return [wire[at : at + size] for at in range(0, len(wire), size)]


def stream(wire, size=1 << 20):
    return 200, [("content-type", STREAM_CONTENT_TYPE)], chunked(wire, size)


def retry_after(seconds):
    status, _, content = refusal(429, "RATE_LIMITED")
    headers = [("content-type", "application/json")]
    return status, headers + [("retry-after", seconds)], content


@pytest.fixture
def sleeps(monkeypatch):
    waited = []
    monkeypatch.setattr(byte_calls.time, "sleep", waited.append)
    return waited


def read_all(wire, chunk):
    """What `VerifiedStream` yields over `wire` cut into `chunk` bytes."""
    stream = VerifiedStream.from_chunks(iter(chunked(wire, chunk)))
    parts = []
    while (part := stream.read()) is not None:
        parts.append(part)
    return parts, (stream.size, stream.sha256)


def record(pieces, size=None, raw=None):
    body = (
        raw
        or json.dumps(
            {
                "size": sum(p["len"] for p in pieces) if size is None else size,
                "pieces": pieces,
            }
        ).encode()
    )
    return struct.pack(">I", len(body)) + body


def whole_piece(data):
    digest = hashlib.sha256(data).hexdigest()
    return {"segment": digest, "segmentLen": len(data), "offset": 0, "len": len(data)}


def wire_of(*parts):
    data = b"".join(parts)
    return (
        record([whole_piece(p) for p in parts]) + data + hashlib.sha256(data).digest()
    )


def drain(iterator):
    chunks = []
    try:
        for part in iterator:
            chunks.append(part)
    except Exception as error:
        return chunks, error
    return chunks, None


# ------------------------------------------------------------ the vectors


def test_the_vectors_are_the_ones_core_builds():
    core = ROOT.parents[2] / "crates" / "client" / "tests" / "fixtures"
    if not core.exists():
        pytest.skip("not inside core's tree")
    assert VECTORS_PATH.read_bytes() == (core / "stream-vectors.json").read_bytes()


CODES = {
    "valid": None,
    "empty": None,
    "bad_segment_hash": "TAMPERED",
    "bad_trailer": "TAMPERED",
    "ranged_bytes_altered": "TAMPERED",
    "no_trailer": "TAMPERED",
    "truncated_in_body": "TAMPERED",
    "truncated_in_record": "TAMPERED",
    "record_size_mismatch": "BAD_ANSWER",
    "bytes_after_trailer": "TAMPERED",
}


@pytest.mark.parametrize("chunk", [1, 7, 1 << 20])
@pytest.mark.parametrize("vector", VECTORS, ids=lambda v: v["name"])
def test_the_reader_takes_or_refuses_each_vector(vector, chunk):
    wire = bytes.fromhex(vector["wire"])
    if not vector["ok"]:
        with pytest.raises(StreamError) as raised:
            read_all(wire, chunk)
        assert raised.value.code == CODES[vector["name"]]
        return
    parts, (size, digest) = read_all(wire, chunk)
    assert b"".join(parts).hex() == vector["bytes"]
    assert (size, digest) == (len(vector["bytes"]) // 2, vector["sha256"])


def test_every_vector_has_its_refusal_named():
    assert set(CODES) == {v["name"] for v in VECTORS}


def test_the_reader_passes_a_piece_on_before_the_rest_arrives():
    head = len(VALID) - 32 - len(b"worldbcd")
    stream = VerifiedStream.from_chunks(iter([VALID[:head], VALID[head:]]))
    assert stream.read() == b"hello "
    assert stream.size is None


@pytest.mark.parametrize(
    "wire",
    [
        record([], raw=b"not json"),
        record([], raw=b'["a list"]'),
        record([], raw=b'{"size":0,"pieces":[]}'),
        record([], raw=b'{"size":true,"pieces":[{}]}'),
        record([whole_piece(b"a")], size=True),
        record([], raw=b'{"size":0,"pieces":5}'),
        record([whole_piece(b"ab")], size=3),
        record([{**whole_piece(b"ab"), "segment": "zz"}]),
        record([{**whole_piece(b"ab"), "segment": 5}]),
        record([{**whole_piece(b"ab"), "segmentLen": 1}]),
        record([{**whole_piece(b"ab"), "len": 0}]),
        record([{**whole_piece(b"ab"), "offset": -1}]),
        record([{**whole_piece(b"ab"), "len": 2.0}]),
        record([{**whole_piece(b"ab"), "segmentLen": (16 << 20) + 1}], size=2),
        record([], raw=b'{"size":1,"pieces":[5]}'),
        struct.pack(">I", (64 << 20) + 1),
    ],
    ids=lambda w: w[:24].hex(),
)
def test_the_reader_refuses_a_bad_record(wire):
    with pytest.raises(StreamError) as raised:
        read_all(wire, 1 << 20)
    assert raised.value.code == "BAD_ANSWER"


def test_the_reader_refuses_a_byte_after_the_trailer_in_a_later_chunk():
    stream = VerifiedStream.from_chunks(iter([VALID, b"x"]))
    with pytest.raises(StreamError) as raised:
        while stream.read() is not None:
            pass
    assert raised.value.code == "TAMPERED"


def test_the_reader_takes_an_empty_chunk_after_the_trailer():
    _, (size, _) = read_all(VALID, 1 << 20)
    stream = VerifiedStream.from_chunks(iter([VALID, b""]))
    while stream.read() is not None:
        pass
    assert stream.size == size


def test_the_reader_refuses_a_chunk_that_is_not_bytes():
    stream = VerifiedStream.from_chunks(iter(["text"]))
    with pytest.raises(TypeError):
        stream.read()


# ------------------------------------------------------------ view_stream


@pytest.mark.parametrize("size", [1, 7, 1 << 20])
@pytest.mark.parametrize("vector", VECTORS, ids=lambda v: v["name"])
def test_view_stream_yields_or_rejects_each_vector(vector, size):
    wire = bytes.fromhex(vector["wire"])
    _, client = client_on_stream(stream(wire, size))
    view = client.view_stream("app", "read", {})
    chunks, error = drain(view)
    if not vector["ok"]:
        assert isinstance(error, StreamError)
        assert error.code == CODES[vector["name"]]
        assert (view.size, view.sha256) == (None, None)
        return
    assert error is None
    assert b"".join(chunks).hex() == vector["bytes"]
    assert (view.size, view.sha256) == (len(vector["bytes"]) // 2, vector["sha256"])


def test_view_stream_posts_the_method_and_args_and_a_min_index_as_a_stale_read():
    native, client = client_on_stream(stream(VALID), stream(VALID))
    drain(client.view_stream("a/b", "read", {"k": 1}))
    drain(client.view_stream("app", "read", {"k": 1}, min_index=7))
    first, second = native.sent
    assert (first["method"], first["path"]) == ("POST", "/apps/a%2Fb/views")
    assert first["body"] == {"method": "read", "args": {"k": 1}}
    assert second["body"] == {
        "method": "read",
        "args": {"k": 1},
        "minIndex": 7,
        "consistency": "stale",
    }


def test_view_stream_sends_nothing_before_it_is_iterated():
    native, client = client_on_stream(stream(VALID))
    client.view_stream("app", "read", {})
    assert native.sent == []


def test_view_stream_rejects_a_view_that_answered_a_value():
    _, client = client_on_stream(answer(200, {"index": 1}))
    _, error = drain(client.view_stream("app", "read", {}))
    assert isinstance(error, StreamError) and error.code == "BAD_ANSWER"
    assert "not a stream" in str(error)


def test_view_stream_raises_the_nodes_refusal_as_a_cloud_error():
    _, client = client_on_stream(refusal(503, "NOT_CAUGHT_UP"))
    _, error = drain(client.view_stream("app", "read", {}, min_index=9))
    assert isinstance(error, CloudError) and error.args[2] == "NOT_CAUGHT_UP"


def test_view_stream_yields_parts_as_they_verify():
    parts = [b"a" * 4, b"b" * 9, b"c" * 3]
    wire = wire_of(*parts)
    _, client = client_on_stream(stream(wire, 50))
    chunks, error = drain(client.view_stream("app", "read", {}))
    assert (error, b"".join(chunks)) == (None, b"".join(parts))
    assert len(chunks) > 1


def test_view_stream_waits_out_a_429_and_reads_the_next_answer(sleeps):
    native, client = client_on_stream(retry_after("2"), stream(VALID))
    chunks, error = drain(client.view_stream("app", "read", {}))
    assert error is None and b"".join(chunks) == bytes.fromhex(VECTORS[0]["bytes"])
    assert (len(native.sent), sleeps) == (2, [2])


def test_view_stream_raises_a_429_without_retry_after_at_once(sleeps):
    native, client = client_on_stream(refusal(429, "RATE_LIMITED"), stream(VALID))
    _, error = drain(client.view_stream("app", "read", {}))
    assert isinstance(error, CloudError) and error.args[1] == 429
    assert (len(native.sent), sleeps) == (1, [])


def test_view_stream_does_not_send_again_once_a_byte_was_yielded(sleeps):
    wire = bytearray(VALID)
    wire[-1] ^= 1
    native, client = client_on_stream(
        stream(bytes(wire), len(VALID) - 5), stream(VALID)
    )
    chunks, error = drain(client.view_stream("app", "read", {}))
    assert chunks and isinstance(error, StreamError)
    assert (len(native.sent), sleeps) == (1, [])


# ------------------------------------------------------------ bounded memory

SEGMENT = 1 << 20
PEAK = """
import hashlib, os, resource, sys
from calimero_client_py._native import VerifiedStream

pieces, keep = int(sys.argv[1]), sys.argv[2] == "keep"
block = os.urandom(1 << 20)
piece = {"segment": hashlib.sha256(block).hexdigest(), "segmentLen": 1 << 20, "offset": 0, "len": 1 << 20}
record = ('{"size":%d,"pieces":[%s]}' % (pieces << 20, ",".join([__import__("json").dumps(piece)] * pieces))).encode()


def wire():
    digest = hashlib.sha256()
    yield len(record).to_bytes(4, "big") + record
    for _ in range(pieces):
        digest.update(block)
        for at in range(0, len(block), 65536):
            yield block[at : at + 65536]
    yield digest.digest()


base = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss
stream, kept, total = VerifiedStream.from_chunks(wire()), [], 0
while (part := stream.read()) is not None:
    total += len(part)
    if keep:
        kept.append(part)
assert total == pieces << 20 and stream.size == total
scale = 1 if sys.platform == "darwin" else 1024
print((resource.getrusage(resource.RUSAGE_SELF).ru_maxrss - base) * scale // (1 << 20))
"""


def peak_mib(pieces, keep):
    run = subprocess.run(
        [sys.executable, "-I", "-c", PEAK, str(pieces), "keep" if keep else "drop"],
        cwd=ROOT,
        env={**os.environ, "PYTHONPATH": str(ROOT)},
        capture_output=True,
        text=True,
        timeout=300,
    )
    assert run.returncode == 0, run.stderr
    return int(run.stdout)


def test_a_long_stream_is_read_in_memory_far_below_its_size():
    pieces = 192
    assert peak_mib(pieces, keep=False) < pieces // 4
    # The same stream with every part kept does grow past its size: the
    # measure above can tell whole-answer holding from a segment at a time.
    assert peak_mib(pieces, keep=True) > pieces // 2


# ------------------------------------------------------------ call_with_body


def test_call_with_body_sends_the_bytes_the_args_header_and_a_key():
    native = Native(answer(200, METHOD_RESULT))
    client = client_on(native)
    result = client.call_with_body("a/b", "put", {"name": "néx"}, b"\x00\xffdata")
    (sent,) = native.sent
    assert (sent["method"], sent["path"]) == ("POST", "/apps/a%2Fb/methods/put")
    assert sent["raw"] == b"\x00\xffdata"
    assert sent["headers"]["content-type"] == "application/octet-stream"
    header = sent["headers"]["x-calimero-args"]
    assert "=" not in header
    decoded = base64.urlsafe_b64decode(header + "=" * (-len(header) % 4))
    assert decoded == b'{"name":"n\\u00e9x"}'
    assert sent["headers"]["idempotency-key"].startswith("node:c-")
    assert (sent["mode"], sent["retry"]) == ("repeatable", True)
    assert result.index == 1


def test_call_with_body_uses_the_key_it_is_given():
    native = Native(answer(200, METHOD_RESULT))
    client_on(native).call_with_body("app", "put", {}, b"x", idempotency_key="mine")
    assert native.sent[0]["headers"]["idempotency-key"] == "mine"


def test_call_with_body_mints_a_different_key_per_call():
    native = Native(answer(200, METHOD_RESULT), answer(200, METHOD_RESULT))
    client = client_on(native)
    client.call_with_body("app", "put", {}, b"x")
    client.call_with_body("app", "put", {}, b"x")
    keys = {s["headers"]["idempotency-key"] for s in native.sent}
    assert len(keys) == 2


def test_call_with_body_sends_a_429_with_retry_after_again_under_one_key(sleeps):
    native = Native(retry_after("3"), retry_after("1"), answer(200, METHOD_RESULT))
    client_on(native).call_with_body("app", "put", {}, b"payload")
    assert sleeps == [3, 1]
    assert len({s["headers"]["idempotency-key"] for s in native.sent}) == 1
    assert [s["raw"] for s in native.sent] == [b"payload"] * 3


def test_call_with_body_raises_a_429_without_retry_after_at_once(sleeps):
    native = Native(refusal(429, "RATE_LIMITED"), answer(200, METHOD_RESULT))
    with pytest.raises(CloudError) as raised:
        client_on(native).call_with_body("app", "put", {}, b"x")
    assert raised.value.args[1] == 429
    assert (len(native.sent), sleeps) == (1, [])


@pytest.mark.parametrize(
    "value", ["soon", "-1", "1.5", "Wed, 21 Oct 2026 07:28:00 GMT", ""]
)
def test_call_with_body_raises_a_429_whose_retry_after_is_no_whole_number(
    value, sleeps
):
    native = Native(retry_after(value), answer(200, METHOD_RESULT))
    with pytest.raises(CloudError):
        client_on(native).call_with_body("app", "put", {}, b"x")
    assert (len(native.sent), sleeps) == (1, [])


def test_call_with_body_raises_a_retry_after_past_the_longest_wait(sleeps):
    native = Native(retry_after(str(byte_calls.RETRY_AFTER_MAX_SECS + 1)))
    with pytest.raises(CloudError):
        client_on(native).call_with_body("app", "put", {}, b"x")
    assert sleeps == []


def test_call_with_body_waits_the_longest_wait_but_no_longer(sleeps):
    longest = str(byte_calls.RETRY_AFTER_MAX_SECS)
    native = Native(retry_after(longest), answer(200, METHOD_RESULT))
    client_on(native).call_with_body("app", "put", {}, b"x")
    assert sleeps == [byte_calls.RETRY_AFTER_MAX_SECS]


def test_call_with_body_gives_up_after_the_bounded_tries(sleeps):
    tries = byte_calls.RETRY_AFTER_TRIES
    native = Native(*[retry_after("1")] * (tries + 1))
    with pytest.raises(CloudError):
        client_on(native).call_with_body("app", "put", {}, b"x")
    assert (len(native.sent), len(sleeps)) == (tries, tries - 1)


def test_call_with_body_raises_the_nodes_refusal():
    native = Native(refusal(400, "NO_BODY_EXPECTED"))
    with pytest.raises(CloudError) as raised:
        client_on(native).call_with_body("app", "put", {}, b"x")
    assert raised.value.args[2] == "NO_BODY_EXPECTED"


def test_call_with_body_leaves_a_503s_retry_after_to_the_transport(sleeps):
    status, headers, content = refusal(503, "BYTES_UNAVAILABLE")
    native = Native((status, headers + [("retry-after", "2")], content))
    with pytest.raises(CloudError):
        client_on(native).call_with_body("app", "put", {}, b"x")
    assert (len(native.sent), sleeps) == (1, [])
