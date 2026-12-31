from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.account_page_create_body_mode import AccountPageCreateBodyMode
from typing import cast
from typing import Union

T = TypeVar("T", bound="AccountPageCreateBody")


@_attrs_define
class AccountPageCreateBody:
    """
    Attributes:
        package (str):
        return_to (str):
        holder_key (str):
        seal_key (str):
        mode (AccountPageCreateBodyMode):
        invite (Union[Unset, str]):
        name (Union[Unset, str]):
        deployment (Union[Unset, str]):
        opens (Union[Unset, list[str]]):
    """

    package: str
    return_to: str
    holder_key: str
    seal_key: str
    mode: AccountPageCreateBodyMode
    invite: Union[Unset, str] = UNSET
    name: Union[Unset, str] = UNSET
    deployment: Union[Unset, str] = UNSET
    opens: Union[Unset, list[str]] = UNSET

    def to_dict(self) -> dict[str, Any]:
        package = self.package

        return_to = self.return_to

        holder_key = self.holder_key

        seal_key = self.seal_key

        mode = self.mode.value

        invite = self.invite

        name = self.name

        deployment = self.deployment

        opens: Union[Unset, list[str]] = UNSET
        if not isinstance(self.opens, Unset):
            opens = self.opens

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "package": package,
                "returnTo": return_to,
                "holderKey": holder_key,
                "sealKey": seal_key,
                "mode": mode,
            }
        )
        if invite is not UNSET:
            field_dict["invite"] = invite
        if name is not UNSET:
            field_dict["name"] = name
        if deployment is not UNSET:
            field_dict["deployment"] = deployment
        if opens is not UNSET:
            field_dict["opens"] = opens

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        package = d.pop("package")

        return_to = d.pop("returnTo")

        holder_key = d.pop("holderKey")

        seal_key = d.pop("sealKey")

        mode = AccountPageCreateBodyMode(d.pop("mode"))

        invite = d.pop("invite", UNSET)

        name = d.pop("name", UNSET)

        deployment = d.pop("deployment", UNSET)

        opens = cast(list[str], d.pop("opens", UNSET))

        account_page_create_body = cls(
            package=package,
            return_to=return_to,
            holder_key=holder_key,
            seal_key=seal_key,
            mode=mode,
            invite=invite,
            name=name,
            deployment=deployment,
            opens=opens,
        )

        return account_page_create_body
