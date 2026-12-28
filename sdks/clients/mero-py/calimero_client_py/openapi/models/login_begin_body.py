from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.login_begin_body_then_item import LoginBeginBodyThenItem


T = TypeVar("T", bound="LoginBeginBody")


@_attrs_define
class LoginBeginBody:
    """
    Attributes:
        origin (Union[Unset, str]):
        holder_key (Union[Unset, str]):
        opens (Union[Unset, list[str]]):
        then (Union[Unset, list['LoginBeginBodyThenItem']]):
    """

    origin: Union[Unset, str] = UNSET
    holder_key: Union[Unset, str] = UNSET
    opens: Union[Unset, list[str]] = UNSET
    then: Union[Unset, list["LoginBeginBodyThenItem"]] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.login_begin_body_then_item import LoginBeginBodyThenItem

        origin = self.origin

        holder_key = self.holder_key

        opens: Union[Unset, list[str]] = UNSET
        if not isinstance(self.opens, Unset):
            opens = self.opens

        then: Union[Unset, list[dict[str, Any]]] = UNSET
        if not isinstance(self.then, Unset):
            then = []
            for then_item_data in self.then:
                then_item = then_item_data.to_dict()
                then.append(then_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if origin is not UNSET:
            field_dict["origin"] = origin
        if holder_key is not UNSET:
            field_dict["holderKey"] = holder_key
        if opens is not UNSET:
            field_dict["opens"] = opens
        if then is not UNSET:
            field_dict["then"] = then

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.login_begin_body_then_item import LoginBeginBodyThenItem

        d = dict(src_dict)
        origin = d.pop("origin", UNSET)

        holder_key = d.pop("holderKey", UNSET)

        opens = cast(list[str], d.pop("opens", UNSET))

        then = []
        _then = d.pop("then", UNSET)
        for then_item_data in _then or []:
            then_item = LoginBeginBodyThenItem.from_dict(then_item_data)

            then.append(then_item)

        login_begin_body = cls(
            origin=origin,
            holder_key=holder_key,
            opens=opens,
            then=then,
        )

        login_begin_body.additional_properties = d
        return login_begin_body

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
