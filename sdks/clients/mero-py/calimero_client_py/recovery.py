"""The recovery disk's files, as their holder opens them.

A Calimero node (``merod --recovery-dir``) writes each app's backups sealed to
the public key of whoever upgrades the app: the operator, or the app's
organization or owner account. Only that key's private half opens a file, and
it never reaches a node. This is the holder's side, for operators and scripts:

1. :func:`new_backup_key_pair`, then register the public half
   (``POST /ops/backup-key`` signed by the operator, or ``/orgs/{org}/backup-key``
   / ``/auth/backup-key`` with a passkey);
2. after a loss, check each listed header (``GET /ops/recovery-files``) with
   :func:`verify_header` and open its data key with :func:`open_data_key`;
3. send the keys to the node over the sealed channel: ``POST /ops/recover`` and
   ``POST /ops/apps/{app}/restore {recovery}`` (the operator), or
   ``POST /recover/holder`` (:func:`holder_recovery_body`).

The format is core's ``calimero_client::recovery``: HPKE (RFC 9180) base mode,
HKDF-SHA256, AES-256-GCM. Format 2 seals to an X-Wing key (X25519 + ML-KEM-768,
``kem_id`` 0x647a, header ``kem: "x-wing"``), whose decapsulation is written
here over ``cryptography``'s ML-KEM-768 and X25519, and its header is JSON
signed by the node's Ed25519 receipt key over :data:`SIGNING_LABEL_V2` and its
bytes. Format 3, what every node writes, seals as format 2 and is signed by the
receipt key's hybrid ``ed25519+ml-dsa-65`` form (:data:`SIGNING_LABEL_V3`),
which the header names (``signingKeyHybrid``). Format 1 (sealed to an X25519
key) is refused: it is not post-quantum (core 1.0.0-rc.41, "post-quantum
only"). The tests open what core sealed, in formats 2 and 3.
:func:`verify_attestation` checks that a header's signing key is an attested
node's hybrid receipt key (``receipt-key.v4``), through the caller's quote
verifier (core's ``verify_attestation``).

Needs the ``cryptography`` package, 47 or newer for ML-KEM, and one with
ML-DSA-65 for format 3 (``pip install mero-py[recovery]``).
"""

from __future__ import annotations

import hashlib
import hmac
import json
import os
import struct
from typing import Any, Callable, Dict, Iterable, List, Optional

RECOVERY_FORMAT = 3
"""The newest format this release reads."""
FORMAT_X25519 = 1
"""Sealed to an X25519 key: refused."""
FORMAT_X_WING = 2
FORMAT_HYBRID = 3
"""Sealed as format 2, signed by the hybrid receipt key."""
SIGNING_LABEL_V2 = b"calimero.recovery-backup.v2\x00"
SIGNING_LABEL_V3 = b"calimero.recovery-backup.v3\x00"
HYBRID_PUBLIC_KEY_BYTES = 32 + 1952
"""A hybrid key: Ed25519's 32 bytes, then ML-DSA-65's 1952."""
HYBRID_SIGNATURE_BYTES = 64 + 3309
"""A hybrid signature: Ed25519's 64 bytes, then ML-DSA-65's 3309."""
HPKE_INFO_V2 = b"calimero.recovery-backup.v2"
HPKE_AAD_V2 = b"calimero.recovery-backup.key.v2"
KEM_X_WING = "x-wing"
X_WING_KEM_ID = 0x647A
"""X-Wing's HPKE ``kem_id`` (draft-connolly-cfrg-xwing-kem, "Use in HPKE")."""


def _hpke_suite(kem_id: int) -> bytes:
    return (
        b"HPKE"
        + kem_id.to_bytes(2, "big")
        + (0x0001).to_bytes(2, "big")
        + (0x0002).to_bytes(2, "big")
    )


_X_WING_LABEL = b"\\.//^\\"
_X_WING_CIPHERTEXT_BYTES = 1120


def _crypto():
    try:
        from cryptography.hazmat.primitives.asymmetric import ed25519, x25519
        from cryptography.hazmat.primitives.ciphers.aead import AESGCM
    except ImportError as e:  # pragma: no cover - the extra is missing
        raise ImportError(
            "recovery needs the cryptography package: pip install mero-py[recovery]"
        ) from e
    return ed25519, x25519, AESGCM


def holder_key(holder: Dict[str, str]) -> str:
    """``operator``, ``org:<id>`` or ``account:<id>``: how routes name a holder."""
    return (
        "operator"
        if holder["kind"] == "operator"
        else f"{holder['kind']}:{holder['id']}"
    )


