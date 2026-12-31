from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.operator_proof import OperatorProof


T = TypeVar("T", bound="OpsDigestDifferenceBody")


@_attrs_define
class OpsDigestDifferenceBody:
    """
    Attributes:
        group (int):
        seen (str):
        index (Union[Unset, int]):
        right (Union[Unset, str]):
        operator_proof (Union[Unset, OperatorProof]): The operator key's Ed25519 signature (hex) over the statement a
            `428 OPERATOR_SIGNATURE_REQUIRED` named, with that statement's nonce, or better one of the signer's own in the
            same form, whose expiry its own clock names.
    """

    group: int
    seen: str
    index: Union[Unset, int] = UNSET
    right: Union[Unset, str] = UNSET
    operator_proof: Union[Unset, "OperatorProof"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_proof import OperatorProof

        group = self.group

        seen = self.seen

        index = self.index

        right = self.right

        operator_proof: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.operator_proof, Unset):
            operator_proof = self.operator_proof.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "group": group,
                "seen": seen,
            }
        )
        if index is not UNSET:
            field_dict["index"] = index
        if right is not UNSET:
            field_dict["right"] = right
        if operator_proof is not UNSET:
            field_dict["operatorProof"] = operator_proof

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_proof import OperatorProof

        d = dict(src_dict)
        group = d.pop("group")

        seen = d.pop("seen")

        index = d.pop("index", UNSET)

        right = d.pop("right", UNSET)

        _operator_proof = d.pop("operatorProof", UNSET)
        operator_proof: Union[Unset, OperatorProof]
        if isinstance(_operator_proof, Unset):
            operator_proof = UNSET
        else:
            operator_proof = OperatorProof.from_dict(_operator_proof)

        ops_digest_difference_body = cls(
            group=group,
            seen=seen,
            index=index,
            right=right,
            operator_proof=operator_proof,
        )

        ops_digest_difference_body.additional_properties = d
        return ops_digest_difference_body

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
