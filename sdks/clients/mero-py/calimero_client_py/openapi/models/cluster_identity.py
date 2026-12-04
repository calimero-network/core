from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="ClusterIdentity")


@_attrs_define
class ClusterIdentity:
    """`GET /ops/cluster`: the cluster's name, its identity key and that key's hybrid form (Ed25519 + ML-DSA-65, hex),
    which a job node is started with and with which it requires both halves' signature.

        Attributes:
            cluster (str):
            identity (str):
            identity_hybrid (str):
    """

    cluster: str
    identity: str
    identity_hybrid: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        cluster = self.cluster

        identity = self.identity

        identity_hybrid = self.identity_hybrid

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "cluster": cluster,
                "identity": identity,
                "identityHybrid": identity_hybrid,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        cluster = d.pop("cluster")

        identity = d.pop("identity")

        identity_hybrid = d.pop("identityHybrid")

        cluster_identity = cls(
            cluster=cluster,
            identity=identity,
            identity_hybrid=identity_hybrid,
        )

        cluster_identity.additional_properties = d
        return cluster_identity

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
