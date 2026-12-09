"""`verify_job_receipt` against the receipt vectors core's `calimero-client` builds
(crates/client/tests/fixtures/receipt-vectors.json, read in place): the same job receipts are
taken or refused here as there.
"""

import copy
import json

import pytest

from calimero_client_py import verify_job_receipt

from test_openapi_client import ROOT

VECTORS_PATH = (
    ROOT.parents[2]
    / "crates"
    / "client"
    / "tests"
    / "fixtures"
    / "receipt-vectors.json"
)
if not VECTORS_PATH.exists():
    pytest.skip("not inside core's tree", allow_module_level=True)
VECTORS = json.loads(VECTORS_PATH.read_text())
KEY = VECTORS["nodes"]["1"]
JOB = VECTORS["jobRunReceipt"]


def verify(answer, key=KEY, expect=JOB["expect"]):
    return verify_job_receipt(
        json.dumps(answer), key, expect["app"], expect["job"], expect["minVersion"]
    )


def patched(base, ops):
    """`base` with the `[pointer, value]` sets and `[pointer]` removals of `ops` applied."""
    out = copy.deepcopy(base)
    for path, *value in ops:
        *keys, last = path.split("/")[1:]
        holder = out
        for key in keys:
            holder = holder[int(key) if isinstance(holder, list) else key]
        if not value:
            del holder[last]
        elif isinstance(holder, list):
            holder[int(last)] = value[0]
        else:
            holder[last] = value[0]
    return out


def test_a_signed_job_receipt_verifies_and_names_its_job_keys():
    verified = verify(JOB["answer"])
    assert verified["receipt"] == JOB["answer"]["receipt"]
    assert verified["keys"]


@pytest.mark.parametrize("refused", JOB["refused"], ids=lambda r: r["what"])
def test_a_refused_vector_is_refused_at_its_stage(refused):
    with pytest.raises(ValueError) as refusal:
        verify(
            patched(JOB["answer"], refused["ops"]),
            expect=refused.get("expect", JOB["expect"]),
        )
    assert str(refusal.value).startswith(refused["stage"] + ": ")


def test_another_nodes_key_or_malformed_input_is_refused():
    with pytest.raises(ValueError):
        verify(JOB["answer"], VECTORS["nodes"]["2"])
    with pytest.raises(ValueError, match="^malformed: "):
        verify(JOB["answer"], "00")
    with pytest.raises(ValueError):
        verify_job_receipt("{}", KEY, "app-1", "j7-3-0", 2)
