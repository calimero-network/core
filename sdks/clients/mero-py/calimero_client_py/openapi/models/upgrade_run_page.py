from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.upgrade_run_page_items_item import UpgradeRunPageItemsItem


T = TypeVar("T", bound="UpgradeRunPage")


@_attrs_define
class UpgradeRunPage:
    """An organization-wide upgrade run: its terms, and a page of the apps it targets by app id, each `pending`, `done` or
    `failed` (with its `error`), and in a unit's run the `target` release of its own; `next` is the `cursor` of the next
    page (`null` on the last).

        Attributes:
            run_id (str):
            package (str):
            version (str):
            cascade (bool):
            by (str):
            started_at (int):
            finished (bool):
            items (list['UpgradeRunPageItemsItem']):
            next_ (Union[None, str]):
            team (Union[Unset, str]):
    """

    run_id: str
    package: str
    version: str
    cascade: bool
    by: str
    started_at: int
    finished: bool
    items: list["UpgradeRunPageItemsItem"]
    next_: Union[None, str]
    team: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.upgrade_run_page_items_item import UpgradeRunPageItemsItem

        run_id = self.run_id

        package = self.package

        version = self.version

        cascade = self.cascade

        by = self.by

        started_at = self.started_at

        finished = self.finished

        items = []
        for items_item_data in self.items:
            items_item = items_item_data.to_dict()
            items.append(items_item)

        next_: Union[None, str]
        next_ = self.next_

        team = self.team

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "runId": run_id,
                "package": package,
                "version": version,
                "cascade": cascade,
                "by": by,
                "startedAt": started_at,
                "finished": finished,
                "items": items,
                "next": next_,
            }
        )
        if team is not UNSET:
            field_dict["team"] = team

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.upgrade_run_page_items_item import UpgradeRunPageItemsItem

        d = dict(src_dict)
        run_id = d.pop("runId")

        package = d.pop("package")

        version = d.pop("version")

        cascade = d.pop("cascade")

        by = d.pop("by")

        started_at = d.pop("startedAt")

        finished = d.pop("finished")

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = UpgradeRunPageItemsItem.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        team = d.pop("team", UNSET)

        upgrade_run_page = cls(
            run_id=run_id,
            package=package,
            version=version,
            cascade=cascade,
            by=by,
            started_at=started_at,
            finished=finished,
            items=items,
            next_=next_,
            team=team,
        )

        upgrade_run_page.additional_properties = d
        return upgrade_run_page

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
