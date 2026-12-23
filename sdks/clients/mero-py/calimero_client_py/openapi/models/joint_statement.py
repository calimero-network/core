from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="JointStatement")


@_attrs_define
class JointStatement:
    """A statement a signing key signs: the key signs `calimero.joint-key.v1`, a zero byte and the statement's 32-byte
    challenge, `SHA-256("calimero.confirm.v1" | subject | 0 | method | 0 | SHA-256(args) | nonce)`, `nonce` decoded from
    base64url. `args` is JSON text: the action and when its approvals expire.

        Attributes:
            subject (str):
            method (str):
            args (str):
            nonce (str):
    """

    subject: str
    method: str
    args: str
    nonce: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        subject = self.subject

        method = self.method

        args = self.args

        nonce = self.nonce

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "subject": subject,
                "method": method,
                "args": args,
                "nonce": nonce,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        subject = d.pop("subject")

        method = d.pop("method")

        args = d.pop("args")

        nonce = d.pop("nonce")

        joint_statement = cls(
            subject=subject,
            method=method,
            args=args,
            nonce=nonce,
        )

        joint_statement.additional_properties = d
        return joint_statement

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
