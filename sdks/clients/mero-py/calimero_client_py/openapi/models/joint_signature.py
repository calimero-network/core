from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.joint_statement import JointStatement


T = TypeVar("T", bound="JointSignature")


@_attrs_define
class JointSignature:
    """The answer to a `409 JOINT_SIGNATURE_REQUIRED`: the statement it named and the registered key's signature of it,
    base64.

        Attributes:
            statement (JointStatement): A statement a signing key signs: the key signs `calimero.joint-key.v1`, a zero byte
                and the statement's 32-byte challenge, `SHA-256("calimero.confirm.v1" | subject | 0 | method | 0 | SHA-256(args)
                | nonce)`, `nonce` decoded from base64url. `args` is JSON text: the action and when its approvals expire.
            signature (str):
    """

    statement: "JointStatement"
    signature: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.joint_statement import JointStatement

        statement = self.statement.to_dict()

        signature = self.signature

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "statement": statement,
                "signature": signature,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.joint_statement import JointStatement

        d = dict(src_dict)
        statement = JointStatement.from_dict(d.pop("statement"))

        signature = d.pop("signature")

        joint_signature = cls(
            statement=statement,
            signature=signature,
        )

        joint_signature.additional_properties = d
        return joint_signature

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
