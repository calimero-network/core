from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast, Union

T = TypeVar("T", bound="BackupBehind")


@_attrs_define
class BackupBehind:
    """A group `POST /ops/backup` backed up behind what the node applied: the fresh snapshot it asked for did not come in
    time, so it took the one before (`index`; `null`: the group had none) of what the node had applied (`applied`).
    Where no leader confirmed that the node was current, as of an app asked for with `all=true` that it could not bring
    up to its leader, `applied` is `index`.

        Attributes:
            subject (str):
            index (Union[None, int]):
            applied (int):
    """

    subject: str
    index: Union[None, int]
    applied: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        subject = self.subject

        index: Union[None, int]
        index = self.index

        applied = self.applied

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "subject": subject,
                "index": index,
                "applied": applied,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        subject = d.pop("subject")

        def _parse_index(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        index = _parse_index(d.pop("index"))

        applied = d.pop("applied")

        backup_behind = cls(
            subject=subject,
            index=index,
            applied=applied,
        )

        backup_behind.additional_properties = d
        return backup_behind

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
