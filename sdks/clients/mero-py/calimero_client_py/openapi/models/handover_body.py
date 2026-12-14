from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="HandoverBody")


@_attrs_define
class HandoverBody:
    """The request body of `POST /packages/{package}/handover`.

    Attributes:
        to (str):
        public_key (str):
        signature (str):
        to_public_key (str):
        to_signature (str):
    """

    to: str
    public_key: str
    signature: str
    to_public_key: str
    to_signature: str

    def to_dict(self) -> dict[str, Any]:
        to = self.to

        public_key = self.public_key

        signature = self.signature

        to_public_key = self.to_public_key

        to_signature = self.to_signature

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "to": to,
                "publicKey": public_key,
                "signature": signature,
                "toPublicKey": to_public_key,
                "toSignature": to_signature,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        to = d.pop("to")

        public_key = d.pop("publicKey")

        signature = d.pop("signature")

        to_public_key = d.pop("toPublicKey")

        to_signature = d.pop("toSignature")

        handover_body = cls(
            to=to,
            public_key=public_key,
            signature=signature,
            to_public_key=to_public_key,
            to_signature=to_signature,
        )

        return handover_body
