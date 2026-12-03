"""The recovery disk's files: what core sealed and signed opens here."""

import json
from pathlib import Path

import pytest

pytest.importorskip("cryptography")

from calimero_client_py import recovery  # noqa: E402

FIXTURE = json.loads(
    (Path(__file__).parent / "fixtures" / "recovery-rust.json").read_text()
)


def test_a_header_core_signed_is_checked_and_its_key_opens():
    header = recovery.verify_header(FIXTURE["header"], FIXTURE["signature"])
    assert header["holder"] == {"kind": "org", "id": "org-1"}
    key = recovery.open_data_key(header, bytes.fromhex(FIXTURE["secret"]))
    assert key.hex() == FIXTURE["dataKey"]


def test_a_changed_header_is_refused():
    changed = FIXTURE["header"].replace('"index":42', '"index":43')
    with pytest.raises(ValueError, match="signature"):
        recovery.verify_header(changed, FIXTURE["signature"])


def test_another_key_opens_nothing():
    header = recovery.verify_header(FIXTURE["header"], FIXTURE["signature"])
    with pytest.raises(ValueError, match="not the one"):
        recovery.open_data_key(header, recovery.new_backup_key_pair("x25519")["secret"])


def test_the_public_key_is_the_one_core_derives():
    assert (
        recovery.backup_public_key(bytes.fromhex(FIXTURE["secret"]), "x25519")
        == FIXTURE["public"]
    )


# Format 2, made by core's `calimero_client::recovery` from fixed inputs (the
# X-Wing seed, encapsulation randomness and data key): the interop vector.
FIXTURE_V2 = json.loads(
    (Path(__file__).parent / "fixtures" / "recovery-v2-rust.json").read_text()
)
X_WING_VECTORS = json.loads(
    (Path(__file__).parent / "fixtures" / "x-wing-vectors.json").read_text()
)


def test_a_format_2_header_core_signed_opens_with_the_x_wing_seed():
    header = recovery.verify_header(FIXTURE_V2["header"], FIXTURE_V2["signature"])
    assert header["format"] == 2 and header["kem"] == "x-wing"
    key = recovery.open_data_key(header, bytes.fromhex(FIXTURE_V2["secret"]))
    assert key.hex() == FIXTURE_V2["dataKey"]


def test_the_x_wing_public_key_is_the_one_core_derives_and_the_default():
    secret = bytes.fromhex(FIXTURE_V2["secret"])
    assert recovery.backup_public_key(secret, "x-wing") == FIXTURE_V2["public"]
    pair = recovery.new_backup_key_pair()
    assert len(pair["public_key"]) == 2432
    assert recovery.backup_public_key(pair["secret"], "x-wing") == pair["public_key"]


def test_a_format_2_header_is_refused_without_its_kem_or_under_the_v1_label():
    header = recovery.verify_header(FIXTURE_V2["header"], FIXTURE_V2["signature"])
    with pytest.raises(ValueError, match="not the one"):
        recovery.open_data_key(header, recovery.new_backup_key_pair()["secret"])
    no_kem = FIXTURE_V2["header"].replace(',"kem":"x-wing"', "")
    with pytest.raises(ValueError, match="KEM"):
        recovery.verify_header(no_kem, FIXTURE_V2["signature"])
    as_v2 = (
        FIXTURE["header"]
        .replace('"format":1', '"format":2')
        .replace('"attestation":null', '"attestation":null,"kem":"x-wing"')
    )
    with pytest.raises(ValueError, match="signature"):
        recovery.verify_header(as_v2, FIXTURE["signature"])


def test_x_wing_agrees_with_the_draft_vectors():
    for v in X_WING_VECTORS:
        seed = bytes.fromhex(v["seed"])
        assert recovery.backup_public_key(seed, "x-wing") == v["pk"]
        assert (
            recovery.x_wing_decapsulate(bytes.fromhex(v["ct"]), seed).hex() == v["ss"]
        )


def test_the_holder_body_takes_only_that_holders_files():
    listed = [
        {
            "name": "app-app-1.rbak",
            "header": FIXTURE["header"],
            "signature": FIXTURE["signature"],
        }
    ]
    secret = bytes.fromhex(FIXTURE["secret"])
    with pytest.raises(ValueError, match="no holder file"):
        recovery.holder_recovery_body({"kind": "org", "id": "org-1"}, listed, secret)
    with pytest.raises(ValueError, match="not org:other"):
        recovery.holder_recovery_body({"kind": "org", "id": "other"}, listed, secret)


BINDING = json.loads(
    (Path(__file__).parent / "fixtures" / "recovery-binding-rust.json").read_text()
)