def new_backup_key_pair() -> Dict[str, Any]:
    """``{"secret": bytes(32), "public_key": hex}``: keep the secret off every node.

    The secret is an X-Wing seed and the public key 2432 hex; the files sealed
    to it are format 3."""
    secret = os.urandom(32)
    return {"secret": secret, "public_key": backup_public_key(secret)}


def _raw(public_key) -> bytes:
    from cryptography.hazmat.primitives import serialization

    return public_key.public_bytes(
        serialization.Encoding.Raw, serialization.PublicFormat.Raw
    )


def _x_wing_expand(seed: bytes):
    """X-Wing's key expansion: SHAKE256(seed, 96) is ML-KEM-768's 64-byte
    seed (d || z), then the X25519 private key. ``(ml_kem_sk, x25519_sk, public)``."""
    from cryptography.hazmat.primitives.asymmetric import mlkem

    _, x25519, _ = _crypto()
    if len(seed) != 32:
        raise ValueError("an X-Wing seed is 32 bytes")
    expanded = hashlib.shake_256(seed).digest(96)
    sk_m = mlkem.MLKEM768PrivateKey.from_seed_bytes(expanded[:64])
    sk_x = x25519.X25519PrivateKey.from_private_bytes(expanded[64:])
    public = _raw(sk_m.public_key()) + _raw(sk_x.public_key())
    return sk_m, sk_x, public


def x_wing_decapsulate(ciphertext: bytes, seed: bytes) -> bytes:
    """X-Wing's ``Decapsulate`` (draft-connolly-cfrg-xwing-kem): the 32-byte
    shared secret of a 1120-byte ciphertext under the 32-byte seed."""
    _, x25519, _ = _crypto()
    if len(ciphertext) != _X_WING_CIPHERTEXT_BYTES:
        raise ValueError(f"an X-Wing ciphertext is {_X_WING_CIPHERTEXT_BYTES} bytes")
    sk_m, sk_x, public = _x_wing_expand(seed)
    ct_m, ct_x = ciphertext[:1088], ciphertext[1088:]
    ss_m = sk_m.decapsulate(ct_m)
    ss_x = sk_x.exchange(x25519.X25519PublicKey.from_public_bytes(ct_x))
    return hashlib.sha3_256(ss_m + ss_x + ct_x + public[1184:] + _X_WING_LABEL).digest()


def backup_public_key(secret: bytes) -> str:
    """The X-Wing public key (hex, 2432 digits) of a backup key's secret (its
    32-byte seed)."""
    return _x_wing_expand(secret)[2].hex()


def _verify_hybrid(public: bytes, message: bytes, signature: bytes) -> bool:
    """Whether ``signature`` is both halves of the hybrid key ``public``'s
    signature over ``message`` (core's ``calimero_identity::hybrid``)."""
    ed25519, _, _ = _crypto()
    from cryptography.exceptions import InvalidSignature

    try:
        from cryptography.hazmat.primitives.asymmetric import mldsa
    except ImportError as e:  # pragma: no cover - an older cryptography
        raise ImportError(
            "format-3 recovery files need a cryptography package with ML-DSA-65"
        ) from e
    if (
        len(public) != HYBRID_PUBLIC_KEY_BYTES
        or len(signature) != HYBRID_SIGNATURE_BYTES
    ):
        return False
    try:
        ed25519.Ed25519PublicKey.from_public_bytes(public[:32]).verify(
            signature[:64], message
        )
        mldsa.MLDSA65PublicKey.from_public_bytes(public[32:]).verify(
            signature[64:], message
        )
    except (InvalidSignature, ValueError):
        return False
    return True


