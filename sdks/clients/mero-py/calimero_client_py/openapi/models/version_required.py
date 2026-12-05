from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.version_required_reason import VersionRequiredReason

T = TypeVar("T", bound="VersionRequired")


@_attrs_define
class VersionRequired:
    """`details` of a `400 VERSION_REQUIRED` for a package named with no version and no release of it the caller may use
    (other `VERSION_REQUIRED` answers carry none): `notVisible`, one is installed that a session the package's frontend
    opened may use (a release recorded before releases were public or private), so open it from there or install it
    yourself; `notInstalled`, none is, or only a private release the caller may not see, which answers the same so
    nothing of it shows.

        Attributes:
            reason (VersionRequiredReason):
    """

    reason: VersionRequiredReason
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        reason = self.reason.value

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "reason": reason,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        reason = VersionRequiredReason(d.pop("reason"))

        version_required = cls(
            reason=reason,
        )

        version_required.additional_properties = d
        return version_required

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
