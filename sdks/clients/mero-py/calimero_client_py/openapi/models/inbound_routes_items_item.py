from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

T = TypeVar("T", bound="InboundRoutesItemsItem")


@_attrs_define
class InboundRoutesItemsItem:
    """
    Attributes:
        route (str):
        mode (str):
        methods (list[str]):
        verify (str):
        callers (str):
        on (bool):
        url (Union[Unset, str]):
    """

    route: str
    mode: str
    methods: list[str]
    verify: str
    callers: str
    on: bool
    url: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        route = self.route

        mode = self.mode

        methods = self.methods

        verify = self.verify

        callers = self.callers

        on = self.on

        url = self.url

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "route": route,
                "mode": mode,
                "methods": methods,
                "verify": verify,
                "callers": callers,
                "on": on,
            }
        )
        if url is not UNSET:
            field_dict["url"] = url

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        route = d.pop("route")

        mode = d.pop("mode")

        methods = cast(list[str], d.pop("methods"))

        verify = d.pop("verify")

        callers = d.pop("callers")

        on = d.pop("on")

        url = d.pop("url", UNSET)

        inbound_routes_items_item = cls(
            route=route,
            mode=mode,
            methods=methods,
            verify=verify,
            callers=callers,
            on=on,
            url=url,
        )

        inbound_routes_items_item.additional_properties = d
        return inbound_routes_items_item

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