def verify_header(header: str, signature: str) -> Dict[str, Any]:
    """A listed file's header (the JSON text as signed), checked against the
    node's signature (hex): Ed25519's in format 2, both halves of the hybrid
    key the header names in format 3. Refuses format 1, a newer format or a
    bad signature."""
    ed25519, _, _ = _crypto()
    from cryptography.exceptions import InvalidSignature

    parsed = json.loads(header)
    fmt = parsed.get("format")
    if fmt == FORMAT_X25519:
        raise ValueError(
            "recovery file format 1 (sealed to an X25519 key) is no longer read: it is "
            "not post-quantum; recover from a file of format 2 or 3"
        )
    if not isinstance(fmt, int) or not FORMAT_X_WING <= fmt <= RECOVERY_FORMAT:
        raise ValueError(
            f"recovery file format {fmt} is not one this release reads ({RECOVERY_FORMAT})"
        )
    kem = parsed.get("kem")
    if kem != KEM_X_WING:
        raise ValueError(f"recovery file format {fmt} does not seal with KEM {kem!r}")
    hybrid = parsed.get("signingKeyHybrid")
    if fmt == FORMAT_HYBRID:
        if not isinstance(hybrid, str):
            raise ValueError("a format-3 header names no hybrid signing key")
        public = bytes.fromhex(hybrid)
        if public[:32].hex() != parsed["signingKey"]:
            raise ValueError(
                "the hybrid signing key's Ed25519 half is not the signing key"
            )
        if not _verify_hybrid(
            public, SIGNING_LABEL_V3 + header.encode(), bytes.fromhex(signature)
        ):
            raise ValueError("the node's signature over the header does not hold")
        return parsed
    if hybrid is not None:
        raise ValueError(
            f"a format-{fmt} header names a hybrid signing key, which only format 3 has"
        )
    key = ed25519.Ed25519PublicKey.from_public_bytes(
        bytes.fromhex(parsed["signingKey"])
    )
    try:
        key.verify(bytes.fromhex(signature), SIGNING_LABEL_V2 + header.encode())
    except InvalidSignature:
        raise ValueError("the node's signature over the header does not hold") from None
    return parsed


def _extract(salt: bytes, ikm: bytes) -> bytes:
    return hmac.new(salt or bytes(32), ikm, hashlib.sha256).digest()


def _expand(prk: bytes, info: bytes, length: int) -> bytes:
    out, previous, i = b"", b"", 1
    while len(out) < length:
        previous = hmac.new(prk, previous + info + bytes([i]), hashlib.sha256).digest()
        out += previous
        i += 1
    return out[:length]


def _labeled_extract(suite: bytes, salt: bytes, label: str, ikm: bytes) -> bytes:
    return _extract(salt, b"HPKE-v1" + suite + label.encode() + ikm)


def _labeled_expand(
    suite: bytes, prk: bytes, label: str, info: bytes, length: int
) -> bytes:
    return _expand(
        prk,
        length.to_bytes(2, "big") + b"HPKE-v1" + suite + label.encode() + info,
        length,
    )


def _open_base(
    suite: bytes, shared: bytes, info: bytes, aad: bytes, wrapped: bytes
) -> bytes:
    """HPKE base mode's ``Open`` of the one message sealed under ``shared``."""
    _, _, AESGCM = _crypto()
    from cryptography.exceptions import InvalidTag

    context = (
        b"\x00"
        + _labeled_extract(suite, b"", "psk_id_hash", b"")
        + _labeled_extract(suite, b"", "info_hash", info)
    )
    schedule = _labeled_extract(suite, shared, "secret", b"")
    key = _labeled_expand(suite, schedule, "key", context, 32)
    nonce = _labeled_expand(suite, schedule, "base_nonce", context, 12)
    try:
        plain = AESGCM(key).decrypt(nonce, wrapped, aad)
    except InvalidTag:
        raise ValueError("this key does not open the file") from None
    if len(plain) != 32:
        raise ValueError("the data key is not 32 bytes")
    return plain


def open_data_key(header: Dict[str, Any], secret: bytes) -> bytes:
    """Open a file's data key (32 bytes) with the holder's secret, the X-Wing
    seed (formats 2 and 3)."""
    fmt, kem = header.get("format"), header.get("kem")
    if fmt not in (FORMAT_X_WING, FORMAT_HYBRID) or kem != KEM_X_WING:
        raise ValueError(f"recovery file format {fmt} is not one this release reads")
    if backup_public_key(secret) != header["recipient"]:
        raise ValueError("this key is not the one the file was sealed to")
    try:
        shared = x_wing_decapsulate(bytes.fromhex(header["enc"]), secret)
    except Exception:  # noqa: BLE001 -- a malformed or non-contributory ciphertext
        raise ValueError("this key does not open the file") from None
    return _open_base(
        _hpke_suite(X_WING_KEM_ID),
        shared,
        HPKE_INFO_V2,
        HPKE_AAD_V2,
        bytes.fromhex(header["wrappedKey"]),
    )


def recovery_attestation_nonce(cluster: str, node: int) -> str:
    """The nonce a node's recovery attestation binds (core's ``attestation_nonce``), hex."""
    name = cluster.encode()
    data = (
        b"calimero.recovery-backup.attest.v1\x00"
        + len(name).to_bytes(4, "big")
        + name
        + node.to_bytes(8, "big")
    )
    return hashlib.sha256(data).hexdigest()


