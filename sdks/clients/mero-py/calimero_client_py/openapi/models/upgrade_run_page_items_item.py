from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.upgrade_run_page_items_item_status import UpgradeRunPageItemsItemStatus
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.upgrade_run_page_items_item_target import (
        UpgradeRunPageItemsItemTarget,
    )


T = TypeVar("T", bound="UpgradeRunPageItemsItem")


@_attrs_define
class UpgradeRunPageItemsItem:
    """
    Attributes:
        app (str):
        status (UpgradeRunPageItemsItemStatus):
        error (Union[Unset, Any]): Free-form JSON: its shape is not this API's (see the description around it for whose
            it is).
        target (Union[Unset, UpgradeRunPageItemsItemTarget]):
    """

    app: str
    status: UpgradeRunPageItemsItemStatus
    error: Union[Unset, Any] = UNSET
    target: Union[Unset, "UpgradeRunPageItemsItemTarget"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.upgrade_run_page_items_item_target import (
            UpgradeRunPageItemsItemTarget,
        )

        app = self.app

        status = self.status.value

        error = self.error

        target: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.target, Unset):
            target = self.target.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "status": status,
            }
        )
        if error is not UNSET:
            field_dict["error"] = error
        if target is not UNSET:
            field_dict["target"] = target

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.upgrade_run_page_items_item_target import (
            UpgradeRunPageItemsItemTarget,
        )

        d = dict(src_dict)
        app = d.pop("app")

        status = UpgradeRunPageItemsItemStatus(d.pop("status"))

        error = d.pop("error", UNSET)

        _target = d.pop("target", UNSET)
        target: Union[Unset, UpgradeRunPageItemsItemTarget]
        if isinstance(_target, Unset):
            target = UNSET
        else:
            target = UpgradeRunPageItemsItemTarget.from_dict(_target)

        upgrade_run_page_items_item = cls(
            app=app,
            status=status,
            error=error,
            target=target,
        )

        upgrade_run_page_items_item.additional_properties = d
        return upgrade_run_page_items_item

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
