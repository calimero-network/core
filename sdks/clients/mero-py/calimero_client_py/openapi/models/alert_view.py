from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.alert_view_kind import AlertViewKind
from typing import cast, Union

T = TypeVar("T", bound="AlertView")


@_attrs_define
class AlertView:
    """One security alert: when (Unix seconds), the passkey that approved it (`null` for what a recovery code or a finish
    after the wait did), its kind, and the fields its kind has, the others `null`: `credentialId` (passkey and recovery
    kinds), `keyId` (`apiKeyCreated`), `readyAt` (a change or recovery under way), `removal`
    (`recoveryCodeChangePending`).

        Attributes:
            at (int):
            passkey (Union[None, str]):
            kind (AlertViewKind):
            credential_id (Union[None, str]):
            key_id (Union[None, str]):
            ready_at (Union[None, int]):
            removal (Union[None, bool]):
    """

    at: int
    passkey: Union[None, str]
    kind: AlertViewKind
    credential_id: Union[None, str]
    key_id: Union[None, str]
    ready_at: Union[None, int]
    removal: Union[None, bool]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        at = self.at

        passkey: Union[None, str]
        passkey = self.passkey

        kind = self.kind.value

        credential_id: Union[None, str]
        credential_id = self.credential_id

        key_id: Union[None, str]
        key_id = self.key_id

        ready_at: Union[None, int]
        ready_at = self.ready_at

        removal: Union[None, bool]
        removal = self.removal

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "at": at,
                "passkey": passkey,
                "kind": kind,
                "credentialId": credential_id,
                "keyId": key_id,
                "readyAt": ready_at,
                "removal": removal,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        at = d.pop("at")

        def _parse_passkey(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        passkey = _parse_passkey(d.pop("passkey"))

        kind = AlertViewKind(d.pop("kind"))

        def _parse_credential_id(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        credential_id = _parse_credential_id(d.pop("credentialId"))

        def _parse_key_id(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        key_id = _parse_key_id(d.pop("keyId"))

        def _parse_ready_at(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        ready_at = _parse_ready_at(d.pop("readyAt"))

        def _parse_removal(data: object) -> Union[None, bool]:
            if data is None:
                return data
            return cast(Union[None, bool], data)

        removal = _parse_removal(d.pop("removal"))

        alert_view = cls(
            at=at,
            passkey=passkey,
            kind=kind,
            credential_id=credential_id,
            key_id=key_id,
            ready_at=ready_at,
            removal=removal,
        )

        alert_view.additional_properties = d
        return alert_view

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
