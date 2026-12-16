from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.managed_packages_managed_packages import (
        ManagedPackagesManagedPackages,
    )


T = TypeVar("T", bound="ManagedPackages")


@_attrs_define
class ManagedPackages:
    """What `POST /ops/managed-packages` answers: the packages the operator manages, by name, with the signer (`did:key`)
    it manages each as.

        Attributes:
            managed_packages (ManagedPackagesManagedPackages):
    """

    managed_packages: "ManagedPackagesManagedPackages"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.managed_packages_managed_packages import (
            ManagedPackagesManagedPackages,
        )

        managed_packages = self.managed_packages.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "managedPackages": managed_packages,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.managed_packages_managed_packages import (
            ManagedPackagesManagedPackages,
        )

        d = dict(src_dict)
        managed_packages = ManagedPackagesManagedPackages.from_dict(
            d.pop("managedPackages")
        )

        managed_packages = cls(
            managed_packages=managed_packages,
        )

        managed_packages.additional_properties = d
        return managed_packages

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
