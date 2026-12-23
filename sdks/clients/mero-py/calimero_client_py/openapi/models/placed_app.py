from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

T = TypeVar("T", bound="PlacedApp")


@_attrs_define
class PlacedApp:
    """An app's group and replica nodes; `replicaCount` is how many the operator wants it on (absent: the cluster's own
    count); `moving` says a move of it began and has not ended, so `replicas` names the old nodes and the new ones.

        Attributes:
            app (str):
            group (int):
            replicas (list[int]):
            replica_count (Union[Unset, int]):
            moving (Union[Unset, bool]):
    """

    app: str
    group: int
    replicas: list[int]
    replica_count: Union[Unset, int] = UNSET
    moving: Union[Unset, bool] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        app = self.app

        group = self.group

        replicas = self.replicas

        replica_count = self.replica_count

        moving = self.moving

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "group": group,
                "replicas": replicas,
            }
        )
        if replica_count is not UNSET:
            field_dict["replicaCount"] = replica_count
        if moving is not UNSET:
            field_dict["moving"] = moving

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        app = d.pop("app")

        group = d.pop("group")

        replicas = cast(list[int], d.pop("replicas"))

        replica_count = d.pop("replicaCount", UNSET)

        moving = d.pop("moving", UNSET)

        placed_app = cls(
            app=app,
            group=group,
            replicas=replicas,
            replica_count=replica_count,
            moving=moving,
        )

        placed_app.additional_properties = d
        return placed_app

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
