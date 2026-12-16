from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.ops_groups_items_item import OpsGroupsItemsItem


T = TypeVar("T", bound="OpsGroups")


@_attrs_define
class OpsGroups:
    """`GET /ops/groups`: a page of the control-plane groups node `node` hosts, by group id.

    Attributes:
        node (int):
        items (list['OpsGroupsItemsItem']):
        next_ (Union[None, str]):
    """

    node: int
    items: list["OpsGroupsItemsItem"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.ops_groups_items_item import OpsGroupsItemsItem

        node = self.node

        items = []
        for items_item_data in self.items:
            items_item = items_item_data.to_dict()
            items.append(items_item)

        next_: Union[None, str]
        next_ = self.next_

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "node": node,
                "items": items,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.ops_groups_items_item import OpsGroupsItemsItem

        d = dict(src_dict)
        node = d.pop("node")

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = OpsGroupsItemsItem.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        ops_groups = cls(
            node=node,
            items=items,
            next_=next_,
        )

        ops_groups.additional_properties = d
        return ops_groups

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
