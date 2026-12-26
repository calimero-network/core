from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.backup_behind import BackupBehind


T = TypeVar("T", bound="BackupWritten")


@_attrs_define
class BackupWritten:
    """What `POST /ops/backup` answers: how many backups were written (`written`), the subjects (an app id, `system`, a
    session or tenant group's subject) whose backup the directory now holds (`backedUp`), the groups it skipped because
    the node stopped holding them or backing them up while the backup ran, holds nothing of them yet, left them to their
    leader, which answered while this node's copy was behind, or follows an app's leader and is behind it (`skipped`),
    and the groups backed up from a snapshot behind what the node applied, or with none, or that no leader confirmed as
    current (`behind`). Each list is left out when empty, as a node before 1.0.0-rc.43 leaves all three. `filesWaiting`:
    how many pieces of files the backups on this node still wait for, which its next passes copy; left out while that is
    not known.

        Attributes:
            written (int):
            backed_up (Union[Unset, list[str]]):
            skipped (Union[Unset, list[str]]):
            behind (Union[Unset, list['BackupBehind']]):
            files_waiting (Union[Unset, int]):
    """

    written: int
    backed_up: Union[Unset, list[str]] = UNSET
    skipped: Union[Unset, list[str]] = UNSET
    behind: Union[Unset, list["BackupBehind"]] = UNSET
    files_waiting: Union[Unset, int] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.backup_behind import BackupBehind

        written = self.written

        backed_up: Union[Unset, list[str]] = UNSET
        if not isinstance(self.backed_up, Unset):
            backed_up = self.backed_up

        skipped: Union[Unset, list[str]] = UNSET
        if not isinstance(self.skipped, Unset):
            skipped = self.skipped

        behind: Union[Unset, list[dict[str, Any]]] = UNSET
        if not isinstance(self.behind, Unset):
            behind = []
            for behind_item_data in self.behind:
                behind_item = behind_item_data.to_dict()
                behind.append(behind_item)

        files_waiting = self.files_waiting

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "written": written,
            }
        )
        if backed_up is not UNSET:
            field_dict["backedUp"] = backed_up
        if skipped is not UNSET:
            field_dict["skipped"] = skipped
        if behind is not UNSET:
            field_dict["behind"] = behind
        if files_waiting is not UNSET:
            field_dict["filesWaiting"] = files_waiting

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.backup_behind import BackupBehind

        d = dict(src_dict)
        written = d.pop("written")

        backed_up = cast(list[str], d.pop("backedUp", UNSET))

        skipped = cast(list[str], d.pop("skipped", UNSET))

        behind = []
        _behind = d.pop("behind", UNSET)
        for behind_item_data in _behind or []:
            behind_item = BackupBehind.from_dict(behind_item_data)

            behind.append(behind_item)

        files_waiting = d.pop("filesWaiting", UNSET)

        backup_written = cls(
            written=written,
            backed_up=backed_up,
            skipped=skipped,
            behind=behind,
            files_waiting=files_waiting,
        )

        backup_written.additional_properties = d
        return backup_written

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
