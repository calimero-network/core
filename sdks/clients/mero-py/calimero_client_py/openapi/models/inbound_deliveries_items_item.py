from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="InboundDeliveriesItemsItem")


@_attrs_define
class InboundDeliveriesItemsItem:
    """
    Attributes:
        route (str):
        at_ms (int):
        status (int):
        bytes_ (int):
        ms (int):
        code (Union[Unset, str]):
    """

    route: str
    at_ms: int
    status: int
    bytes_: int
    ms: int
    code: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        route = self.route

        at_ms = self.at_ms

        status = self.status

        bytes_ = self.bytes_

        ms = self.ms

        code = self.code

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "route": route,
                "atMs": at_ms,
                "status": status,
                "bytes": bytes_,
                "ms": ms,
            }
        )
        if code is not UNSET:
            field_dict["code"] = code

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        route = d.pop("route")

        at_ms = d.pop("atMs")

        status = d.pop("status")

        bytes_ = d.pop("bytes")

        ms = d.pop("ms")

        code = d.pop("code", UNSET)

        inbound_deliveries_items_item = cls(
            route=route,
            at_ms=at_ms,
            status=status,
            bytes_=bytes_,
            ms=ms,
            code=code,
        )

        inbound_deliveries_items_item.additional_properties = d
        return inbound_deliveries_items_item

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
