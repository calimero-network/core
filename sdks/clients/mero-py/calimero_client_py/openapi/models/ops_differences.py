from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.app_not_compared import AppNotCompared
    from ..models.open_difference import OpenDifference


T = TypeVar("T", bound="OpsDifferences")


@_attrs_define
class OpsDifferences:
    """`GET /ops/differences`. `items`: the differences between apps' replicas that wait for the operator's decision;
    `fresh`: whether this node had caught up with root's log. `recorded`: whether the cluster version records them there
    (from 1.0.16 on); below it only the node that found one shows it. `notCompared`: the apps this node leads whose
    state it has not compared with each other voter's since it leads.

        Attributes:
            node (int):
            fresh (bool):
            recorded (bool):
            items (list['OpenDifference']):
            not_compared (list['AppNotCompared']):
    """

    node: int
    fresh: bool
    recorded: bool
    items: list["OpenDifference"]
    not_compared: list["AppNotCompared"]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.app_not_compared import AppNotCompared
        from ..models.open_difference import OpenDifference

        node = self.node

        fresh = self.fresh

        recorded = self.recorded

        items = []
        for items_item_data in self.items:
            items_item = items_item_data.to_dict()
            items.append(items_item)

        not_compared = []
        for not_compared_item_data in self.not_compared:
            not_compared_item = not_compared_item_data.to_dict()
            not_compared.append(not_compared_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "node": node,
                "fresh": fresh,
                "recorded": recorded,
                "items": items,
                "notCompared": not_compared,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.app_not_compared import AppNotCompared
        from ..models.open_difference import OpenDifference

        d = dict(src_dict)
        node = d.pop("node")

        fresh = d.pop("fresh")

        recorded = d.pop("recorded")

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = OpenDifference.from_dict(items_item_data)

            items.append(items_item)

        not_compared = []
        _not_compared = d.pop("notCompared")
        for not_compared_item_data in _not_compared:
            not_compared_item = AppNotCompared.from_dict(not_compared_item_data)

            not_compared.append(not_compared_item)

        ops_differences = cls(
            node=node,
            fresh=fresh,
            recorded=recorded,
            items=items,
            not_compared=not_compared,
        )

        ops_differences.additional_properties = d
        return ops_differences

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
