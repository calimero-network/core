from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="OpsBuildBody")


@_attrs_define
class OpsBuildBody:
    """
    Attributes:
        minute (int):
        founding (Union[Unset, str]):
        unproven (Union[Unset, bool]):
        brought_back (Union[Unset, str]):
    """

    minute: int
    founding: Union[Unset, str] = UNSET
    unproven: Union[Unset, bool] = UNSET
    brought_back: Union[Unset, str] = UNSET

    def to_dict(self) -> dict[str, Any]:
        minute = self.minute

        founding = self.founding

        unproven = self.unproven

        brought_back = self.brought_back

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "minute": minute,
            }
        )
        if founding is not UNSET:
            field_dict["founding"] = founding
        if unproven is not UNSET:
            field_dict["unproven"] = unproven
        if brought_back is not UNSET:
            field_dict["broughtBack"] = brought_back

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        minute = d.pop("minute")

        founding = d.pop("founding", UNSET)

        unproven = d.pop("unproven", UNSET)

        brought_back = d.pop("broughtBack", UNSET)

        ops_build_body = cls(
            minute=minute,
            founding=founding,
            unproven=unproven,
            brought_back=brought_back,
        )

        return ops_build_body
