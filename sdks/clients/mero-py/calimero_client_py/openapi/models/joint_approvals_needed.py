from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

T = TypeVar("T", bound="JointApprovalsNeeded")


@_attrs_define
class JointApprovalsNeeded:
    """`details` of a `409 JOINT_APPROVALS_NEEDED`: who approved the action, how many more members must, and until when
    (Unix seconds).

        Attributes:
            approved_by (list[str]):
            needed (int):
            expires_at (int):
    """

    approved_by: list[str]
    needed: int
    expires_at: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        approved_by = self.approved_by

        needed = self.needed

        expires_at = self.expires_at

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "approvedBy": approved_by,
                "needed": needed,
                "expiresAt": expires_at,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        approved_by = cast(list[str], d.pop("approvedBy"))

        needed = d.pop("needed")

        expires_at = d.pop("expiresAt")

        joint_approvals_needed = cls(
            approved_by=approved_by,
            needed=needed,
            expires_at=expires_at,
        )

        joint_approvals_needed.additional_properties = d
        return joint_approvals_needed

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
