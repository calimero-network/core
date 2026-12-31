from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.app_not_compared_missing_item import AppNotComparedMissingItem


T = TypeVar("T", bound="AppNotCompared")


@_attrs_define
class AppNotCompared:
    """An app whose leader's last comparison of its replicas' states lacked one of its other voters, since when (RFC 3339),
    and the voters that are missing: `noDigests` (down, unreachable or without a whole copy) or `notComparable` (it lags
    too far, or its release makes digests of another kind).

        Attributes:
            app (str):
            group (int):
            since (str):
            missing (list['AppNotComparedMissingItem']):
    """

    app: str
    group: int
    since: str
    missing: list["AppNotComparedMissingItem"]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.app_not_compared_missing_item import AppNotComparedMissingItem

        app = self.app

        group = self.group

        since = self.since

        missing = []
        for missing_item_data in self.missing:
            missing_item = missing_item_data.to_dict()
            missing.append(missing_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "group": group,
                "since": since,
                "missing": missing,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.app_not_compared_missing_item import AppNotComparedMissingItem

        d = dict(src_dict)
        app = d.pop("app")

        group = d.pop("group")

        since = d.pop("since")

        missing = []
        _missing = d.pop("missing")
        for missing_item_data in _missing:
            missing_item = AppNotComparedMissingItem.from_dict(missing_item_data)

            missing.append(missing_item)

        app_not_compared = cls(
            app=app,
            group=group,
            since=since,
            missing=missing,
        )

        app_not_compared.additional_properties = d
        return app_not_compared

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
