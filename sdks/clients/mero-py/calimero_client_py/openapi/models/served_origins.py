from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.served_origins_items_item import ServedOriginsItemsItem


T = TypeVar("T", bound="ServedOrigins")


@_attrs_define
class ServedOrigins:
    """`GET /ops/served-origins`: a page of the origins the operator serves frontends on, each with its host, its package's
    label and when it was added (RFC 3339).

        Attributes:
            fresh (bool):
            items (list['ServedOriginsItemsItem']):
            next_ (Union[None, str]):
    """

    fresh: bool
    items: list["ServedOriginsItemsItem"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.served_origins_items_item import ServedOriginsItemsItem

        fresh = self.fresh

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
                "fresh": fresh,
                "items": items,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.served_origins_items_item import ServedOriginsItemsItem

        d = dict(src_dict)
        fresh = d.pop("fresh")

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = ServedOriginsItemsItem.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        served_origins = cls(
            fresh=fresh,
            items=items,
            next_=next_,
        )

        served_origins.additional_properties = d
        return served_origins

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
