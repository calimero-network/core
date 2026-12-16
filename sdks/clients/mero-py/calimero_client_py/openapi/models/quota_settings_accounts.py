from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.account_quotas import AccountQuotas


T = TypeVar("T", bound="QuotaSettingsAccounts")


@_attrs_define
class QuotaSettingsAccounts:
    """ """

    additional_properties: dict[str, "AccountQuotas"] = _attrs_field(
        init=False, factory=dict
    )

    def to_dict(self) -> dict[str, Any]:
        from ..models.account_quotas import AccountQuotas

        field_dict: dict[str, Any] = {}
        for prop_name, prop in self.additional_properties.items():
            field_dict[prop_name] = prop.to_dict()

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.account_quotas import AccountQuotas

        d = dict(src_dict)
        quota_settings_accounts = cls()

        additional_properties = {}
        for prop_name, prop_dict in d.items():
            additional_property = AccountQuotas.from_dict(prop_dict)

            additional_properties[prop_name] = additional_property

        quota_settings_accounts.additional_properties = additional_properties
        return quota_settings_accounts

    @property
    def additional_keys(self) -> list[str]:
        return list(self.additional_properties.keys())

    def __getitem__(self, key: str) -> "AccountQuotas":
        return self.additional_properties[key]

    def __setitem__(self, key: str, value: "AccountQuotas") -> None:
        self.additional_properties[key] = value

    def __delitem__(self, key: str) -> None:
        del self.additional_properties[key]

    def __contains__(self, key: str) -> bool:
        return key in self.additional_properties
