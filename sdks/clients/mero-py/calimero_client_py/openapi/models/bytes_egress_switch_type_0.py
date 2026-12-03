from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="BytesEgressSwitchType0")


@_attrs_define
class BytesEgressSwitchType0:
    """
    Attributes:
        on (bool):
        by (str):
        at_ms (int):
        epoch (int):
    """

    on: bool
    by: str
    at_ms: int
    epoch: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        on = self.on

        by = self.by

        at_ms = self.at_ms

        epoch = self.epoch

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "on": on,
                "by": by,
                "atMs": at_ms,
                "epoch": epoch,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        on = d.pop("on")

        by = d.pop("by")

        at_ms = d.pop("atMs")

        epoch = d.pop("epoch")

        bytes_egress_switch_type_0 = cls(
            on=on,
            by=by,
            at_ms=at_ms,
            epoch=epoch,
        )

        bytes_egress_switch_type_0.additional_properties = d
        return bytes_egress_switch_type_0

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
