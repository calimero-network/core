from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast, Union
from typing import Union

T = TypeVar("T", bound="PublicFilesFilesItem")


@_attrs_define
class PublicFilesFilesItem:
    """
    Attributes:
        id (str):
        size (int):
        requested_ms (int):
        content_type (Union[None, Unset, str]):
        uploader (Union[None, Unset, str]):
        approved_by (Union[None, Unset, str]):
        approved_ms (Union[None, Unset, int]):
    """

    id: str
    size: int
    requested_ms: int
    content_type: Union[None, Unset, str] = UNSET
    uploader: Union[None, Unset, str] = UNSET
    approved_by: Union[None, Unset, str] = UNSET
    approved_ms: Union[None, Unset, int] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        id = self.id

        size = self.size

        requested_ms = self.requested_ms

        content_type: Union[None, Unset, str]
        if isinstance(self.content_type, Unset):
            content_type = UNSET
        else:
            content_type = self.content_type

        uploader: Union[None, Unset, str]
        if isinstance(self.uploader, Unset):
            uploader = UNSET
        else:
            uploader = self.uploader

        approved_by: Union[None, Unset, str]
        if isinstance(self.approved_by, Unset):
            approved_by = UNSET
        else:
            approved_by = self.approved_by

        approved_ms: Union[None, Unset, int]
        if isinstance(self.approved_ms, Unset):
            approved_ms = UNSET
        else:
            approved_ms = self.approved_ms

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "id": id,
                "size": size,
                "requestedMs": requested_ms,
            }
        )
        if content_type is not UNSET:
            field_dict["contentType"] = content_type
        if uploader is not UNSET:
            field_dict["uploader"] = uploader
        if approved_by is not UNSET:
            field_dict["approvedBy"] = approved_by
        if approved_ms is not UNSET:
            field_dict["approvedMs"] = approved_ms

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        id = d.pop("id")

        size = d.pop("size")

        requested_ms = d.pop("requestedMs")

        def _parse_content_type(data: object) -> Union[None, Unset, str]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, str], data)

        content_type = _parse_content_type(d.pop("contentType", UNSET))

        def _parse_uploader(data: object) -> Union[None, Unset, str]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, str], data)

        uploader = _parse_uploader(d.pop("uploader", UNSET))

        def _parse_approved_by(data: object) -> Union[None, Unset, str]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, str], data)

        approved_by = _parse_approved_by(d.pop("approvedBy", UNSET))

        def _parse_approved_ms(data: object) -> Union[None, Unset, int]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, int], data)

        approved_ms = _parse_approved_ms(d.pop("approvedMs", UNSET))

        public_files_files_item = cls(
            id=id,
            size=size,
            requested_ms=requested_ms,
            content_type=content_type,
            uploader=uploader,
            approved_by=approved_by,
            approved_ms=approved_ms,
        )

        public_files_files_item.additional_properties = d
        return public_files_files_item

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
