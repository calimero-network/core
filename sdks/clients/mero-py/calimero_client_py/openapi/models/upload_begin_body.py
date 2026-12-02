from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import Union

T = TypeVar("T", bound="UploadBeginBody")


@_attrs_define
class UploadBeginBody:
    """
    Attributes:
        size (int):
        content_type (Union[Unset, str]):
    """

    size: int
    content_type: Union[Unset, str] = UNSET

    def to_dict(self) -> dict[str, Any]:
        size = self.size

        content_type = self.content_type

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "size": size,
            }
        )
        if content_type is not UNSET:
            field_dict["contentType"] = content_type

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        size = d.pop("size")

        content_type = d.pop("contentType", UNSET)

        upload_begin_body = cls(
            size=size,
            content_type=content_type,
        )

        return upload_begin_body
