from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.member_security import MemberSecurity


T = TypeVar("T", bound="MemberSecurityList")


@_attrs_define
class MemberSecurityList:
    """`GET /orgs/{org}/members?detail=security`: each member the caller sees, with what tells whether their account is
    safe.

        Attributes:
            org_id (str):
            items (list['MemberSecurity']):
            next_ (Union[None, str]):
    """

    org_id: str
    items: list["MemberSecurity"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.member_security import MemberSecurity

        org_id = self.org_id

        items = []
        for items_item_data in self.items:
            items_item = items_item_data.to_dict()
            items.append(items_item)

        next_: Union[None, str]
        next_ = self.next_

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "orgId": org_id,
                "items": items,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.member_security import MemberSecurity

        d = dict(src_dict)
        org_id = d.pop("orgId")

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = MemberSecurity.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        member_security_list = cls(
            org_id=org_id,
            items=items,
            next_=next_,
        )

        member_security_list.additional_properties = d
        return member_security_list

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
