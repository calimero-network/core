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
    from ..models.ops_status_items_item_newest_backup import (
        OpsStatusItemsItemNewestBackup,
    )
    from ..models.ops_status_items_item_differs import OpsStatusItemsItemDiffers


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
            it up), `stopped` (the group is stopped on this node), `behind` (backed up behind what the node had applied, a
            system, session or organization group no leader confirmed as current, or an app this node follows and could not
            bring up to its leader, which it then does not back up), `unreadable`, `files` (some bytes of the app's files
            are not in the directory yet), `unclear` (the backup written last is not the one at the highest log index) or
            `keyCopy`. An idle group's backup stays the newest while `index` is what the group applied.
        backed_up_by (Union[Unset, int]):
        newest_backup (Union[Unset, OpsStatusItemsItemNewestBackup]):
        differs (Union[Unset, OpsStatusItemsItemDiffers]):
    """

    app: str
    status: "GroupStatus"
    backup: Union[Unset, "GroupBackup"] = UNSET
    backed_up_by: Union[Unset, int] = UNSET
    newest_backup: Union[Unset, "OpsStatusItemsItemNewestBackup"] = UNSET
    differs: Union[Unset, "OpsStatusItemsItemDiffers"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.group_status import GroupStatus
        from ..models.group_backup import GroupBackup
        from ..models.ops_status_items_item_newest_backup import (
            OpsStatusItemsItemNewestBackup,
        )
        from ..models.ops_status_items_item_differs import OpsStatusItemsItemDiffers

        app = self.app

        status = self.status.to_dict()

        backup: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.backup, Unset):
            backup = self.backup.to_dict()

        backed_up_by = self.backed_up_by

        newest_backup: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.newest_backup, Unset):
            newest_backup = self.newest_backup.to_dict()

        differs: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.differs, Unset):
            differs = self.differs.to_dict()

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
        if backed_up_by is not UNSET:
            field_dict["backedUpBy"] = backed_up_by
        if newest_backup is not UNSET:
            field_dict["newestBackup"] = newest_backup
        if differs is not UNSET:
            field_dict["differs"] = differs

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.group_status import GroupStatus
        from ..models.group_backup import GroupBackup
        from ..models.ops_status_items_item_newest_backup import (
            OpsStatusItemsItemNewestBackup,
        )
        from ..models.ops_status_items_item_differs import OpsStatusItemsItemDiffers

        d = dict(src_dict)
        app = d.pop("app")

        status = GroupStatus.from_dict(d.pop("status"))

        _backup = d.pop("backup", UNSET)
        backup: Union[Unset, GroupBackup]
        if isinstance(_backup, Unset):
            backup = UNSET
        else:
            backup = GroupBackup.from_dict(_backup)

        backed_up_by = d.pop("backedUpBy", UNSET)

        _newest_backup = d.pop("newestBackup", UNSET)
        newest_backup: Union[Unset, OpsStatusItemsItemNewestBackup]
        if isinstance(_newest_backup, Unset):
            newest_backup = UNSET
        else:
            newest_backup = OpsStatusItemsItemNewestBackup.from_dict(_newest_backup)

        _differs = d.pop("differs", UNSET)
        differs: Union[Unset, OpsStatusItemsItemDiffers]
        if isinstance(_differs, Unset):
            differs = UNSET
        else:
            differs = OpsStatusItemsItemDiffers.from_dict(_differs)

        ops_status_items_item = cls(
            app=app,
            status=status,
            backup=backup,
            backed_up_by=backed_up_by,
            newest_backup=newest_backup,
            differs=differs,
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
