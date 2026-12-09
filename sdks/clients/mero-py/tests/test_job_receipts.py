"""`verify_job_receipt` against the receipt vectors core's `calimero-client` builds
(fixtures/receipt-vectors.json): the same job receipts are taken or refused here as there.
"""

import json

import pytest

from calimero_client_py import verify_job_receipt

from test_openapi_client import ROOT

VECTORS_PATH = ROOT / "tests" / "fixtures" / "receipt-vectors.json"
VECTORS = json.loads(VECTORS_PATH.read_text())
KEY = VECTORS["nodes"]["1"]
JOB = VECTORS["jobRunReceipt"]


def verify(answer, key=KEY, expect=JOB["expect"]):
    return verify_job_receipt(
        json.dumps(answer), key, expect["app"], expect["job"], expect["minVersion"]
    )


def test_the_vectors_are_the_ones_core_builds():
    core = ROOT.parents[2] / "crates" / "client" / "tests" / "fixtures"
    if not core.exists():
        pytest.skip("not inside core's tree")
    assert VECTORS_PATH.read_bytes() == (core / "receipt-vectors.json").read_bytes()


def test_a_signed_job_receipt_verifies_and_names_its_job_keys():
    verified = verify(JOB["answer"])
    assert verified["receipt"] == JOB["answer"]["receipt"]
    assert verified["keys"]


@pytest.mark.parametrize("refused", JOB["refused"], ids=lambda r: r["what"])
def test_a_refused_vector_is_refused(refused):
    with pytest.raises(ValueError):
        verify(refused["answer"], expect=refused["expect"])


def test_another_nodes_key_or_malformed_input_is_refused():
    with pytest.raises(ValueError):
        verify(JOB["answer"], VECTORS["nodes"]["2"])
    with pytest.raises(ValueError):
        verify(JOB["answer"], "00")
    with pytest.raises(ValueError):
        verify_job_receipt("{}", KEY, "app-1", "j7-3-0", 2)
