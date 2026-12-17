from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.account_change_type_0 import AccountChangeType0
    from ..models.account_change_type_1 import AccountChangeType1


T = TypeVar("T", bound="PendingChange")


@_attrs_define
class PendingChange:
    """A change of the account under way, which finishes once `readyAt` passed (`POST /auth/changes/finish`) unless another
    passkey cancels it (`POST /auth/changes/cancel`): `change` names it (`removePasskey` with `credentialId`, or
    `recoveryCode`, replaced when `recoveryKey` is the new code's public key, else removed); `by` is the passkey that
    started it; times are Unix seconds.

        Attributes:
            change (Union['AccountChangeType0', 'AccountChangeType1']): A change of the account that waits: removing a
                passkey, or replacing or removing the recovery code.
            by (str):
            started_at (int):
            ready_at (int):
            recovery_key (Union[Unset, str]):
    """

    change: Union["AccountChangeType0", "AccountChangeType1"]
    by: str
    started_at: int
    ready_at: int
    recovery_key: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1

        change: dict[str, Any]
        if isinstance(self.change, AccountChangeType0):
            change = self.change.to_dict()
        else:
            change = self.change.to_dict()

        by = self.by

        started_at = self.started_at

        ready_at = self.ready_at

        recovery_key = self.recovery_key

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "change": change,
                "by": by,
                "startedAt": started_at,
                "readyAt": ready_at,
            }
        )
        if recovery_key is not UNSET:
            field_dict["recoveryKey"] = recovery_key

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1

        d = dict(src_dict)

        def _parse_change(
            data: object,
        ) -> Union["AccountChangeType0", "AccountChangeType1"]:
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                componentsschemas_account_change_type_0 = AccountChangeType0.from_dict(
                    data
                )

                return componentsschemas_account_change_type_0
            except:  # noqa: E722
                pass
            if not isinstance(data, dict):
                raise TypeError()
            componentsschemas_account_change_type_1 = AccountChangeType1.from_dict(data)

            return componentsschemas_account_change_type_1

        change = _parse_change(d.pop("change"))

        by = d.pop("by")

        started_at = d.pop("startedAt")

        ready_at = d.pop("readyAt")

        recovery_key = d.pop("recoveryKey", UNSET)

        pending_change = cls(
            change=change,
            by=by,
            started_at=started_at,
            ready_at=ready_at,
            recovery_key=recovery_key,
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
