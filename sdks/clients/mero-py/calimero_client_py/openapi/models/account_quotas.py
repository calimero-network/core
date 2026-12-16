from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="AccountQuotas")


@_attrs_define
class AccountQuotas:
    """One account's limits in place of the cluster's; a limit left out is the cluster's. `maxOrgs`: the organizations it
    owns, in place of `maxOrgsPerAccount`.

        Attributes:
            max_orgs (Union[Unset, int]):
    """

    max_orgs: Union[Unset, int] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        max_orgs = self.max_orgs

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if max_orgs is not UNSET:
            field_dict["maxOrgs"] = max_orgs

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        max_orgs = d.pop("maxOrgs", UNSET)

        account_quotas = cls(
            max_orgs=max_orgs,
        )

        account_quotas.additional_properties = d
        return account_quotas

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
