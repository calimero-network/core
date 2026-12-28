from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.app_difference_sides_item import AppDifferenceSidesItem


T = TypeVar("T", bound="AppDifference")


@_attrs_define
class AppDifference:
    """The log index an app's replicas had different states at, and the nodes that agreed with each other there with their
    state digest (hex), the largest side first.

        Attributes:
            index (int):
            sides (list['AppDifferenceSidesItem']):
    """

    index: int
    sides: list["AppDifferenceSidesItem"]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.app_difference_sides_item import AppDifferenceSidesItem

        index = self.index

        sides = []
        for sides_item_data in self.sides:
            sides_item = sides_item_data.to_dict()
            sides.append(sides_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "index": index,
                "sides": sides,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.app_difference_sides_item import AppDifferenceSidesItem

        d = dict(src_dict)
        index = d.pop("index")

        sides = []
        _sides = d.pop("sides")
        for sides_item_data in _sides:
            sides_item = AppDifferenceSidesItem.from_dict(sides_item_data)

            sides.append(sides_item)

        app_difference = cls(
            index=index,
            sides=sides,
        )

        app_difference.additional_properties = d
        return app_difference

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
