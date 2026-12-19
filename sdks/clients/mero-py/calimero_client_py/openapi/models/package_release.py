from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.package_release_components import PackageReleaseComponents
from ..models.package_release_source import PackageReleaseSource
from ..models.package_release_visibility import PackageReleaseVisibility
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.package_release_services import PackageReleaseServices
    from ..models.package_release_orgs_item import PackageReleaseOrgsItem


T = TypeVar("T", bound="PackageRelease")


@_attrs_define
class PackageRelease:
    """One release of a package the caller sees.

    Attributes:
        version (str):
        mpk (str):
        size (int):
        source (PackageReleaseSource):
        services (PackageReleaseServices):
        components (PackageReleaseComponents):
        metadata (Any): Free-form JSON: its shape is not this API's (see the description around it for whose it is).
        outbound (list[str]):
        installed_by (str):
        installed_at (int):
        orgs (list['PackageReleaseOrgsItem']):
        visibility (Union[Unset, PackageReleaseVisibility]):
    """

    version: str
    mpk: str
    size: int
    source: PackageReleaseSource
    services: "PackageReleaseServices"
    components: PackageReleaseComponents
    metadata: Any
    outbound: list[str]
    installed_by: str
    installed_at: int
    orgs: list["PackageReleaseOrgsItem"]
    visibility: Union[Unset, PackageReleaseVisibility] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.package_release_services import PackageReleaseServices
        from ..models.package_release_orgs_item import PackageReleaseOrgsItem

        version = self.version

        mpk = self.mpk

        size = self.size

        source = self.source.value

        services = self.services.to_dict()

        components = self.components.value

        metadata = self.metadata

        outbound = self.outbound

        installed_by = self.installed_by

        installed_at = self.installed_at

        orgs = []
        for orgs_item_data in self.orgs:
            orgs_item = orgs_item_data.to_dict()
            orgs.append(orgs_item)

        visibility: Union[Unset, str] = UNSET
        if not isinstance(self.visibility, Unset):
            visibility = self.visibility.value

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "version": version,
                "mpk": mpk,
                "size": size,
                "source": source,
                "services": services,
                "components": components,
                "metadata": metadata,
                "outbound": outbound,
                "installedBy": installed_by,
                "installedAt": installed_at,
                "orgs": orgs,
            }
        )
        if visibility is not UNSET:
            field_dict["visibility"] = visibility

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.package_release_services import PackageReleaseServices
        from ..models.package_release_orgs_item import PackageReleaseOrgsItem

        d = dict(src_dict)
        version = d.pop("version")

        mpk = d.pop("mpk")

        size = d.pop("size")

        source = PackageReleaseSource(d.pop("source"))

        services = PackageReleaseServices.from_dict(d.pop("services"))

        components = PackageReleaseComponents(d.pop("components"))

        metadata = d.pop("metadata")

        outbound = cast(list[str], d.pop("outbound"))

        installed_by = d.pop("installedBy")

        installed_at = d.pop("installedAt")

        orgs = []
        _orgs = d.pop("orgs")
        for orgs_item_data in _orgs:
            orgs_item = PackageReleaseOrgsItem.from_dict(orgs_item_data)

            orgs.append(orgs_item)

        _visibility = d.pop("visibility", UNSET)
        visibility: Union[Unset, PackageReleaseVisibility]
        if isinstance(_visibility, Unset):
            visibility = UNSET
        else:
            visibility = PackageReleaseVisibility(_visibility)

        package_release = cls(
            version=version,
            mpk=mpk,
            size=size,
            source=source,
            services=services,
            components=components,
            metadata=metadata,
            outbound=outbound,
            installed_by=installed_by,
            installed_at=installed_at,
            orgs=orgs,
            visibility=visibility,
        )

        package_release.additional_properties = d
        return package_release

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
