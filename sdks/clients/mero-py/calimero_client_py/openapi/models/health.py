from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast, Union
from typing import Union

T = TypeVar("T", bound="Health")


@_attrs_define
class Health:
    """`GET /health`, in the clear: the node, the system group's leader (`null`: none known), its release, the newest
    cluster version it supports, the cluster's rollback epoch (`null`: a node without a rollback counter) and
    `postQuantumOnly: true` on a node started with `--post-quantum-only` (absent otherwise).

        Attributes:
            ok (bool):
            node (int):
            system_leader (Union[None, int]):
            release (str):
            cluster_version (str):
            rollback_epoch (Union[None, int]):
            post_quantum_only (Union[Unset, bool]):
    """

    ok: bool
    node: int
    system_leader: Union[None, int]
    release: str
    cluster_version: str
    rollback_epoch: Union[None, int]
    post_quantum_only: Union[Unset, bool] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        ok = self.ok

        node = self.node

        system_leader: Union[None, int]
        system_leader = self.system_leader

        release = self.release

        cluster_version = self.cluster_version

        rollback_epoch: Union[None, int]
        rollback_epoch = self.rollback_epoch

        post_quantum_only = self.post_quantum_only

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "ok": ok,
                "node": node,
                "systemLeader": system_leader,
                "release": release,
                "clusterVersion": cluster_version,
                "rollbackEpoch": rollback_epoch,
            }
        )
        if post_quantum_only is not UNSET:
            field_dict["postQuantumOnly"] = post_quantum_only

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        ok = d.pop("ok")

        node = d.pop("node")

        def _parse_system_leader(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        system_leader = _parse_system_leader(d.pop("systemLeader"))

        release = d.pop("release")

        cluster_version = d.pop("clusterVersion")

        def _parse_rollback_epoch(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        rollback_epoch = _parse_rollback_epoch(d.pop("rollbackEpoch"))

        post_quantum_only = d.pop("postQuantumOnly", UNSET)

        health = cls(
            ok=ok,
            node=node,
            system_leader=system_leader,
            release=release,
            cluster_version=cluster_version,
            rollback_epoch=rollback_epoch,
            post_quantum_only=post_quantum_only,
        )

        health.additional_properties = d
        return health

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
