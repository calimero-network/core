from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast, Union

T = TypeVar("T", bound="GroupBackupPieces")


@_attrs_define
class GroupBackupPieces:
    """
    Attributes:
        proven (Union[None, int]):
        copy (Union[None, int]):
        copy_written_at (Union[None, int]):
    """

    proven: Union[None, int]
    copy: Union[None, int]
    copy_written_at: Union[None, int]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        proven: Union[None, int]
        proven = self.proven

        copy: Union[None, int]
        copy = self.copy

        copy_written_at: Union[None, int]
        copy_written_at = self.copy_written_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "proven": proven,
                "copy": copy,
                "copyWrittenAt": copy_written_at,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)

        def _parse_proven(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        proven = _parse_proven(d.pop("proven"))

        def _parse_copy(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        copy = _parse_copy(d.pop("copy"))

        def _parse_copy_written_at(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        copy_written_at = _parse_copy_written_at(d.pop("copyWrittenAt"))

        group_backup_pieces = cls(
            proven=proven,
            copy=copy,
            copy_written_at=copy_written_at,
        )

        group_backup_pieces.additional_properties = d
        return group_backup_pieces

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
