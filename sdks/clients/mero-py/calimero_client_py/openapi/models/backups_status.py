from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.backups_status_key_copy_type_0 import BackupsStatusKeyCopyType0


T = TypeVar("T", bound="BackupsStatus")


@_attrs_define
class BackupsStatus:
    """A node's `--backup-dir` as its last backup pass, which ended at `checkedAt` (Unix seconds), found it: the cluster
    key's copy for this node's release (`keyCopy`), how many groups the pass covered and how many of those have a good
    newest backup. 0 groups: nothing was checked (the node leads no group). `null` and 0 before the first pass.
    `pieces`: apps are backed up in pieces, not as whole states. `piecesFault` says why not, or why the pieces are not
    known to be taken away, and is `null` when all is well: `clusterVersion` (the cluster version does not bring pieces
    yet), `noUploader` (`--backup-upload-state` or `--backup-upload-url` is not set), `otherUrl` (the state file names
    another address than `--backup-upload-url`) or `uploaderSilent` (the state file does not read, or says no answer of
    the bucket in the last 7 days).

        Attributes:
            checked_at (Union[None, int]):
            key_copy (Union['BackupsStatusKeyCopyType0', None]):
            groups (int):
            good (int):
            pieces (Union[Unset, bool]):
            pieces_fault (Union[None, Unset, str]):
    """

    checked_at: Union[None, int]
    key_copy: Union["BackupsStatusKeyCopyType0", None]
    groups: int
    good: int
    pieces: Union[Unset, bool] = UNSET
    pieces_fault: Union[None, Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.backups_status_key_copy_type_0 import BackupsStatusKeyCopyType0

        checked_at: Union[None, int]
        checked_at = self.checked_at

        key_copy: Union[None, dict[str, Any]]
        if isinstance(self.key_copy, BackupsStatusKeyCopyType0):
            key_copy = self.key_copy.to_dict()
        else:
            key_copy = self.key_copy

        groups = self.groups

        good = self.good

        pieces = self.pieces

        pieces_fault: Union[None, Unset, str]
        if isinstance(self.pieces_fault, Unset):
            pieces_fault = UNSET
        else:
            pieces_fault = self.pieces_fault

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "checkedAt": checked_at,
                "keyCopy": key_copy,
                "groups": groups,
                "good": good,
            }
        )
        if pieces is not UNSET:
            field_dict["pieces"] = pieces
        if pieces_fault is not UNSET:
            field_dict["piecesFault"] = pieces_fault

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.backups_status_key_copy_type_0 import BackupsStatusKeyCopyType0

        d = dict(src_dict)

        def _parse_checked_at(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        checked_at = _parse_checked_at(d.pop("checkedAt"))

        def _parse_key_copy(data: object) -> Union["BackupsStatusKeyCopyType0", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                key_copy_type_0 = BackupsStatusKeyCopyType0.from_dict(data)

                return key_copy_type_0
            except:  # noqa: E722
                pass
            return cast(Union["BackupsStatusKeyCopyType0", None], data)

        key_copy = _parse_key_copy(d.pop("keyCopy"))

        groups = d.pop("groups")

        good = d.pop("good")

        pieces = d.pop("pieces", UNSET)

        def _parse_pieces_fault(data: object) -> Union[None, Unset, str]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, str], data)

        pieces_fault = _parse_pieces_fault(d.pop("piecesFault", UNSET))

        backups_status = cls(
            checked_at=checked_at,
            key_copy=key_copy,
            groups=groups,
            good=good,
            pieces=pieces,
            pieces_fault=pieces_fault,
        )

        backups_status.additional_properties = d
        return backups_status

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
