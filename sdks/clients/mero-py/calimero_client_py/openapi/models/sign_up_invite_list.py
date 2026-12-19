from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.sign_up_invite_list_run_by import SignUpInviteListRunBy
from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.sign_up_state import SignUpState
    from ..models.sign_up_invite import SignUpInvite


T = TypeVar("T", bound="SignUpInviteList")


@_attrs_define
class SignUpInviteList:
    """The cluster's sign-up policy and live invites (keys and terms, never a token), and who runs sign-up (`owner` or
    `operator`).

        Attributes:
            sign_up (SignUpState): The sign-up policy and what it implies: whether organization invites and cluster sign-up
                invites admit a new account, and whether one is required. `deploymentRequired` (`deployments` only, left out
                otherwise): a sign-up names a deployment whose sign-up setting admits it (`register/begin { deployment }`), or
                carries an invite.
            run_by (SignUpInviteListRunBy):
            items (list['SignUpInvite']):
            next_ (Union[None, str]):
    """

    sign_up: "SignUpState"
    run_by: SignUpInviteListRunBy
    items: list["SignUpInvite"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.sign_up_state import SignUpState
        from ..models.sign_up_invite import SignUpInvite

        sign_up = self.sign_up.to_dict()

        run_by = self.run_by.value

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
                "signUp": sign_up,
                "runBy": run_by,
                "items": items,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.sign_up_state import SignUpState
        from ..models.sign_up_invite import SignUpInvite

        d = dict(src_dict)
        sign_up = SignUpState.from_dict(d.pop("signUp"))

        run_by = SignUpInviteListRunBy(d.pop("runBy"))

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = SignUpInvite.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        sign_up_invite_list = cls(
            sign_up=sign_up,
            run_by=run_by,
            items=items,
            next_=next_,
        )

        sign_up_invite_list.additional_properties = d
        return sign_up_invite_list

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
