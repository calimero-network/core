from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.undo_part_files_state import UndoPartFilesState
from typing import cast, Union

T = TypeVar("T", bound="UndoPartFiles")


@_attrs_define
class UndoPartFiles:
    """
    Attributes:
        state (UndoPartFilesState):
        read (int):
        of (Union[None, int]):
    """

    state: UndoPartFilesState
    read: int
    of: Union[None, int]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        state = self.state.value

        read = self.read

        of: Union[None, int]
        of = self.of

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "state": state,
                "read": read,
                "of": of,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        state = UndoPartFilesState(d.pop("state"))

        read = d.pop("read")

        def _parse_of(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        of = _parse_of(d.pop("of"))

        undo_part_files = cls(
            state=state,
            read=read,
            of=of,
        )

        undo_part_files.additional_properties = d
        return undo_part_files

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
