from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.release_recipe import ReleaseRecipe


T = TypeVar("T", bound="ReleaseRecipes")


@_attrs_define
class ReleaseRecipes:
    """`GET /packages/{package}/{version}/recipes`: the release's recipes by name."""

    additional_properties: dict[str, "ReleaseRecipe"] = _attrs_field(
        init=False, factory=dict
    )

    def to_dict(self) -> dict[str, Any]:
        from ..models.release_recipe import ReleaseRecipe

        field_dict: dict[str, Any] = {}
        for prop_name, prop in self.additional_properties.items():
            field_dict[prop_name] = prop.to_dict()

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.release_recipe import ReleaseRecipe

        d = dict(src_dict)
        release_recipes = cls()

        additional_properties = {}
        for prop_name, prop_dict in d.items():
            additional_property = ReleaseRecipe.from_dict(prop_dict)

            additional_properties[prop_name] = additional_property

        release_recipes.additional_properties = additional_properties
        return release_recipes

    @property
    def additional_keys(self) -> list[str]:
        return list(self.additional_properties.keys())

    def __getitem__(self, key: str) -> "ReleaseRecipe":
        return self.additional_properties[key]

    def __setitem__(self, key: str, value: "ReleaseRecipe") -> None:
        self.additional_properties[key] = value

    def __delitem__(self, key: str) -> None:
        del self.additional_properties[key]

    def __contains__(self, key: str) -> bool:
        return key in self.additional_properties
