from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast, Union

T = TypeVar("T", bound="BackupsStatusKeyCopyType0")


@_attrs_define
class BackupsStatusKeyCopyType0:
    """
    Attributes:
        release (str):
        written_at (Union[None, int]):
        good (bool):
    """

    release: str
    written_at: Union[None, int]
    good: bool
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        release = self.release

        written_at: Union[None, int]
        written_at = self.written_at

        good = self.good

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "release": release,
                "writtenAt": written_at,
                "good": good,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        release = d.pop("release")

        def _parse_written_at(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        written_at = _parse_written_at(d.pop("writtenAt"))

        good = d.pop("good")

        backups_status_key_copy_type_0 = cls(
            release=release,
            written_at=written_at,
            good=good,
        )

        backups_status_key_copy_type_0.additional_properties = d
        return backups_status_key_copy_type_0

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
