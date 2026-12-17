from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.activity_view_kind import ActivityViewKind
from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.account_change_type_0 import AccountChangeType0
    from ..models.account_change_type_1 import AccountChangeType1


T = TypeVar("T", bound="ActivityView")


@_attrs_define
class ActivityView:
    """One activity entry: a sign-in (its package and origin), an approval (its method and subject) or, from cluster
    version 1.0.2, a change to the account's security: `passkeyAdded` (`credentialId`, the passkey added; `passkey`
    approved it), `changeStarted` (`change`, `readyAt`), `changeCancelled` and `changeApplied` (`change`; for one that
    waited, `passkey` is the one that started it), `recoveryStarted` (`readyAt`; `passkey` is the one it would add).
    Every key present, those its kind does not have `null`.

        Attributes:
            at (int):
            passkey (str):
            kind (ActivityViewKind):
            app (Union[None, str]):
            origin (Union[None, str]):
            method (Union[None, str]):
            subject (Union[None, str]):
            credential_id (Union[None, str]):
            change (Union['AccountChangeType0', 'AccountChangeType1', None]):
            ready_at (Union[None, int]):
    """

    at: int
    passkey: str
    kind: ActivityViewKind
    app: Union[None, str]
    origin: Union[None, str]
    method: Union[None, str]
    subject: Union[None, str]
    credential_id: Union[None, str]
    change: Union["AccountChangeType0", "AccountChangeType1", None]
    ready_at: Union[None, int]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1

        at = self.at

        passkey = self.passkey

        kind = self.kind.value

        app: Union[None, str]
        app = self.app

        origin: Union[None, str]
        origin = self.origin

        method: Union[None, str]
        method = self.method

        subject: Union[None, str]
        subject = self.subject

        credential_id: Union[None, str]
        credential_id = self.credential_id

        change: Union[None, dict[str, Any]]
        if isinstance(self.change, AccountChangeType0):
            change = self.change.to_dict()
        elif isinstance(self.change, AccountChangeType1):
            change = self.change.to_dict()
        else:
            change = self.change

        ready_at: Union[None, int]
        ready_at = self.ready_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "at": at,
                "passkey": passkey,
                "kind": kind,
                "app": app,
                "origin": origin,
                "method": method,
                "subject": subject,
                "credentialId": credential_id,
                "change": change,
                "readyAt": ready_at,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1

        d = dict(src_dict)
        at = d.pop("at")

        passkey = d.pop("passkey")

        kind = ActivityViewKind(d.pop("kind"))

        def _parse_app(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        app = _parse_app(d.pop("app"))

        def _parse_origin(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        origin = _parse_origin(d.pop("origin"))

        def _parse_method(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        method = _parse_method(d.pop("method"))

        def _parse_subject(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        subject = _parse_subject(d.pop("subject"))

        def _parse_credential_id(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        credential_id = _parse_credential_id(d.pop("credentialId"))

        def _parse_change(
            data: object,
        ) -> Union["AccountChangeType0", "AccountChangeType1", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                componentsschemas_account_change_type_0 = AccountChangeType0.from_dict(
                    data
                )

                return componentsschemas_account_change_type_0
            except:  # noqa: E722
                pass
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                componentsschemas_account_change_type_1 = AccountChangeType1.from_dict(
                    data
                )

                return componentsschemas_account_change_type_1
            except:  # noqa: E722
                pass
            return cast(Union["AccountChangeType0", "AccountChangeType1", None], data)

        change = _parse_change(d.pop("change"))

        def _parse_ready_at(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        ready_at = _parse_ready_at(d.pop("readyAt"))

        activity_view = cls(
            at=at,
            passkey=passkey,
            kind=kind,
            app=app,
            origin=origin,
            method=method,
            subject=subject,
            credential_id=credential_id,
            change=change,
            ready_at=ready_at,
        )

        activity_view.additional_properties = d
        return activity_view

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
