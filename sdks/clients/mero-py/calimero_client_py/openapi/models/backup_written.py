from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

T = TypeVar("T", bound="BackupWritten")


@_attrs_define
class BackupWritten:
    """What `POST /ops/backup` answers: how many backups were written (`written`), and each group by its subject (an app
    id, `system`, `session-{k}`, `tenant-{org}`): `backedUp`, whose snapshot is in the backup directory now; `skipped`,
    dropped from the node while the backup ran (not backed up, and no failure); `behind`, backed up from a snapshot
    behind what the node had applied. Each is left out while empty.

        Attributes:
            written (int):
            backed_up (Union[Unset, list[str]]):
            skipped (Union[Unset, list[str]]):
            behind (Union[Unset, list[str]]):
    """

    written: int
    backed_up: Union[Unset, list[str]] = UNSET
    skipped: Union[Unset, list[str]] = UNSET
    behind: Union[Unset, list[str]] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        written = self.written

        backed_up: Union[Unset, list[str]] = UNSET
        if not isinstance(self.backed_up, Unset):
            backed_up = self.backed_up

        skipped: Union[Unset, list[str]] = UNSET
        if not isinstance(self.skipped, Unset):
            skipped = self.skipped

        behind: Union[Unset, list[str]] = UNSET
        if not isinstance(self.behind, Unset):
            behind = self.behind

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

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        written = d.pop("written")

        backed_up = cast(list[str], d.pop("backedUp", UNSET))

        skipped = cast(list[str], d.pop("skipped", UNSET))

        behind = cast(list[str], d.pop("behind", UNSET))

        backup_written = cls(
            written=written,
            backed_up=backed_up,
            skipped=skipped,
            behind=behind,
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
