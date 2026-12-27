from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

T = TypeVar("T", bound="OpsStatusItemsItemDiffers")


@_attrs_define
class OpsStatusItemsItemDiffers:
    """
    Attributes:
        nodes (list[int]):
        leader_confirmed (bool):
    """

    nodes: list[int]
    leader_confirmed: bool
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        nodes = self.nodes

        leader_confirmed = self.leader_confirmed

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "nodes": nodes,
                "leaderConfirmed": leader_confirmed,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        nodes = cast(list[int], d.pop("nodes"))

        leader_confirmed = d.pop("leaderConfirmed")

        ops_status_items_item_differs = cls(
            nodes=nodes,
            leader_confirmed=leader_confirmed,
        )

        ops_status_items_item_differs.additional_properties = d
        return ops_status_items_item_differs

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
