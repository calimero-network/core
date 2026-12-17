from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.pending_change import PendingChange


T = TypeVar("T", bound="RecoveryCode")


@_attrs_define
class RecoveryCode:
    """`POST /auth/recovery`: the account's recovery code, shown once; `pending` is the replacement under way when it waits
    (the code works once it finishes), left out when the code works now.

        Attributes:
            code (str):
            pending (Union[Unset, PendingChange]): A change of the account under way, which finishes once `readyAt` passed
                (`POST /auth/changes/finish`) unless another passkey cancels it (`POST /auth/changes/cancel`): `change` names it
                (`removePasskey` with `credentialId`, or `recoveryCode`, replaced when `recoveryKey` is the new code's public
                key, else removed); `by` is the passkey that started it; times are Unix seconds.
    """

    code: str
    pending: Union[Unset, "PendingChange"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.pending_change import PendingChange

        code = self.code

        pending: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.pending, Unset):
            pending = self.pending.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "code": code,
            }
        )
        if pending is not UNSET:
            field_dict["pending"] = pending

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.pending_change import PendingChange

        d = dict(src_dict)
        code = d.pop("code")

        _pending = d.pop("pending", UNSET)
        pending: Union[Unset, PendingChange]
        if isinstance(_pending, Unset):
            pending = UNSET
        else:
            pending = PendingChange.from_dict(_pending)

        recovery_code = cls(
            code=code,
            pending=pending,
        )

        recovery_code.additional_properties = d
        return recovery_code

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
