from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.operator_grant import OperatorGrant


T = TypeVar("T", bound="OperatorSecretView")


@_attrs_define
class OperatorSecretView:
    """An operator's secret, never its value: its fingerprint (the first 16 hex digits of the value's SHA-256), when it was
    set (Unix seconds), the packages, signers and hosts it is scoped to, and its grants (none: no instance gets it).

        Attributes:
            name (str):
            fingerprint (str):
            set_at (int):
            packages (list[str]):
            signers (list[str]):
            hosts (list[str]):
            grants (list['OperatorGrant']):
    """

    name: str
    fingerprint: str
    set_at: int
    packages: list[str]
    signers: list[str]
    hosts: list[str]
    grants: list["OperatorGrant"]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_grant import OperatorGrant

        name = self.name

        fingerprint = self.fingerprint

        set_at = self.set_at

        packages = self.packages

        signers = self.signers

        hosts = self.hosts

        grants = []
        for grants_item_data in self.grants:
            grants_item = grants_item_data.to_dict()
            grants.append(grants_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "name": name,
                "fingerprint": fingerprint,
                "setAt": set_at,
                "packages": packages,
                "signers": signers,
                "hosts": hosts,
                "grants": grants,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_grant import OperatorGrant

        d = dict(src_dict)
        name = d.pop("name")

        fingerprint = d.pop("fingerprint")

        set_at = d.pop("setAt")

        packages = cast(list[str], d.pop("packages"))

        signers = cast(list[str], d.pop("signers"))

        hosts = cast(list[str], d.pop("hosts"))

        grants = []
        _grants = d.pop("grants")
        for grants_item_data in _grants:
            grants_item = OperatorGrant.from_dict(grants_item_data)

            grants.append(grants_item)

        operator_secret_view = cls(
            name=name,
            fingerprint=fingerprint,
            set_at=set_at,
            packages=packages,
            signers=signers,
            hosts=hosts,
            grants=grants,
        )

        operator_secret_view.additional_properties = d
        return operator_secret_view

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
