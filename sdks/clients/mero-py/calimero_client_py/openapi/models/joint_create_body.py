from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.confirm import Confirm
    from ..models.new_joint_key import NewJointKey


T = TypeVar("T", bound="JointCreateBody")


@_attrs_define
class JointCreateBody:
    """
    Attributes:
        name (str):
        members (list[str]):
        threshold (Union[Unset, int]):
        key (Union[Unset, NewJointKey]): A signing key a joint account's member approves with, in place of their
            passkey, fixed once registered: `publicKey` is a P-256 or Ed25519 public key (PEM, or base64 of its DER),
            `proof` its signature (base64) of `calimero.joint-key-proof.v1`, a zero byte and the member's account id. A
            P-256 signature is ASN.1 DER over SHA-256, as a KMS and openssl make it.
        confirm (Union[Unset, Confirm]): A passkey assertion over the challenge a `412 CONFIRM_REQUIRED` named: the same
            request sent again with it approves exactly that request.
    """

    name: str
    members: list[str]
    threshold: Union[Unset, int] = UNSET
    key: Union[Unset, "NewJointKey"] = UNSET
    confirm: Union[Unset, "Confirm"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.confirm import Confirm
        from ..models.new_joint_key import NewJointKey

        name = self.name

        members = self.members

        threshold = self.threshold

        key: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.key, Unset):
            key = self.key.to_dict()

        confirm: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.confirm, Unset):
            confirm = self.confirm.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "name": name,
                "members": members,
            }
        )
        if threshold is not UNSET:
            field_dict["threshold"] = threshold
        if key is not UNSET:
            field_dict["key"] = key
        if confirm is not UNSET:
            field_dict["confirm"] = confirm

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.confirm import Confirm
        from ..models.new_joint_key import NewJointKey

        d = dict(src_dict)
        name = d.pop("name")

        members = cast(list[str], d.pop("members"))

        threshold = d.pop("threshold", UNSET)

        _key = d.pop("key", UNSET)
        key: Union[Unset, NewJointKey]
        if isinstance(_key, Unset):
            key = UNSET
        else:
            key = NewJointKey.from_dict(_key)

        _confirm = d.pop("confirm", UNSET)
        confirm: Union[Unset, Confirm]
        if isinstance(_confirm, Unset):
            confirm = UNSET
        else:
            confirm = Confirm.from_dict(_confirm)

        joint_create_body = cls(
            name=name,
            members=members,
            threshold=threshold,
            key=key,
            confirm=confirm,
        )

        return joint_create_body