def hybrid_receipt_key_binding(
    hybrid_key: bytes, governance: Any, cluster: str, node: int
) -> str:
    """What a hybrid receipt-key quote binds after its nonce (core's
    ``hybrid_receipt_key_binding``, ``receipt-key.v4``), hex: the whole hybrid
    key (Ed25519's 32 bytes, then ML-DSA-65's 1952), the governance as the node
    serialized it, and the cluster (u32-BE length-prefixed) and node id (u64
    BE), so one node's quote never stands for another node's or another
    cluster's."""
    return _binding(
        b"calimero.tee-attest.receipt-key.v4", hybrid_key, governance, cluster, node
    )


def _binding(
    domain: bytes, key: bytes, governance: Any, cluster: str, node: int
) -> str:
    g = hashlib.sha256(json.dumps(governance, separators=(",", ":")).encode()).digest()
    name = cluster.encode()
    return hashlib.sha256(
        domain + key + g + struct.pack(">I", len(name)) + name + struct.pack(">Q", node)
    ).hexdigest()


def verify_attestation(
    header: Dict[str, Any], verify_quote: Callable[[str, str, str], bool]
) -> None:
    """Check that the key that signed ``header`` is a node's attested receipt key.

    ``verify_quote(quote_b64, nonce_hex, report_data_suffix_hex)`` must verify
    the quote against Intel's root and trusted measurements and check that its
    report data is the nonce followed by the suffix: the hybrid receipt key's
    ``receipt-key.v4`` binding, whose Ed25519 half is the key that signed the
    file. Raises ``ValueError``.
    """
    doc = header.get("attestation")
    if not isinstance(doc, dict) or not isinstance(doc.get("quote"), str):
        raise ValueError("the file carries no attestation")
    if doc.get("cluster") != header["cluster"] or doc.get("node") != header["node"]:
        raise ValueError("the attestation is another node's")
    if doc.get("receiptKey") != header["signingKey"]:
        raise ValueError("the attested key is not the one that signed the file")
    nonce = recovery_attestation_nonce(header["cluster"], header["node"])
    if doc.get("nonce") != nonce:
        raise ValueError("the attestation is not over the recovery nonce")
    hybrid = doc.get("receiptKeyHybrid")
    if not isinstance(hybrid, str) or hybrid[:64] != header["signingKey"]:
        raise ValueError("the attestation binds no hybrid key of the signing key")
    # The ML-DSA half counts only when attested hardware holds it.
    if (
        header.get("format") == FORMAT_HYBRID
        and header.get("signingKeyHybrid") != hybrid
    ):
        raise ValueError(
            "the attestation does not bind the hybrid key that signed the file"
        )
    suffix = hybrid_receipt_key_binding(
        bytes.fromhex(hybrid),
        doc.get("governance"),
        header["cluster"],
        header["node"],
    )
    if not verify_quote(doc["quote"], nonce, suffix):
        raise ValueError("the quote was not accepted")


def holder_recovery_body(
    holder: Dict[str, str],
    files: Iterable[Dict[str, str]],
    secret: bytes,
    apps: Optional[List[str]] = None,
    verify_quote: Optional[Callable[[str, str, str], bool]] = None,
) -> Dict[str, Any]:
    """The body of ``POST /recover/holder`` from a holder's listed files
    (``GET /ops/recovery-files`` entries): the newest holder file, the newest
    file of each app in ``apps`` (all when ``None``) and every code file, each
    checked and opened with ``secret``."""
    checked = []
    for f in sorted(files, key=lambda f: f["name"]):
        h = verify_header(f["header"], f["signature"])
        if verify_quote is not None:
            verify_attestation(h, verify_quote)
        if holder_key(h["holder"]) != holder_key(holder):
            raise ValueError(
                f"{f['name']} is {holder_key(h['holder'])}'s, not {holder_key(holder)}'s"
            )
        checked.append((f["name"], h))

    def opened(name: str, h: Dict[str, Any]) -> Dict[str, str]:
        return {"file": name, "key": open_data_key(h, secret).hex()}

    slices = [c for c in checked if c[1]["kind"] == "holder"]
    if not slices:
        raise ValueError(f"no holder file of {holder_key(holder)}")
    newest: Dict[str, Any] = {}
    for name, h in checked:
        if h["kind"] == "app" and (apps is None or h.get("app") in apps):
            newest[h["app"]] = (name, h)
    return {
        "holder": holder_key(holder),
        "slice": opened(*slices[-1]),
        "apps": [opened(n, h) for n, h in newest.values()],
        "code": [opened(n, h) for n, h in checked if h["kind"] == "code"],
    }
