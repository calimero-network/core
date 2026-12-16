"""
How CloudClient reports a refusal the node sends in the clear, before any
envelope is opened. A stand-in node (no merod needed) attests with a mock
quote and refuses the sealed handshake the way merod refuses a request past
its 64 MiB sealed cap.
"""

import base64
import hashlib
import json
import os
import threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

import pytest

from calimero_client_py import CloudClient, CloudError

MOCK_QUOTE_HEADER = b"MOCK_TDX_QUOTE_V1"
TRANSPORT_BINDING_DOMAIN = b"calimero.tee-attest.transport-key.v1"
TOO_LARGE = "a sealed request is limited to 64 MiB"


class StandInNode(BaseHTTPRequestHandler):
    transport_key = os.urandom(32)

    def log_message(self, *_args):
        pass

    def answer(self, status: int, body: dict):
        data = json.dumps(body).encode()
        self.send_response(status)
        self.send_header("content-type", "application/json")
        self.send_header("content-length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)

    def do_GET(self):
        url = urlparse(self.path)
        if url.path != "/attestation":
            return self.answer(
                404, {"status": 404, "error": "not_found", "message": "no route"}
            )
        nonce = bytes.fromhex(parse_qs(url.query)["nonce"][0])
        app_hash = bytes(32)
        binding = hashlib.sha256(
            TRANSPORT_BINDING_DOMAIN + app_hash + self.transport_key
        ).digest()
        quote = MOCK_QUOTE_HEADER + nonce + binding
        self.answer(
            200,
            {
                "quote": base64.b64encode(quote).decode(),
                "transportKey": self.transport_key.hex(),
                "appHash": app_hash.hex(),
                "nonce": nonce.hex(),
                "release": {"version": "0.0.0", "profile": "mock"},
                "cluster": "stand-in",
                "node": 0,
                "mock": True,
            },
        )

    def do_POST(self):
        length = int(self.headers.get("content-length") or 0)
        self.rfile.read(length)
        self.answer(413, {"status": 413, "error": "too_large", "message": TOO_LARGE})


def serve(handler):
    server = ThreadingHTTPServer(("127.0.0.1", 0), handler)
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    return server, f"http://127.0.0.1:{server.server_address[1]}"


@pytest.fixture
def node():
    server, url = serve(StandInNode)
    yield url
    server.shutdown()
    server.server_close()


# A cluster upgrades a node at a time, so a client hears both envelopes: the
# common one, and the one nodes released before it refuse with.
ENVELOPES = {
    "common": lambda status, code: {"status": status, "error": code, "message": code},
    "older": lambda _status, code: {"error": {"code": code, "message": code}},
}


@pytest.mark.parametrize("envelope", sorted(ENVELOPES))
def test_a_stale_transport_key_is_attested_again_in_either_envelope(envelope):
    attested = []

    class StaleNode(StandInNode):
        def do_GET(self):
            attested.append(self.path)
            super().do_GET()

        def do_POST(self):
            self.rfile.read(int(self.headers.get("content-length") or 0))
            self.answer(409, ENVELOPES[envelope](409, "stale_transport_key"))

    server, url = serve(StaleNode)
    try:
        client = CloudClient(url, allow_mock=True)
        with pytest.raises(CloudError):
            client.json.packages.bundle_put(body=b"x")
    finally:
        server.shutdown()
        server.server_close()
    # Read as a stale key, the refusal makes the client attest the node again
    # before it gives up; read as any other refusal, it attests once.
    assert len(attested) == 2, attested


@pytest.mark.parametrize(
    "body",
    [
        {
            "status": 401,
            "error": "UNAUTHENTICATED",
            "message": "m",
            "details": {"r": 1},
        },
        {"error": {"code": "UNAUTHENTICATED", "message": "m", "details": {"r": 1}}},
    ],
)
def test_an_error_answer_is_the_same_in_either_envelope(body):
    from calimero_client_py.sealed import error_from

    e = error_from(401, json.dumps(body).encode())
    assert type(e).__name__ == "LoginRequired"
    assert e.args == ("401 UNAUTHENTICATED: m", 401, "UNAUTHENTICATED", '{"r":1}')


@pytest.mark.parametrize(
    "content",
    [b"[" * 100_000, b'{"error":' * 100_000, b"\xff\xfe not json", b""],
)
def test_an_error_answer_in_no_envelope_is_a_plain_error(content):
    from calimero_client_py.sealed import error_from

    e = error_from(502, content)
    assert type(e) is CloudError
    assert e.args[1:3] == (502, "ERROR")
