from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

T = TypeVar("T", bound="EmbedSites")


@_attrs_define
class EmbedSites:
    """`GET` and `PUT /apps/{app}/embed-sites`: the websites the instance's managers named that may frame its marked pages,
    and whether its organization allows embedding.

        Attributes:
            sites (list[str]):
            allow_embedding (bool):
    """

    sites: list[str]
    allow_embedding: bool
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        sites = self.sites

        allow_embedding = self.allow_embedding

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "sites": sites,
                "allowEmbedding": allow_embedding,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        sites = cast(list[str], d.pop("sites"))

        allow_embedding = d.pop("allowEmbedding")

        embed_sites = cls(
            sites=sites,
            allow_embedding=allow_embedding,
        )

        embed_sites.additional_properties = d
        return embed_sites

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
