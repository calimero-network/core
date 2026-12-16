from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="GateAdmission")


@_attrs_define
class GateAdmission:
    r"""A gate's admission of a sign-up: through `deployment`, with the passkey whose public key is `passkeyKey` (base64url
    of the uncompressed P-256 point or the Ed25519 key, as the passkey's registration gives it), until `expiresAt` (Unix
    seconds, at most 15 minutes ahead), once (`nonce`: base64url of 16 to 32 random bytes), signed by `gateKey`
    (base64url, a key registered on the deployment) over `"calimero.admission.v1\0" || deployment || 0 || passkeyKey ||
    0 || expiresAt || 0 || nonce` (`signature`: base64url of the Ed25519 signature).

        Attributes:
            deployment (str):
            passkey_key (str):
            expires_at (int):
            nonce (str):
            gate_key (str):
            signature (str):
    """

    deployment: str
    passkey_key: str
    expires_at: int
    nonce: str
    gate_key: str
    signature: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        deployment = self.deployment

        passkey_key = self.passkey_key

        expires_at = self.expires_at

        nonce = self.nonce

        gate_key = self.gate_key

        signature = self.signature

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "deployment": deployment,
                "passkeyKey": passkey_key,
                "expiresAt": expires_at,
                "nonce": nonce,
                "gateKey": gate_key,
                "signature": signature,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        deployment = d.pop("deployment")

        passkey_key = d.pop("passkeyKey")

        expires_at = d.pop("expiresAt")

        nonce = d.pop("nonce")

        gate_key = d.pop("gateKey")

        signature = d.pop("signature")

        gate_admission = cls(
            deployment=deployment,
            passkey_key=passkey_key,
            expires_at=expires_at,
            nonce=nonce,
            gate_key=gate_key,
            signature=signature,
        )

        gate_admission.additional_properties = d
        return gate_admission

    @property
    def additional_keys(self) -> list[str]:
        return list(self.additional_properties.keys())

    def __getitem__(self, key: str) -> Any:
        return self.additional_properties[key]

    def __setitem__(self, key: str, value: Any) -> None:
        self.additional_properties[key] = value

    def __delitem__(self, key: str) -> None:
        del self.additional_properties[key]

    def __contains__(self, key: str) -> bool:
        return key in self.additional_properties
