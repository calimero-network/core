from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.package_release import PackageRelease


T = TypeVar("T", bound="PackageSummary")


@_attrs_define
class PackageSummary:
    """A package in the list: the newest release the caller sees (`latestRelease`, which is `latest`) and how many releases
    they see (`versionCount`); `GET /packages/{package}` pages them.

        Attributes:
            package (str):
            signer_id (str):
            owner (str):
            latest (str):
            latest_release (PackageRelease): One release of a package the caller sees.
            version_count (int):
    """

    package: str
    signer_id: str
    owner: str
    latest: str
    latest_release: "PackageRelease"
    version_count: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.package_release import PackageRelease

        package = self.package

        signer_id = self.signer_id

        owner = self.owner

        latest = self.latest

        latest_release = self.latest_release.to_dict()

        version_count = self.version_count

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "package": package,
                "signerId": signer_id,
                "owner": owner,
                "latest": latest,
                "latestRelease": latest_release,
                "versionCount": version_count,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.package_release import PackageRelease

        d = dict(src_dict)
        package = d.pop("package")

        signer_id = d.pop("signerId")

        owner = d.pop("owner")

        latest = d.pop("latest")

        latest_release = PackageRelease.from_dict(d.pop("latestRelease"))

        version_count = d.pop("versionCount")

        package_summary = cls(
            package=package,
            signer_id=signer_id,
            owner=owner,
            latest=latest,
            latest_release=latest_release,
            version_count=version_count,
        )

        package_summary.additional_properties = d
        return package_summary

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
