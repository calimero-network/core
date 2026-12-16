from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="GateKeysGateKeysAdditionalProperty")


@_attrs_define
class GateKeysGateKeysAdditionalProperty:
    """
    Attributes:
        added_by (str):
        added_at (int):
        label (Union[Unset, str]):
    """

    added_by: str
    added_at: int
    label: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        added_by = self.added_by

        added_at = self.added_at

        label = self.label

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "addedBy": added_by,
                "addedAt": added_at,
            }
        )
        if label is not UNSET:
            field_dict["label"] = label

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        added_by = d.pop("addedBy")

        added_at = d.pop("addedAt")

        label = d.pop("label", UNSET)

        gate_keys_gate_keys_additional_property = cls(
            added_by=added_by,
            added_at=added_at,
            label=label,
        )

        gate_keys_gate_keys_additional_property.additional_properties = d
        return gate_keys_gate_keys_additional_property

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
