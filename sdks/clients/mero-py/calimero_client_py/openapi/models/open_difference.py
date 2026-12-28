from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.difference_sighting import DifferenceSighting
    from ..models.open_difference_full_by_item import OpenDifferenceFullByItem


T = TypeVar("T", bound="OpenDifference")


@_attrs_define
class OpenDifference:
    """The differences between the replicas of one app group. `current`: the app runs on this group now, else it left it (a
    restore, an undo). `logged`: root's log has them, so every node shows them and they can be decided on; else only the
    node that answers has them yet. `full`: it differed more often than `sightings` shows, as the nodes in `fullBy`
    reported (when: RFC 3339). `seen`: what a decision on all of it signs, that no replica of a group the app left was
    right, or, once each sighting is decided, that `full` is signed off.

        Attributes:
            app (str):
            group (int):
            current (bool):
            logged (bool):
            full (bool):
            full_by (list['OpenDifferenceFullByItem']):
            seen (str):
            sightings (list['DifferenceSighting']):
    """

    app: str
    group: int
    current: bool
    logged: bool
    full: bool
    full_by: list["OpenDifferenceFullByItem"]
    seen: str
    sightings: list["DifferenceSighting"]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.difference_sighting import DifferenceSighting
        from ..models.open_difference_full_by_item import OpenDifferenceFullByItem

        app = self.app

        group = self.group

        current = self.current

        logged = self.logged

        full = self.full

        full_by = []
        for full_by_item_data in self.full_by:
            full_by_item = full_by_item_data.to_dict()
            full_by.append(full_by_item)

        seen = self.seen

        sightings = []
        for sightings_item_data in self.sightings:
            sightings_item = sightings_item_data.to_dict()
            sightings.append(sightings_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "group": group,
                "current": current,
                "logged": logged,
                "full": full,
                "fullBy": full_by,
                "seen": seen,
                "sightings": sightings,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.difference_sighting import DifferenceSighting
        from ..models.open_difference_full_by_item import OpenDifferenceFullByItem

        d = dict(src_dict)
        app = d.pop("app")

        group = d.pop("group")

        current = d.pop("current")

        logged = d.pop("logged")

        full = d.pop("full")

        full_by = []
        _full_by = d.pop("fullBy")
        for full_by_item_data in _full_by:
            full_by_item = OpenDifferenceFullByItem.from_dict(full_by_item_data)

            full_by.append(full_by_item)

        seen = d.pop("seen")

        sightings = []
        _sightings = d.pop("sightings")
        for sightings_item_data in _sightings:
            sightings_item = DifferenceSighting.from_dict(sightings_item_data)

            sightings.append(sightings_item)

        open_difference = cls(
            app=app,
            group=group,
            current=current,
            logged=logged,
            full=full,
            full_by=full_by,
            seen=seen,
            sightings=sightings,
        )

        open_difference.additional_properties = d
        return open_difference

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
