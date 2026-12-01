from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="FileExportsExportsItem")


@_attrs_define
class FileExportsExportsItem:
    """
    Attributes:
        seq (int):
        id (str):
        by (str):
        count (int):
        first_ms (int):
        at_ms (int):
    """

    seq: int
    id: str
    by: str
    count: int
    first_ms: int
    at_ms: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        seq = self.seq

        id = self.id

        by = self.by

        count = self.count

        first_ms = self.first_ms

        at_ms = self.at_ms

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "seq": seq,
                "id": id,
                "by": by,
                "count": count,
                "firstMs": first_ms,
                "atMs": at_ms,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        seq = d.pop("seq")

        id = d.pop("id")

        by = d.pop("by")

        count = d.pop("count")

        first_ms = d.pop("firstMs")

        at_ms = d.pop("atMs")

        file_exports_exports_item = cls(
            seq=seq,
            id=id,
            by=by,
            count=count,
            first_ms=first_ms,
            at_ms=at_ms,
        )

        file_exports_exports_item.additional_properties = d
        return file_exports_exports_item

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
