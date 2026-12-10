from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.bytes_egress_log_totals import BytesEgressLogTotals
    from ..models.bytes_egress_log_rows_item import BytesEgressLogRowsItem


T = TypeVar("T", bound="BytesEgressLog")


@_attrs_define
class BytesEgressLog:
    """`GET /apps/{app}/egress/bytes/log`: the last 1,000 rows of streams to callers outside the instance (neither the
    owner, a member, nor a caller its grants admit), oldest first (`GET /apps/{app}/export/log` answers the same shape
    for the exports of the owner and members, each row one export, with `whole` set on a whole-app export's): `refs`
    (the first 16 distinct files, hex), `refCount`, `by` (`account:<id>`, `key:<id>`, `visitor:<key>` or `public`),
    `bytes`, `atMs` and `count` (the identical streams of that caller within a minute of the first that the row folds,
    `bytes` their sum); `totals` count every stream ever logged, which the trimming of `rows` does not lower.

        Attributes:
            rows (list['BytesEgressLogRowsItem']):
            totals (BytesEgressLogTotals):
    """

    rows: list["BytesEgressLogRowsItem"]
    totals: "BytesEgressLogTotals"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.bytes_egress_log_totals import BytesEgressLogTotals
        from ..models.bytes_egress_log_rows_item import BytesEgressLogRowsItem

        rows = []
        for rows_item_data in self.rows:
            rows_item = rows_item_data.to_dict()
            rows.append(rows_item)

        totals = self.totals.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "rows": rows,
                "totals": totals,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.bytes_egress_log_totals import BytesEgressLogTotals
        from ..models.bytes_egress_log_rows_item import BytesEgressLogRowsItem

        d = dict(src_dict)
        rows = []
        _rows = d.pop("rows")
        for rows_item_data in _rows:
            rows_item = BytesEgressLogRowsItem.from_dict(rows_item_data)

            rows.append(rows_item)

        totals = BytesEgressLogTotals.from_dict(d.pop("totals"))

        bytes_egress_log = cls(
            rows=rows,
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
