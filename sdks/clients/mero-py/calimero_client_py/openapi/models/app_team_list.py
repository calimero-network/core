from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.app_team_list_mode import AppTeamListMode
from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.app_team_row import AppTeamRow


T = TypeVar("T", bound="AppTeamList")


@_attrs_define
class AppTeamList:
    """`GET /orgs/{org}/app-teams`: the organization's mode and its app teams.

    Attributes:
        mode (AppTeamListMode):
        items (list['AppTeamRow']):
        next_ (Union[None, str]):
    """

    mode: AppTeamListMode
    items: list["AppTeamRow"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.app_team_row import AppTeamRow

        mode = self.mode.value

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
                "mode": mode,
                "items": items,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.app_team_row import AppTeamRow

        d = dict(src_dict)
        mode = AppTeamListMode(d.pop("mode"))

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = AppTeamRow.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        app_team_list = cls(
            mode=mode,
            items=items,
            next_=next_,
        )

        app_team_list.additional_properties = d
        return app_team_list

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
