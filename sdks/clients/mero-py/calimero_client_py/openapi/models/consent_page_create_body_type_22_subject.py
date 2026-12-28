from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="ConsentPageCreateBodyType22Subject")


@_attrs_define
class ConsentPageCreateBodyType22Subject:
    """
    Attributes:
        app (str):
        label (Union[Unset, str]):
        expires_at (Union[Unset, int]):
        rate_per_minute (Union[Unset, int]):
        max_body_bytes (Union[Unset, int]):
    """

    app: str
    label: Union[Unset, str] = UNSET
    expires_at: Union[Unset, int] = UNSET
    rate_per_minute: Union[Unset, int] = UNSET
    max_body_bytes: Union[Unset, int] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        app = self.app

        label = self.label

        expires_at = self.expires_at

        rate_per_minute = self.rate_per_minute

        max_body_bytes = self.max_body_bytes

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
            }
        )
        if label is not UNSET:
            field_dict["label"] = label
        if expires_at is not UNSET:
            field_dict["expiresAt"] = expires_at
        if rate_per_minute is not UNSET:
            field_dict["ratePerMinute"] = rate_per_minute
        if max_body_bytes is not UNSET:
            field_dict["maxBodyBytes"] = max_body_bytes

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        app = d.pop("app")

        label = d.pop("label", UNSET)

        expires_at = d.pop("expiresAt", UNSET)

        rate_per_minute = d.pop("ratePerMinute", UNSET)

        max_body_bytes = d.pop("maxBodyBytes", UNSET)

        consent_page_create_body_type_22_subject = cls(
            app=app,
            label=label,
            expires_at=expires_at,
            rate_per_minute=rate_per_minute,
            max_body_bytes=max_body_bytes,
        )

        consent_page_create_body_type_22_subject.additional_properties = d
        return consent_page_create_body_type_22_subject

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
