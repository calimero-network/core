from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.group_backup_pieces import GroupBackupPieces


T = TypeVar("T", bound="GroupBackup")


@_attrs_define
class GroupBackup:
    """A group's newest backup in the node's `--backup-dir`: the log index it is at and when it was written (Unix seconds;
    both `null` when no backup can be named the newest). `good`: the last pass backed the group up, and the backup's
    manifest, every frame of its file and the cluster key's copy for this node's release opened. `reason` says why it is
    not good (`null` when it is): `failed` (the pass could not back it up), `stopped` (the group is stopped on this
    node), `behind` (backed up behind what the node had applied, or a system, session or organization group no leader
    confirmed as current), `unreadable`, `files` (some bytes of the app's files are not in the directory yet), `unclear`
    (the backup written last is not the one at the highest log index), `keyCopy`, or, of an app whose log entries are
    backed up, `gap` (entries are in no pack this node wrote, and no full copy of its own is after them; another node's
    packs may hold them), `differs` (its replicas have different states), `notProven` (no majority of its voters
    confirmed a state for 10 minutes) or `lowDisk` (the disk has no room for more). An idle group's backup stays the
    newest while `index` is what the group applied; an organization's is written once what it holds changed, and once a
    day, so its `index` may be lower. `pieces` is there while the app's log entries are backed up every minute: `index`
    and `writtenAt` are then its last piece's, `proven` the index of the newest state a majority of its voters
    confirmed, `copy` the index of the node's newest full copy and `copyWrittenAt` when that was written (Unix seconds).

        Attributes:
            index (Union[None, int]):
            written_at (Union[None, int]):
            good (bool):
            reason (Union[None, str]):
            pieces (Union[Unset, GroupBackupPieces]):
    """

    index: Union[None, int]
    written_at: Union[None, int]
    good: bool
    reason: Union[None, str]
    pieces: Union[Unset, "GroupBackupPieces"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.group_backup_pieces import GroupBackupPieces

        index: Union[None, int]
        index = self.index

        written_at: Union[None, int]
        written_at = self.written_at

        good = self.good

        reason: Union[None, str]
        reason = self.reason

        pieces: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.pieces, Unset):
            pieces = self.pieces.to_dict()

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
        if pieces is not UNSET:
            field_dict["pieces"] = pieces

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.group_backup_pieces import GroupBackupPieces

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

        _pieces = d.pop("pieces", UNSET)
        pieces: Union[Unset, GroupBackupPieces]
        if isinstance(_pieces, Unset):
            pieces = UNSET
        else:
            pieces = GroupBackupPieces.from_dict(_pieces)

        group_backup = cls(
            index=index,
            written_at=written_at,
            good=good,
            reason=reason,
            pieces=pieces,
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
