from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.login_begin_body_then_item_approve_outbound import (
        LoginBeginBodyThenItemApproveOutbound,
    )


T = TypeVar("T", bound="LoginBeginBodyThenItem")


@_attrs_define
class LoginBeginBodyThenItem:
    """
    Attributes:
        approve_outbound (LoginBeginBodyThenItemApproveOutbound):
    """

    approve_outbound: "LoginBeginBodyThenItemApproveOutbound"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.login_begin_body_then_item_approve_outbound import (
            LoginBeginBodyThenItemApproveOutbound,
        )

        approve_outbound = self.approve_outbound.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "approveOutbound": approve_outbound,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.login_begin_body_then_item_approve_outbound import (
            LoginBeginBodyThenItemApproveOutbound,
        )

        d = dict(src_dict)
        approve_outbound = LoginBeginBodyThenItemApproveOutbound.from_dict(
            d.pop("approveOutbound")
        )

        login_begin_body_then_item = cls(
            approve_outbound=approve_outbound,
        )

        login_begin_body_then_item.additional_properties = d
        return login_begin_body_then_item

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
