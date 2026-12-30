from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.group_status import GroupStatus
    from ..models.group_backup import GroupBackup


T = TypeVar("T", bound="OpsStatusItemsItem")


@_attrs_define
class OpsStatusItemsItem:
    """
    Attributes:
        app (str):
        status (GroupStatus): A Raft group's status as one node sees it: the leader (`null`: none known), whether this
            node is it, the term, the last log index (`null`: an empty log), the applied index, and the voters and learners.
        backup (Union[Unset, GroupBackup]): A group's newest backup in the node's `--backup-dir`: the log index it is at
            and when it was written (Unix seconds; both `null` when no backup can be named the newest). `good`: the last
            pass backed the group up, and the backup's manifest, every frame of its file and the cluster key's copy for this
            node's release opened. `reason` says why it is not good (`null` when it is): `failed` (the pass could not back
            it up), `stopped` (the group is stopped on this node), `behind` (backed up behind what the node had applied, or
            a system, session or organization group no leader confirmed as current), `unreadable`, `files` (some bytes of
            the app's files are not in the directory yet), `unclear` (the backup written last is not the one at the highest
            log index), `keyCopy`, or, of an app whose log entries are backed up, `gap` (entries are in no pack this node
            wrote, and no full copy of its own is after them; another node's packs may hold them), `differs` (its replicas
            have different states), `notProven` (no majority of its voters confirmed a state for 10 minutes) or `lowDisk`
            (the disk has no room for more). An idle group's backup stays the newest while `index` is what the group
            applied; an organization's is written once what it holds changed, and once a day, so its `index` may be lower.
            `pieces` is there while the app's log entries are backed up every minute: `index` and `writtenAt` are then its
            last piece's, `proven` the index of the newest state a majority of its voters confirmed, `copy` the index of the
            node's newest full copy and `copyWrittenAt` when that was written (Unix seconds).
    """

    app: str
    status: "GroupStatus"
    backup: Union[Unset, "GroupBackup"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.group_status import GroupStatus
        from ..models.group_backup import GroupBackup

        app = self.app

        status = self.status.to_dict()

        backup: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.backup, Unset):
            backup = self.backup.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "status": status,
            }
        )
        if backup is not UNSET:
            field_dict["backup"] = backup

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.group_status import GroupStatus
        from ..models.group_backup import GroupBackup

        d = dict(src_dict)
        app = d.pop("app")

        status = GroupStatus.from_dict(d.pop("status"))

        _backup = d.pop("backup", UNSET)
        backup: Union[Unset, GroupBackup]
        if isinstance(_backup, Unset):
            backup = UNSET
        else:
            backup = GroupBackup.from_dict(_backup)

        ops_status_items_item = cls(
            app=app,
            status=status,
            backup=backup,
        )

        ops_status_items_item.additional_properties = d
        return ops_status_items_item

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
