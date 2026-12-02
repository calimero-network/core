from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import Union

T = TypeVar("T", bound="FileView")


@_attrs_define
class FileView:
    """A file of an app: its ids, size, SHA-256 (hex) and content type (absent for none).

    Attributes:
        blob_id (str):
        id (str):
        size (int):
        sha256 (str):
        content_type (Union[Unset, str]):
    """

    blob_id: str
    id: str
    size: int
    sha256: str
    content_type: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        blob_id = self.blob_id

        id = self.id

        size = self.size

        sha256 = self.sha256

        content_type = self.content_type

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "blobId": blob_id,
                "id": id,
                "size": size,
                "sha256": sha256,
            }
        )
        if content_type is not UNSET:
            field_dict["contentType"] = content_type

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        blob_id = d.pop("blobId")

        id = d.pop("id")

        size = d.pop("size")

        sha256 = d.pop("sha256")

        content_type = d.pop("contentType", UNSET)

        file_view = cls(
            blob_id=blob_id,
            id=id,
            size=size,
            sha256=sha256,
            content_type=content_type,
        )

        file_view.additional_properties = d
        return file_view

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
