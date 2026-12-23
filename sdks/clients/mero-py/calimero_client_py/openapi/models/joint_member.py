from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="JointMember")


@_attrs_define
class JointMember:
    """A member of a joint account, and whether they accepted it. `key`: the signing key they approve with (base64url of
    its DER); absent when it is a passkey.

        Attributes:
            account_id (str):
            name (str):
            accepted (bool):
            key (Union[Unset, str]):
    """

    account_id: str
    name: str
    accepted: bool
    key: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        account_id = self.account_id

        name = self.name

        accepted = self.accepted

        key = self.key

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "accountId": account_id,
                "name": name,
                "accepted": accepted,
            }
        )
        if key is not UNSET:
            field_dict["key"] = key

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        account_id = d.pop("accountId")

        name = d.pop("name")

        accepted = d.pop("accepted")

        key = d.pop("key", UNSET)

        joint_member = cls(
            account_id=account_id,
            name=name,
            accepted=accepted,
            key=key,
        )

        joint_member.additional_properties = d
        return joint_member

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
