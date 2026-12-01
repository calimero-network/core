from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.group_status import GroupStatus
    from ..models.governance import Governance
    from ..models.rollback_status import RollbackStatus
    from ..models.ops_status_groups_item import OpsStatusGroupsItem
    from ..models.ops_status_outbound import OpsStatusOutbound
    from ..models.node_record import NodeRecord


T = TypeVar("T", bound="OpsStatus")


@_attrs_define
class OpsStatus:
    """`GET /ops/status`: this node's view of the cluster: its system group, governance, the app groups it hosts, the
    registered nodes, counts, its rollback counter (`null`: unprotected), and its outbound HTTPS service (`[outbound]`):
    on or off, whether it allows any host an app declares (`*`), and how many hosts it names; never which hosts or any
    secret.

        Attributes:
            node (int):
            system (GroupStatus): A Raft group's status as one node sees it: the leader (`null`: none known), whether this
                node is it, the term, the last log index (`null`: an empty log), the applied index, and the voters and learners.
            governance (Governance): Who decides what on this cluster: release approvals, app upgrades and outbound
                approvals (`owner`: each app's owner; `operator`: the operator), and, left out at their defaults, `deployments`
                (`open`), `deployers` (`operator`) and `signUp` (`open`).
            groups (list['OpsStatusGroupsItem']):
            nodes (list['NodeRecord']):
            apps (int):
            accounts (int):
            rollback (Union['RollbackStatus', None]):
            outbound (Union[Unset, OpsStatusOutbound]):
    """

    node: int
    system: "GroupStatus"
    governance: "Governance"
    groups: list["OpsStatusGroupsItem"]
    nodes: list["NodeRecord"]
    apps: int
    accounts: int
    rollback: Union["RollbackStatus", None]
    outbound: Union[Unset, "OpsStatusOutbound"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.group_status import GroupStatus
        from ..models.governance import Governance
        from ..models.rollback_status import RollbackStatus
        from ..models.ops_status_groups_item import OpsStatusGroupsItem
        from ..models.ops_status_outbound import OpsStatusOutbound
        from ..models.node_record import NodeRecord

        node = self.node

        system = self.system.to_dict()

        governance = self.governance.to_dict()

        groups = []
        for groups_item_data in self.groups:
            groups_item = groups_item_data.to_dict()
            groups.append(groups_item)

        nodes = []
        for nodes_item_data in self.nodes:
            nodes_item = nodes_item_data.to_dict()
            nodes.append(nodes_item)

        apps = self.apps

        accounts = self.accounts

        rollback: Union[None, dict[str, Any]]
        if isinstance(self.rollback, RollbackStatus):
            rollback = self.rollback.to_dict()
        else:
            rollback = self.rollback

        outbound: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.outbound, Unset):
            outbound = self.outbound.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "node": node,
                "system": system,
                "governance": governance,
                "groups": groups,
                "nodes": nodes,
                "apps": apps,
                "accounts": accounts,
                "rollback": rollback,
            }
        )
        if outbound is not UNSET:
            field_dict["outbound"] = outbound

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.group_status import GroupStatus
        from ..models.governance import Governance
        from ..models.rollback_status import RollbackStatus
        from ..models.ops_status_groups_item import OpsStatusGroupsItem
        from ..models.ops_status_outbound import OpsStatusOutbound
        from ..models.node_record import NodeRecord

        d = dict(src_dict)
        node = d.pop("node")

        system = GroupStatus.from_dict(d.pop("system"))

        governance = Governance.from_dict(d.pop("governance"))

        groups = []
        _groups = d.pop("groups")
        for groups_item_data in _groups:
            groups_item = OpsStatusGroupsItem.from_dict(groups_item_data)

            groups.append(groups_item)

        nodes = []
        _nodes = d.pop("nodes")
        for nodes_item_data in _nodes:
            nodes_item = NodeRecord.from_dict(nodes_item_data)

            nodes.append(nodes_item)

        apps = d.pop("apps")

        accounts = d.pop("accounts")

        def _parse_rollback(data: object) -> Union["RollbackStatus", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                rollback_type_0 = RollbackStatus.from_dict(data)

                return rollback_type_0
            except:  # noqa: E722
                pass
            return cast(Union["RollbackStatus", None], data)

        rollback = _parse_rollback(d.pop("rollback"))

        _outbound = d.pop("outbound", UNSET)
        outbound: Union[Unset, OpsStatusOutbound]
        if isinstance(_outbound, Unset):
            outbound = UNSET
        else:
            outbound = OpsStatusOutbound.from_dict(_outbound)

        ops_status = cls(
            node=node,
            system=system,
            governance=governance,
            groups=groups,
            nodes=nodes,
            apps=apps,
            accounts=accounts,
            rollback=rollback,
            outbound=outbound,
        )

        ops_status.additional_properties = d
        return ops_status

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
