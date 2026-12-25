from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.account_page_open_app_body_holder_proof import (
        AccountPageOpenAppBodyHolderProof,
    )


T = TypeVar("T", bound="AccountPageOpenAppBody")


@_attrs_define
class AccountPageOpenAppBody:
    """
    Attributes:
        refresh_token (str):
        holder_proof (Union[Unset, AccountPageOpenAppBodyHolderProof]):
    """

    refresh_token: str
    holder_proof: Union[Unset, "AccountPageOpenAppBodyHolderProof"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.account_page_open_app_body_holder_proof import (
            AccountPageOpenAppBodyHolderProof,
        )

        refresh_token = self.refresh_token

        holder_proof: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.holder_proof, Unset):
            holder_proof = self.holder_proof.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "refreshToken": refresh_token,
            }
        )
        if holder_proof is not UNSET:
            field_dict["holderProof"] = holder_proof

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.account_page_open_app_body_holder_proof import (
            AccountPageOpenAppBodyHolderProof,
        )

        d = dict(src_dict)
        refresh_token = d.pop("refreshToken")

        _holder_proof = d.pop("holderProof", UNSET)
        holder_proof: Union[Unset, AccountPageOpenAppBodyHolderProof]
        if isinstance(_holder_proof, Unset):
            holder_proof = UNSET
        else:
            holder_proof = AccountPageOpenAppBodyHolderProof.from_dict(_holder_proof)

        account_page_open_app_body = cls(
            refresh_token=refresh_token,
            holder_proof=holder_proof,
        )

        return account_page_open_app_body
