from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast, Union

T = TypeVar("T", bound="GroupBackup")


@_attrs_define
class GroupBackup:
    """A group's newest backup in the node's `--backup-dir`: the log index it is at and when it was written (Unix seconds;
    both `null` when no backup can be named the newest). `good`: the last pass backed the group up, and the backup's
    manifest, every frame of its file and the cluster key's copy for this node's release opened. `reason` says why it is
    not good (`null` when it is): `failed` (the pass could not back it up), `stopped` (the group is stopped on this
    node), `behind` (backed up behind what the node had applied, a system, session or organization group no leader
    confirmed as current, or an app this node follows and could not bring up to its leader, which it then does not back
    up), `unreadable`, `files` (some bytes of the app's files are not in the directory yet), `unclear` (the backup
    written last is not the one at the highest log index) or `keyCopy`. An idle group's backup stays the newest while
    `index` is what the group applied.

        Attributes:
            index (Union[None, int]):
            written_at (Union[None, int]):
            good (bool):
            reason (Union[None, str]):
    """

    index: Union[None, int]
    written_at: Union[None, int]
    good: bool
    reason: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        index: Union[None, int]
        index = self.index

        written_at: Union[None, int]
        written_at = self.written_at

        good = self.good

        reason: Union[None, str]
        reason = self.reason

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "index": index,
                "writtenAt": written_at,
                "good": good,
                "reason": reason,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)

        def _parse_index(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        index = _parse_index(d.pop("index"))

        def _parse_written_at(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        written_at = _parse_written_at(d.pop("writtenAt"))

        good = d.pop("good")

        def _parse_reason(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        reason = _parse_reason(d.pop("reason"))

        group_backup = cls(
            index=index,
            written_at=written_at,
            good=good,
            reason=reason,
        )

        group_backup.additional_properties = d
        return group_backup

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
