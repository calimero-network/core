from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.difference_sighting_sides_item import DifferenceSightingSidesItem
    from ..models.difference_sighting_reported_item import (
        DifferenceSightingReportedItem,
    )


T = TypeVar("T", bound="DifferenceSighting")


@_attrs_define
class DifferenceSighting:
    """A log index an app's replicas had different states at: the nodes that agreed with each other there with their state
    digest (hex), the largest side first; the nodes that reported it and when (RFC 3339); and `seen`, which a decision
    on it signs and which changes when a node is added. `confirmed`: the nodes whose own digest there is as the reports
    say, by their own word; the digests of the others are the reporters' word. Empty: only the word of the nodes that
    reported it, and a decision on it settles no node.

        Attributes:
            index (int):
            seen (str):
            sides (list['DifferenceSightingSidesItem']):
            reported (list['DifferenceSightingReportedItem']):
            confirmed (list[int]):
    """

    index: int
    seen: str
    sides: list["DifferenceSightingSidesItem"]
    reported: list["DifferenceSightingReportedItem"]
    confirmed: list[int]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.difference_sighting_sides_item import DifferenceSightingSidesItem
        from ..models.difference_sighting_reported_item import (
            DifferenceSightingReportedItem,
        )

        index = self.index

        seen = self.seen

        sides = []
        for sides_item_data in self.sides:
            sides_item = sides_item_data.to_dict()
            sides.append(sides_item)

        reported = []
        for reported_item_data in self.reported:
            reported_item = reported_item_data.to_dict()
            reported.append(reported_item)

        confirmed = self.confirmed

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "index": index,
                "seen": seen,
                "sides": sides,
                "reported": reported,
                "confirmed": confirmed,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.difference_sighting_sides_item import DifferenceSightingSidesItem
        from ..models.difference_sighting_reported_item import (
            DifferenceSightingReportedItem,
        )

        d = dict(src_dict)
        index = d.pop("index")

        seen = d.pop("seen")

        sides = []
        _sides = d.pop("sides")
        for sides_item_data in _sides:
            sides_item = DifferenceSightingSidesItem.from_dict(sides_item_data)

            sides.append(sides_item)

        reported = []
        _reported = d.pop("reported")
        for reported_item_data in _reported:
            reported_item = DifferenceSightingReportedItem.from_dict(reported_item_data)

            reported.append(reported_item)

        confirmed = cast(list[int], d.pop("confirmed"))

        difference_sighting = cls(
            index=index,
            seen=seen,
            sides=sides,
            reported=reported,
            confirmed=confirmed,
        )

        difference_sighting.additional_properties = d
        return difference_sighting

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
