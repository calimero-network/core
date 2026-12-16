from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.governance import Governance
    from ..models.ops_orgs_items_item import OpsOrgsItemsItem


T = TypeVar("T", bound="OpsOrgs")


@_attrs_define
class OpsOrgs:
    """`GET /ops/orgs`: a page of organizations and the releases approved to hold their apps.

    Attributes:
        fresh (bool):
        governance (Governance): Who decides what on this cluster: release approvals, app upgrades and outbound
            approvals (`owner`: each app's owner; `operator`: the operator), and, left out at their defaults, `deployments`
            (`open`), `deployers` (`operator`) and `signUp` (`open`).
        items (list['OpsOrgsItemsItem']):
        next_ (Union[None, str]):
    """

    fresh: bool
    governance: "Governance"
    items: list["OpsOrgsItemsItem"]
    next_: Union[None, str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.governance import Governance
        from ..models.ops_orgs_items_item import OpsOrgsItemsItem

        fresh = self.fresh

        governance = self.governance.to_dict()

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
                "fresh": fresh,
                "governance": governance,
                "items": items,
                "next": next_,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.governance import Governance
        from ..models.ops_orgs_items_item import OpsOrgsItemsItem

        d = dict(src_dict)
        fresh = d.pop("fresh")

        governance = Governance.from_dict(d.pop("governance"))

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = OpsOrgsItemsItem.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

        ops_orgs = cls(
            fresh=fresh,
            governance=governance,
            items=items,
            next_=next_,
        )

        ops_orgs.additional_properties = d
        return ops_orgs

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
