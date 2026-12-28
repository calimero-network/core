from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="RegisterBeginBody")


@_attrs_define
class RegisterBeginBody:
    """
    Attributes:
        name (Union[Unset, str]):
        origin (Union[Unset, str]):
        invite (Union[Unset, str]):
        deployment (Union[Unset, str]):
    """

    name: Union[Unset, str] = UNSET
    origin: Union[Unset, str] = UNSET
    invite: Union[Unset, str] = UNSET
    deployment: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        name = self.name

        origin = self.origin

        invite = self.invite

        deployment = self.deployment

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if name is not UNSET:
            field_dict["name"] = name
        if origin is not UNSET:
            field_dict["origin"] = origin
        if invite is not UNSET:
            field_dict["invite"] = invite
        if deployment is not UNSET:
            field_dict["deployment"] = deployment

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        name = d.pop("name", UNSET)

        origin = d.pop("origin", UNSET)

        invite = d.pop("invite", UNSET)

        deployment = d.pop("deployment", UNSET)

        register_begin_body = cls(
            name=name,
            origin=origin,
            invite=invite,
            deployment=deployment,
        )

        register_begin_body.additional_properties = d
        return register_begin_body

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
