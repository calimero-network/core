from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.operator_secret_usage_total import OperatorSecretUsageTotal
    from ..models.secret_limits import SecretLimits
    from ..models.operator_secret_usage_items_item import OperatorSecretUsageItemsItem


T = TypeVar("T", bound="OperatorSecretUsage")


@_attrs_define
class OperatorSecretUsage:
    """`GET /ops/secrets/{name}/usage`: the UTC month (`yyyymm`), the secret's limits, what every run that carried it spent
    that month (`total`) and a page of what each grantee spent (under `perOrg`, each organization it reached too), as
    the system log holds them.

        Attributes:
            month (int):
            limits (SecretLimits): The operator's monthly ceiling on one of its secrets, per grantee (each instance and each
                organization it grants) in `total` over every grantee and instance it reached, whatever grant reached it, and in
                `perOrg` for each organization whose instances it reached, whatever grant reached them, reset when the UTC month
                turns: `requests`, the requests the node sent carrying it; `units`, by pattern (a unit's name, or a prefix
                ending in `*`; at most 16), what the runs that carried it reported with `env::usage`. Unit limits need a request
                limit beside them, per grantee, in `total` and in `perOrg`: units are the app's word, requests the node's count.
                Reached, a request that would carry the secret is refused `SecretLimitReached` and the secret is not attached.
            total (OperatorSecretUsageTotal):
            items (list['OperatorSecretUsageItemsItem']):
            next_ (Union[None, str]):
    """

    month: int
    limits: "SecretLimits"
    total: "OperatorSecretUsageTotal"
    items: list["OperatorSecretUsageItemsItem"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_secret_usage_total import OperatorSecretUsageTotal
        from ..models.secret_limits import SecretLimits
        from ..models.operator_secret_usage_items_item import (
            OperatorSecretUsageItemsItem,
        )

        month = self.month

        limits = self.limits.to_dict()

        total = self.total.to_dict()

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
                "month": month,
                "limits": limits,
                "total": total,
                "items": items,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_secret_usage_total import OperatorSecretUsageTotal
        from ..models.secret_limits import SecretLimits
        from ..models.operator_secret_usage_items_item import (
            OperatorSecretUsageItemsItem,
        )

        d = dict(src_dict)
        month = d.pop("month")

        limits = SecretLimits.from_dict(d.pop("limits"))

        total = OperatorSecretUsageTotal.from_dict(d.pop("total"))

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = OperatorSecretUsageItemsItem.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        operator_secret_usage = cls(
            month=month,
            limits=limits,
            total=total,
            items=items,
            next_=next_,
        )

        operator_secret_usage.additional_properties = d
        return operator_secret_usage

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
