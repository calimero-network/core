from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast, Union

T = TypeVar("T", bound="BuildRefusedNearest")


@_attrs_define
class BuildRefusedNearest:
    """
    Attributes:
        before (Union[None, int]):
        after (Union[None, int]):
    """

    before: Union[None, int]
    after: Union[None, int]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        before: Union[None, int]
        before = self.before

        after: Union[None, int]
        after = self.after

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "before": before,
                "after": after,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)

        def _parse_before(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        before = _parse_before(d.pop("before"))

        def _parse_after(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        after = _parse_after(d.pop("after"))

        build_refused_nearest = cls(
            before=before,
            after=after,
        )

        build_refused_nearest.additional_properties = d
        return build_refused_nearest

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
