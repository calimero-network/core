from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import Union

T = TypeVar("T", bound="PackageHandover")


@_attrs_define
class PackageHandover:
    """Who signs a package now and the generation the next handover signs.

    Attributes:
        package (str):
        cluster (str):
        signer_id (str):
        generation (int):
        org (Union[Unset, str]):
    """

    package: str
    cluster: str
    signer_id: str
    generation: int
    org: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        package = self.package

        cluster = self.cluster

        signer_id = self.signer_id

        generation = self.generation

        org = self.org

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "package": package,
                "cluster": cluster,
                "signerId": signer_id,
                "generation": generation,
            }
        )
        if org is not UNSET:
            field_dict["org"] = org

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        package = d.pop("package")

        cluster = d.pop("cluster")

        signer_id = d.pop("signerId")

        generation = d.pop("generation")

        org = d.pop("org", UNSET)

        package_handover = cls(
            package=package,
            cluster=cluster,
            signer_id=signer_id,
            generation=generation,
            org=org,
        )

        package_handover.additional_properties = d
        return package_handover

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
