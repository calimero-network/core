from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.package_ref import PackageRef


T = TypeVar("T", bound="UpgradeAfterUndo")


@_attrs_define
class UpgradeAfterUndo:
    """
    Attributes:
        at (int):
        release (Union[Unset, PackageRef]): One service of one package release: `service` is absent for a single-service
            bundle, `compute` (absent: false) marks the service's compute component.
    """

    at: int
    release: Union[Unset, "PackageRef"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.package_ref import PackageRef

        at = self.at

        release: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.release, Unset):
            release = self.release.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "at": at,
            }
        )
        if release is not UNSET:
            field_dict["release"] = release

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.package_ref import PackageRef

        d = dict(src_dict)
        at = d.pop("at")

        _release = d.pop("release", UNSET)
        release: Union[Unset, PackageRef]
        if isinstance(_release, Unset):
            release = UNSET
        else:
            release = PackageRef.from_dict(_release)

        upgrade_after_undo = cls(
            at=at,
            release=release,
        )

        upgrade_after_undo.additional_properties = d
        return upgrade_after_undo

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
