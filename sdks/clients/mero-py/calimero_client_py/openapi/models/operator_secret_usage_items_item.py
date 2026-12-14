from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.operator_secret_usage_items_item_units import (
        OperatorSecretUsageItemsItemUnits,
    )


T = TypeVar("T", bound="OperatorSecretUsageItemsItem")


@_attrs_define
class OperatorSecretUsageItemsItem:
    """
    Attributes:
        grantee (str):
        requests (int):
        units (OperatorSecretUsageItemsItemUnits):
    """

    grantee: str
    requests: int
    units: "OperatorSecretUsageItemsItemUnits"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_secret_usage_items_item_units import (
            OperatorSecretUsageItemsItemUnits,
        )

        grantee = self.grantee

        requests = self.requests

        units = self.units.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "grantee": grantee,
                "requests": requests,
                "units": units,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_secret_usage_items_item_units import (
            OperatorSecretUsageItemsItemUnits,
        )

        d = dict(src_dict)
        grantee = d.pop("grantee")

        requests = d.pop("requests")

        units = OperatorSecretUsageItemsItemUnits.from_dict(d.pop("units"))

        operator_secret_usage_items_item = cls(
            grantee=grantee,
            requests=requests,
            units=units,
        )

        operator_secret_usage_items_item.additional_properties = d
        return operator_secret_usage_items_item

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
