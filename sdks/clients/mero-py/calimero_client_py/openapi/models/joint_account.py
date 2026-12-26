from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.joint_member import JointMember
    from ..models.joint_action import JointAction


T = TypeVar("T", bound="JointAccount")


@_attrs_define
class JointAccount:
    """An account its members hold together: what it does needs `threshold` of them.

    Attributes:
        account_id (str):
        name (str):
        threshold (int):
        members (list['JointMember']):
        actions (list['JointAction']):
    """

    account_id: str
    name: str
    threshold: int
    members: list["JointMember"]
    actions: list["JointAction"]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.joint_member import JointMember
        from ..models.joint_action import JointAction

        account_id = self.account_id

        name = self.name

        threshold = self.threshold

        members = []
        for members_item_data in self.members:
            members_item = members_item_data.to_dict()
            members.append(members_item)

        actions = []
        for actions_item_data in self.actions:
            actions_item = actions_item_data.to_dict()
            actions.append(actions_item)

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "accountId": account_id,
                "name": name,
                "threshold": threshold,
                "members": members,
                "actions": actions,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.joint_member import JointMember
        from ..models.joint_action import JointAction

        d = dict(src_dict)
        account_id = d.pop("accountId")

        name = d.pop("name")

        threshold = d.pop("threshold")

        members = []
        _members = d.pop("members")
        for members_item_data in _members:
            members_item = JointMember.from_dict(members_item_data)

            members.append(members_item)

        actions = []
        _actions = d.pop("actions")
        for actions_item_data in _actions:
            actions_item = JointAction.from_dict(actions_item_data)

            actions.append(actions_item)

        joint_account = cls(
            account_id=account_id,
            name=name,
            threshold=threshold,
            members=members,
            actions=actions,
        )

        joint_account.additional_properties = d
        return joint_account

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
