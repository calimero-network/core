from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.attestation_doc import AttestationDoc


T = TypeVar("T", bound="ReplicaAttestationType0")


@_attrs_define
class ReplicaAttestationType0:
    """
    Attributes:
        node (int):
        attestation (AttestationDoc): A node's attestation: the TDX quote (base64), the key it binds (hex) and what it
            was asked for. `receiptKey` and `governance` with `purpose=receipts` (and `receiptKeyHybrid`, the hybrid Ed25519
            + ML-DSA-65 key the quote then binds, with `hybrid=true`), `kms` with `purpose=kms` on a node with a KMS record,
            `clusterIdentity` with `purpose=orchestrator` (and `clusterIdentityHybrid` with `hybrid=true`), `interval` with
            `form=interval` (the quote is then the node's interval quote); `jobKey` and `scratch` (where it keeps its runs'
            files: `kms-disk` with `kms.disk`, `memory`, or `sealed` under a key it holds in memory) only from a job node,
            never from this API.
    """

    node: int
    attestation: "AttestationDoc"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.attestation_doc import AttestationDoc

        node = self.node

        attestation = self.attestation.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "node": node,
                "attestation": attestation,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.attestation_doc import AttestationDoc

        d = dict(src_dict)
        node = d.pop("node")

        attestation = AttestationDoc.from_dict(d.pop("attestation"))

        replica_attestation_type_0 = cls(
            node=node,
            attestation=attestation,
        )

        replica_attestation_type_0.additional_properties = d
        return replica_attestation_type_0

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
