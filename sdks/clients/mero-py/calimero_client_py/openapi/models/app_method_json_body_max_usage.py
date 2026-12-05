from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="AppMethodJsonBodyMaxUsage")


@_attrs_define
class AppMethodJsonBodyMaxUsage:
    """
    Attributes:
        fuel (str): an unsigned 64-bit integer as a decimal string, exact past 2^53
        wall_ms (str): an unsigned 64-bit integer as a decimal string, exact past 2^53
    """

    fuel: str
    wall_ms: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        fuel = self.fuel

        wall_ms = self.wall_ms

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "fuel": fuel,
                "wallMs": wall_ms,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        fuel = d.pop("fuel")

        wall_ms = d.pop("wallMs")

        app_method_json_body_max_usage = cls(
            fuel=fuel,
            wall_ms=wall_ms,
        )

        app_method_json_body_max_usage.additional_properties = d
        return app_method_json_body_max_usage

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
