from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

T = TypeVar("T", bound="BytesEgressLogRowsItem")


@_attrs_define
class BytesEgressLogRowsItem:
    """
    Attributes:
        seq (int):
        refs (list[str]):
        ref_count (int):
        by (str):
        bytes_ (int):
        at_ms (int):
        count (int):
        whole (Union[Unset, bool]):
    """

    seq: int
    refs: list[str]
    ref_count: int
    by: str
    bytes_: int
    at_ms: int
    count: int
    whole: Union[Unset, bool] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        seq = self.seq

        refs = self.refs

        ref_count = self.ref_count

        by = self.by

        bytes_ = self.bytes_

        at_ms = self.at_ms

        count = self.count

        whole = self.whole

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "seq": seq,
                "refs": refs,
                "refCount": ref_count,
                "by": by,
                "bytes": bytes_,
                "atMs": at_ms,
                "count": count,
            }
        )
        if whole is not UNSET:
            field_dict["whole"] = whole

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        seq = d.pop("seq")

        refs = cast(list[str], d.pop("refs"))

        ref_count = d.pop("refCount")

        by = d.pop("by")

        bytes_ = d.pop("bytes")

        at_ms = d.pop("atMs")

        count = d.pop("count")

        whole = d.pop("whole", UNSET)

        bytes_egress_log_rows_item = cls(
            seq=seq,
            refs=refs,
            ref_count=ref_count,
            by=by,
            bytes_=bytes_,
            at_ms=at_ms,
            count=count,
            whole=whole,
        )

        bytes_egress_log_rows_item.additional_properties = d
        return bytes_egress_log_rows_item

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
