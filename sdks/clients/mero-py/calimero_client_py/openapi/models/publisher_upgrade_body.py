from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.confirm import Confirm


T = TypeVar("T", bound="PublisherUpgradeBody")


@_attrs_define
class PublisherUpgradeBody:
    """The request body of `POST /orgs/{org}/packages/{package}/upgrade`.

    Attributes:
        version (str):
        migrate (Union[Unset, str]):
        without_restore_point (Union[Unset, bool]):
        confirm (Union[Unset, Confirm]): A passkey assertion over the challenge a `412 CONFIRM_REQUIRED` named: the same
            request sent again with it approves exactly that request.
    """

    version: str
    migrate: Union[Unset, str] = UNSET
    without_restore_point: Union[Unset, bool] = UNSET
    confirm: Union[Unset, "Confirm"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.confirm import Confirm

        version = self.version

        migrate = self.migrate

        without_restore_point = self.without_restore_point

        confirm: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.confirm, Unset):
            confirm = self.confirm.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "version": version,
            }
        )
        if migrate is not UNSET:
            field_dict["migrate"] = migrate
        if without_restore_point is not UNSET:
            field_dict["withoutRestorePoint"] = without_restore_point
        if confirm is not UNSET:
            field_dict["confirm"] = confirm

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.confirm import Confirm

        d = dict(src_dict)
        version = d.pop("version")

        migrate = d.pop("migrate", UNSET)

        without_restore_point = d.pop("withoutRestorePoint", UNSET)

        _confirm = d.pop("confirm", UNSET)
        confirm: Union[Unset, Confirm]
        if isinstance(_confirm, Unset):
            confirm = UNSET
        else:
            confirm = Confirm.from_dict(_confirm)

        publisher_upgrade_body = cls(
            version=version,
            migrate=migrate,
            without_restore_point=without_restore_point,
            confirm=confirm,
        )

        publisher_upgrade_body.additional_properties = d
        return publisher_upgrade_body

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