def test_the_nonce_and_binding_are_the_ones_core_computes():
    cluster, node = BINDING["cluster"], BINDING["node"]
    assert recovery.recovery_attestation_nonce(cluster, node) == BINDING["nonce"]
    key = bytes.fromhex(BINDING["signingKey"])
    governance = BINDING["governance"]
    assert (
        recovery.receipt_key_binding(key, governance, cluster, node)
        == BINDING["binding"]
    )
    # Another node's quote binds other bytes.
    assert (
        recovery.receipt_key_binding(key, governance, cluster, node + 1)
        != BINDING["binding"]
    )


def test_the_quote_verifier_is_asked_for_that_nonce_and_binding():
    header = dict(recovery.verify_header(FIXTURE["header"], FIXTURE["signature"]))
    header["signingKey"] = BINDING["signingKey"]
    header["cluster"], header["node"] = BINDING["cluster"], BINDING["node"]
    header["attestation"] = {
        "quote": "cXVvdGU=",
        "nonce": BINDING["nonce"],
        "cluster": BINDING["cluster"],
        "node": BINDING["node"],
        "receiptKey": BINDING["signingKey"],
        "governance": BINDING["governance"],
    }
    asked = []
    recovery.verify_attestation(header, lambda q, n, s: asked.append((q, n, s)) or True)
    assert asked == [("cXVvdGU=", BINDING["nonce"], BINDING["binding"])]
    header["attestation"]["receiptKey"] = "00" * 32
    with pytest.raises(ValueError, match="signed"):
        recovery.verify_attestation(header, lambda q, n, s: True)


# Format 3, core's format-2 vector signed by the node key's hybrid form
# (`signingKeyHybrid`, both halves under the v3 label): the interop vector.
FIXTURE_V3 = json.loads(
    (Path(__file__).parent / "fixtures" / "recovery-v3-rust.json").read_text()
)


def test_a_format_3_header_core_signed_holds_both_halves_and_opens():
    header = recovery.verify_header(FIXTURE_V3["header"], FIXTURE_V3["signature"])
    assert header["format"] == 3 and header["kem"] == "x-wing"
    assert header["signingKeyHybrid"][:64] == header["signingKey"]
    key = recovery.open_data_key(header, bytes.fromhex(FIXTURE_V3["secret"]))
    assert key.hex() == FIXTURE_V3["dataKey"]


def test_a_format_3_header_is_refused_with_a_spoiled_half_or_without_its_hybrid_key():
    sig = FIXTURE_V3["signature"]
    for at in (0, 128, len(sig) - 1):
        bad = sig[:at] + ("1" if sig[at] == "0" else "0") + sig[at + 1 :]
        with pytest.raises(ValueError, match="signature"):
            recovery.verify_header(FIXTURE_V3["header"], bad)
    with pytest.raises(ValueError, match="signature"):
        recovery.verify_header(FIXTURE_V3["header"], sig[:128])
    header = json.loads(FIXTURE_V3["header"])
    no_hybrid = FIXTURE_V3["header"].replace(
        ',"signingKeyHybrid":"' + header["signingKeyHybrid"] + '"', ""
    )
    with pytest.raises(ValueError, match="hybrid signing key"):
        recovery.verify_header(no_hybrid, sig)
    as_v2 = FIXTURE_V3["header"].replace('"format":3', '"format":2')
    with pytest.raises(ValueError, match="only format 3"):
        recovery.verify_header(as_v2, sig)


def test_a_format_3_attestation_must_bind_the_hybrid_key():
    header = dict(recovery.verify_header(FIXTURE_V3["header"], FIXTURE_V3["signature"]))
    nonce = recovery.recovery_attestation_nonce(header["cluster"], header["node"])
    header["attestation"] = {
        "quote": "cXVvdGU=",
        "nonce": nonce,
        "cluster": header["cluster"],
        "node": header["node"],
        "receiptKey": header["signingKey"],
        "receiptKeyHybrid": header["signingKeyHybrid"],
        "governance": BINDING["governance"],
    }
    asked = []
    recovery.verify_attestation(header, lambda q, n, s: asked.append((q, n, s)) or True)
    suffix = recovery.hybrid_receipt_key_binding(
        bytes.fromhex(header["signingKeyHybrid"]),
        BINDING["governance"],
        header["cluster"],
        header["node"],
    )
    assert asked == [("cXVvdGU=", nonce, suffix)]
    assert suffix != recovery.receipt_key_binding(
        bytes.fromhex(header["signingKey"]),
        BINDING["governance"],
        header["cluster"],
        header["node"],
    )
    del header["attestation"]["receiptKeyHybrid"]
    with pytest.raises(ValueError, match="hybrid key"):
        recovery.verify_attestation(header, lambda q, n, s: True)
