from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import Union

T = TypeVar("T", bound="ClusterIdentity")


@_attrs_define
class ClusterIdentity:
    """`GET /ops/cluster`: the cluster's name and identity key, which a job node is started with, and, once the cluster
    version brings `hybridSignatures`, its hybrid key (Ed25519 + ML-DSA-65, hex), with which a job node requires both
    halves' signature.

        Attributes:
            cluster (str):
            identity (str):
            identity_hybrid (Union[Unset, str]):
    """

    cluster: str
    identity: str
    identity_hybrid: Union[Unset, str] = UNSET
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
            }
        )
        if identity_hybrid is not UNSET:
            field_dict["identityHybrid"] = identity_hybrid

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        cluster = d.pop("cluster")

        identity = d.pop("identity")

        identity_hybrid = d.pop("identityHybrid", UNSET)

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
