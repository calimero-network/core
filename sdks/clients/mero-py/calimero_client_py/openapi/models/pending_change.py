from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.pending_change_kind import PendingChangeKind
from typing import cast, Union

T = TypeVar("T", bound="PendingChange")


@_attrs_define
class PendingChange:
    """A change of the account under way, which finishes once `readyAt` passed (`POST /auth/changes/finish`) unless another
    passkey cancels it (`POST /auth/changes/cancel`): `removePasskey` (with `credentialId`), `replaceRecoveryCode` or
    `removeRecoveryCode`; `by` is the passkey that started it (Unix seconds).

        Attributes:
            kind (PendingChangeKind):
            credential_id (Union[None, str]):
            by (str):
            started_at (int):
            ready_at (int):
    """

    kind: PendingChangeKind
    credential_id: Union[None, str]
    by: str
    started_at: int
    ready_at: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        kind = self.kind.value

        credential_id: Union[None, str]
        credential_id = self.credential_id

        by = self.by

        started_at = self.started_at

        ready_at = self.ready_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "kind": kind,
                "credentialId": credential_id,
                "by": by,
                "startedAt": started_at,
                "readyAt": ready_at,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        kind = PendingChangeKind(d.pop("kind"))

        def _parse_credential_id(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        credential_id = _parse_credential_id(d.pop("credentialId"))

        by = d.pop("by")

        started_at = d.pop("startedAt")

        ready_at = d.pop("readyAt")

        pending_change = cls(
            kind=kind,
            credential_id=credential_id,
            by=by,
            started_at=started_at,
            ready_at=ready_at,
        )

        pending_change.additional_properties = d
        return pending_change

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
