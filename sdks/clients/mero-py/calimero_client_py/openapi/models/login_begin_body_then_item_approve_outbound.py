from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

T = TypeVar("T", bound="LoginBeginBodyThenItemApproveOutbound")


@_attrs_define
class LoginBeginBodyThenItemApproveOutbound:
    """
    Attributes:
        package (str):
        prefixes (list[str]):
        org (Union[Unset, str]):
        new_org (Union[Unset, str]):
        replace (Union[Unset, bool]):
    """

    package: str
    prefixes: list[str]
    org: Union[Unset, str] = UNSET
    new_org: Union[Unset, str] = UNSET
    replace: Union[Unset, bool] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        package = self.package

        prefixes = self.prefixes

        org = self.org

        new_org = self.new_org

        replace = self.replace

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "package": package,
                "prefixes": prefixes,
            }
        )
        if org is not UNSET:
            field_dict["org"] = org
        if new_org is not UNSET:
            field_dict["newOrg"] = new_org
        if replace is not UNSET:
            field_dict["replace"] = replace

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        package = d.pop("package")

        prefixes = cast(list[str], d.pop("prefixes"))

        org = d.pop("org", UNSET)

        new_org = d.pop("newOrg", UNSET)

        replace = d.pop("replace", UNSET)

        login_begin_body_then_item_approve_outbound = cls(
            package=package,
            prefixes=prefixes,
            org=org,
            new_org=new_org,
            replace=replace,
        )

        login_begin_body_then_item_approve_outbound.additional_properties = d
        return login_begin_body_then_item_approve_outbound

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
