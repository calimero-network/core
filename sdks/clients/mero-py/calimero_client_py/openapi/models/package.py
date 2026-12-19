from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.package_release import PackageRelease


T = TypeVar("T", bound="Package")


@_attrs_define
class Package:
    """A package and a page of the releases of it the caller may see, oldest first by version; `latest` is the newest of
    all of those, `next` the `cursor` of the next page (`null` on the last). A release's `visibility`: `public`
    (everyone here uses it; a release the operator installed, the cluster's catalog, is always), `private` (members of
    the organizations it was installed for; none: the accounts that installed it), absent for one recorded before the
    node kept it. `orgs`: of a private release's organizations, only those the caller is a member of.

        Attributes:
            package (str):
            signer_id (str):
            owner (str):
            latest (str):
            items (list['PackageRelease']):
            next_ (Union[None, str]):
    """

    package: str
    signer_id: str
    owner: str
    latest: str
    items: list["PackageRelease"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.package_release import PackageRelease

        package = self.package

        signer_id = self.signer_id

        owner = self.owner

        latest = self.latest

        items = []
        for items_item_data in self.items:
            items_item = items_item_data.to_dict()
            items.append(items_item)

        next_: Union[None, str]
        next_ = self.next_

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "package": package,
                "signerId": signer_id,
                "owner": owner,
                "latest": latest,
                "items": items,
                "next": next_,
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

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = PackageRelease.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        package = cls(
            package=package,
            signer_id=signer_id,
            owner=owner,
            latest=latest,
            items=items,
            next_=next_,
        )

        package.additional_properties = d
        return package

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
