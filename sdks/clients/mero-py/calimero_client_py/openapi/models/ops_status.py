from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.group_status import GroupStatus
    from ..models.governance import Governance
    from ..models.rollback_status import RollbackStatus
    from ..models.backups_status import BackupsStatus
    from ..models.ops_status_founded_again import OpsStatusFoundedAgain
    from ..models.ops_status_outbound import OpsStatusOutbound
    from ..models.node_record import NodeRecord
    from ..models.ops_status_items_item import OpsStatusItemsItem


T = TypeVar("T", bound="OpsStatus")


@_attrs_define
class OpsStatus:
    """`GET /ops/status`: this node's view of the cluster: its system group, governance, a page of the app groups it hosts
    (`next` is the `cursor` of the next page, `null` on the last), the registered nodes, counts, its rollback counter
    (`null`: unprotected), and its outbound HTTPS service (`[outbound]`): on or off, whether it allows any host an app
    declares (`*`), and how many hosts it names; never which hosts or any secret. `backups` is its `--backup-dir` (left
    out without one), and an item's `backup` the app's newest backup there, while this node backs the app up.
    `foundedAgain` is as in `GET /health`. `foundingError` is there while this node cannot found its cluster (again): a
    code and why, as `UNKNOWN_BACKUP_FORMAT: a backup is of a format this release does not read`; the node's log names
    the file.

        Attributes:
            node (int):
            system (GroupStatus): A Raft group's status as one node sees it: the leader (`null`: none known), whether this
                node is it, the term, the last log index (`null`: an empty log), the applied index, and the voters and learners.
            governance (Governance): Who decides what on this cluster: release approvals, app upgrades and outbound
                approvals (`owner`: each app's owner; `operator`: the operator), and, left out at their defaults, `deployments`
                (`open`), `deployers` (`operator`) and `signUp` (`open`).
            items (list['OpsStatusItemsItem']):
            next_ (Union[None, str]):
            nodes (list['NodeRecord']):
            apps (int):
            accounts (int):
            rollback (Union['RollbackStatus', None]):
            founding_error (Union[Unset, str]):
            outbound (Union[Unset, OpsStatusOutbound]):
            backups (Union[Unset, BackupsStatus]): A node's `--backup-dir` as its last backup pass, which ended at
                `checkedAt` (Unix seconds), found it: the cluster key's copy for this node's release (`keyCopy`), how many
                groups the pass covered and how many of those have a good newest backup. 0 groups: nothing was checked (the node
                leads no group). `null` and 0 before the first pass. `pieces`: apps are backed up in pieces, not as whole
                states. `piecesFault` says why not, or why the pieces are not known to be taken away, and is `null` when all is
                well: `clusterVersion` (the cluster version does not bring pieces yet), `noUploader` (`--backup-upload-state` or
                `--backup-upload-url` is not set), `otherUrl` (the state file names another address than `--backup-upload-url`)
                or `uploaderSilent` (the state file does not read, or says no answer of the bucket in the last 7 days).
            founded_again (Union[Unset, OpsStatusFoundedAgain]):
    """

    node: int
    system: "GroupStatus"
    governance: "Governance"
    items: list["OpsStatusItemsItem"]
    next_: Union[None, str]
    nodes: list["NodeRecord"]
    apps: int
    accounts: int
    rollback: Union["RollbackStatus", None]
    founding_error: Union[Unset, str] = UNSET
    outbound: Union[Unset, "OpsStatusOutbound"] = UNSET
    backups: Union[Unset, "BackupsStatus"] = UNSET
    founded_again: Union[Unset, "OpsStatusFoundedAgain"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.group_status import GroupStatus
        from ..models.governance import Governance
        from ..models.rollback_status import RollbackStatus
        from ..models.backups_status import BackupsStatus
        from ..models.ops_status_founded_again import OpsStatusFoundedAgain
        from ..models.ops_status_outbound import OpsStatusOutbound
        from ..models.node_record import NodeRecord
        from ..models.ops_status_items_item import OpsStatusItemsItem

        node = self.node

        system = self.system.to_dict()

        governance = self.governance.to_dict()

        items = []
        for items_item_data in self.items:
            items_item = items_item_data.to_dict()
            items.append(items_item)

        next_: Union[None, str]
        next_ = self.next_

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

        founding_error = self.founding_error

        outbound: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.outbound, Unset):
            outbound = self.outbound.to_dict()

        backups: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.backups, Unset):
            backups = self.backups.to_dict()

        founded_again: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.founded_again, Unset):
            founded_again = self.founded_again.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "node": node,
                "system": system,
                "governance": governance,
                "items": items,
                "next": next_,
                "nodes": nodes,
                "apps": apps,
                "accounts": accounts,
                "rollback": rollback,
            }
        )
        if founding_error is not UNSET:
            field_dict["foundingError"] = founding_error
        if outbound is not UNSET:
            field_dict["outbound"] = outbound
        if backups is not UNSET:
            field_dict["backups"] = backups
        if founded_again is not UNSET:
            field_dict["foundedAgain"] = founded_again

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.group_status import GroupStatus
        from ..models.governance import Governance
        from ..models.rollback_status import RollbackStatus
        from ..models.backups_status import BackupsStatus
        from ..models.ops_status_founded_again import OpsStatusFoundedAgain
        from ..models.ops_status_outbound import OpsStatusOutbound
        from ..models.node_record import NodeRecord
        from ..models.ops_status_items_item import OpsStatusItemsItem

        d = dict(src_dict)
        node = d.pop("node")

        system = GroupStatus.from_dict(d.pop("system"))

        governance = Governance.from_dict(d.pop("governance"))

        items = []
        _items = d.pop("items")
        for items_item_data in _items:
            items_item = OpsStatusItemsItem.from_dict(items_item_data)

            items.append(items_item)

        def _parse_next_(data: object) -> Union[None, str]:
            if data is None:
                return data
            return cast(Union[None, str], data)

        next_ = _parse_next_(d.pop("next"))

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

        founding_error = d.pop("foundingError", UNSET)

        _outbound = d.pop("outbound", UNSET)
        outbound: Union[Unset, OpsStatusOutbound]
        if isinstance(_outbound, Unset):
            outbound = UNSET
        else:
            outbound = OpsStatusOutbound.from_dict(_outbound)

        _backups = d.pop("backups", UNSET)
        backups: Union[Unset, BackupsStatus]
        if isinstance(_backups, Unset):
            backups = UNSET
        else:
            backups = BackupsStatus.from_dict(_backups)

        _founded_again = d.pop("foundedAgain", UNSET)
        founded_again: Union[Unset, OpsStatusFoundedAgain]
        if isinstance(_founded_again, Unset):
            founded_again = UNSET
        else:
            founded_again = OpsStatusFoundedAgain.from_dict(_founded_again)

        ops_status = cls(
            node=node,
            system=system,
            governance=governance,
            items=items,
            next_=next_,
            nodes=nodes,
            apps=apps,
            accounts=accounts,
            rollback=rollback,
            founding_error=founding_error,
            outbound=outbound,
            backups=backups,
            founded_again=founded_again,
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
