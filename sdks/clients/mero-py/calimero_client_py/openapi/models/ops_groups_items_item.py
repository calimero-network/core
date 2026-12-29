from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.group_backup import GroupBackup


T = TypeVar("T", bound="OpsGroupsItemsItem")


@_attrs_define
class OpsGroupsItemsItem:
    """
    Attributes:
        family (str):
        key (str):
        group (int):
        role (str):
        leader (Union[None, int]):
        term (int):
        last_log (Union[None, int]):
        applied (int):
        lag (int):
        voters (list[int]):
        learners (list[int]):
        state_bytes (Union[None, int]):
        stopped (bool):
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

    family: str
    key: str
    group: int
    role: str
    leader: Union[None, int]
    term: int
    last_log: Union[None, int]
    applied: int
    lag: int
    voters: list[int]
    learners: list[int]
    state_bytes: Union[None, int]
    stopped: bool
    backup: Union[Unset, "GroupBackup"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.group_backup import GroupBackup

        family = self.family

        key = self.key

        group = self.group

        role = self.role

        leader: Union[None, int]
        leader = self.leader

        term = self.term

        last_log: Union[None, int]
        last_log = self.last_log

        applied = self.applied

        lag = self.lag

        voters = self.voters

        learners = self.learners

        state_bytes: Union[None, int]
        state_bytes = self.state_bytes

        stopped = self.stopped

        backup: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.backup, Unset):
            backup = self.backup.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "family": family,
                "key": key,
                "group": group,
                "role": role,
                "leader": leader,
                "term": term,
                "lastLog": last_log,
                "applied": applied,
                "lag": lag,
                "voters": voters,
                "learners": learners,
                "stateBytes": state_bytes,
                "stopped": stopped,
            }
        )
        if backup is not UNSET:
            field_dict["backup"] = backup

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.group_backup import GroupBackup

        d = dict(src_dict)
        family = d.pop("family")

        key = d.pop("key")

        group = d.pop("group")

        role = d.pop("role")

        def _parse_leader(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        leader = _parse_leader(d.pop("leader"))

        term = d.pop("term")

        def _parse_last_log(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        last_log = _parse_last_log(d.pop("lastLog"))

        applied = d.pop("applied")

        lag = d.pop("lag")

        voters = cast(list[int], d.pop("voters"))

        learners = cast(list[int], d.pop("learners"))

        def _parse_state_bytes(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        state_bytes = _parse_state_bytes(d.pop("stateBytes"))

        stopped = d.pop("stopped")

        _backup = d.pop("backup", UNSET)
        backup: Union[Unset, GroupBackup]
        if isinstance(_backup, Unset):
            backup = UNSET
        else:
            backup = GroupBackup.from_dict(_backup)

        ops_groups_items_item = cls(
            family=family,
            key=key,
            group=group,
            role=role,
            leader=leader,
            term=term,
            last_log=last_log,
            applied=applied,
            lag=lag,
            voters=voters,
            learners=learners,
            state_bytes=state_bytes,
            stopped=stopped,
            backup=backup,
        )

        ops_groups_items_item.additional_properties = d
        return ops_groups_items_item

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
