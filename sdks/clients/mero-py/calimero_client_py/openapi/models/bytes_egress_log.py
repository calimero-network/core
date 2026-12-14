from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.bytes_egress_log_totals import BytesEgressLogTotals
    from ..models.bytes_egress_log_items_item import BytesEgressLogItemsItem


T = TypeVar("T", bound="BytesEgressLog")


@_attrs_define
class BytesEgressLog:
    """`GET /apps/{app}/egress/bytes/log`: a page of the last 1,000 rows of streams to callers outside the instance
    (neither the owner, a member, nor a caller its grants admit), oldest first (`GET /apps/{app}/export/log` answers the
    same shape for the exports of the owner and members, each row one export, with `whole` set on a whole-app export's):
    `refs` (the first 16 distinct files, hex), `refCount`, `by` (`account:<id>`, `key:<id>`, `visitor:<key>` or
    `public`), `bytes`, `atMs` and `count` (the identical streams of that caller within a minute of the first that the
    row folds, `bytes` their sum); `totals` count every stream ever logged, which the trimming of the rows does not
    lower.

        Attributes:
            items (list['BytesEgressLogItemsItem']):
            next_ (Union[None, str]):
            totals (BytesEgressLogTotals):
    """

    items: list["BytesEgressLogItemsItem"]
    next_: Union[None, str]
    totals: "BytesEgressLogTotals"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.bytes_egress_log_totals import BytesEgressLogTotals
        from ..models.bytes_egress_log_items_item import BytesEgressLogItemsItem

        items = []
        for items_item_data in self.items:
            items_item = items_item_data.to_dict()
            items.append(items_item)

        next_: Union[None, str]
        next_ = self.next_

        totals = self.totals.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "items": items,
                "next": next_,
                "totals": totals,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.bytes_egress_log_totals import BytesEgressLogTotals
        from ..models.bytes_egress_log_items_item import BytesEgressLogItemsItem

        d = dict(src_dict)
        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = BytesEgressLogItemsItem.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        totals = BytesEgressLogTotals.from_dict(d.pop("totals"))

        bytes_egress_log = cls(
            items=items,
            next_=next_,
            totals=totals,
        )

        bytes_egress_log.additional_properties = d
        return bytes_egress_log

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
