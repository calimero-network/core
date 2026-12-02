from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

T = TypeVar("T", bound="FileExport")


@_attrs_define
class FileExport:
    """What `POST /apps/{app}/files/{id}/export` answers: the file's size, SHA-256 and the hash of each of its segments
    (hex), in order, which the client checks each segment against. A file sealed before 1.0.0-rc.41 and converted since
    answers under the id it has now (`id`, which its segments hash to) and names the old id it was asked by (`aliasOf`).

        Attributes:
            app (str):
            id (str):
            size (int):
            sha256 (str):
            segments (list[str]):
            alias_of (Union[Unset, str]):
    """

    app: str
    id: str
    size: int
    sha256: str
    segments: list[str]
    alias_of: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        app = self.app

        id = self.id

        size = self.size

        sha256 = self.sha256

        segments = self.segments

        alias_of = self.alias_of

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "id": id,
                "size": size,
                "sha256": sha256,
                "segments": segments,
            }
        )
        if alias_of is not UNSET:
            field_dict["aliasOf"] = alias_of

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        app = d.pop("app")

        id = d.pop("id")

        size = d.pop("size")

        sha256 = d.pop("sha256")

        segments = cast(list[str], d.pop("segments"))

        alias_of = d.pop("aliasOf", UNSET)

        file_export = cls(
            app=app,
            id=id,
            size=size,
            sha256=sha256,
            segments=segments,
            alias_of=alias_of,
        )

        file_export.additional_properties = d
        return file_export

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
