from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.build_refused_nearest import BuildRefusedNearest


T = TypeVar("T", bound="BuildRefused")


@_attrs_define
class BuildRefused:
    """`details` of a refused `POST /ops/apps/{app}/build`: the `nearest` Unix minutes before and after that can be had
    (`null`: none found), the `foundings` whose files are at hand (`FOUNDING_NOT_CLEAR`), or the app that is being built
    (`BUILD_IN_PROGRESS`).

        Attributes:
            nearest (Union[Unset, BuildRefusedNearest]):
            foundings (Union[Unset, list[str]]):
            building (Union[Unset, str]):
    """

    nearest: Union[Unset, "BuildRefusedNearest"] = UNSET
    foundings: Union[Unset, list[str]] = UNSET
    building: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.build_refused_nearest import BuildRefusedNearest

        nearest: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.nearest, Unset):
            nearest = self.nearest.to_dict()

        foundings: Union[Unset, list[str]] = UNSET
        if not isinstance(self.foundings, Unset):
            foundings = self.foundings

        building = self.building

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if nearest is not UNSET:
            field_dict["nearest"] = nearest
        if foundings is not UNSET:
            field_dict["foundings"] = foundings
        if building is not UNSET:
            field_dict["building"] = building

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.build_refused_nearest import BuildRefusedNearest

        d = dict(src_dict)
        _nearest = d.pop("nearest", UNSET)
        nearest: Union[Unset, BuildRefusedNearest]
        if isinstance(_nearest, Unset):
            nearest = UNSET
        else:
            nearest = BuildRefusedNearest.from_dict(_nearest)

        foundings = cast(list[str], d.pop("foundings", UNSET))

        building = d.pop("building", UNSET)

        build_refused = cls(
            nearest=nearest,
            foundings=foundings,
            building=building,
        )

        build_refused.additional_properties = d
        return build_refused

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
