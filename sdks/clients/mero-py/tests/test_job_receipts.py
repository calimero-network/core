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


def verify(answer, key=KEY, expect=JOB["expect"], **opts):
    return verify_job_receipt(
        json.dumps(answer),
        key,
        expect["app"],
        expect["job"],
        expect["minVersion"],
        **opts,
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


def test_a_version_one_receipt_is_refused_unless_the_caller_opts_out():
    v1 = next(r for r in JOB["refused"] if r["what"] == "version 1")
    answer = patched(JOB["answer"], v1["ops"])
    with pytest.raises(ValueError, match="^signature: .*below the 2"):
        verify_job_receipt(json.dumps(answer), KEY, "app-1", "j7-3-0")
    assert verify(answer, expect=v1["expect"], skip_runs=True)["keys"] == {}


def test_a_receipt_whose_runs_fail_is_taken_only_when_the_caller_skips_them():
    runs = next(r for r in JOB["refused"] if r["stage"] == "runs" and "ops" in r)
    answer = patched(JOB["answer"], runs["ops"])
    with pytest.raises(ValueError, match="^runs: "):
        verify(answer, expect=runs.get("expect", JOB["expect"]))
    assert (
        verify(answer, expect=runs.get("expect", JOB["expect"]), skip_runs=True)["keys"]
        == {}
    )


def test_a_receipt_of_an_app_handed_on_since_the_submit_verifies():
    verified = verify(JOB["handedOnAnswer"])
    assert verified["receipt"]["owner"] == "former-owner-account"
    assert verified["keys"]


def test_a_delivered_file_of_two_to_the_63_bytes_verifies():
    verified = verify(JOB["largeFileAnswer"])
    assert verified["receipt"]["deliveries"][0]["file"]["size"] == 1 << 63
    assert verified["keys"]


@pytest.mark.parametrize(
    "name", ["loneSurrogateAnswerText", "loneSurrogateNodeAnswerText"]
)
def test_an_answer_with_a_lone_surrogate_is_refused(name):
    with pytest.raises(ValueError, match="^malformed: "):
        verify_job_receipt(VECTORS[name], KEY, "app-1", "j7-3-0")
