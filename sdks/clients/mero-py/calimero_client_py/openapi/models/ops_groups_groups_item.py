from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

T = TypeVar("T", bound="OpsGroupsGroupsItem")


@_attrs_define
class OpsGroupsGroupsItem:
    """
    Attributes:
        family (str):
        key (str):
        group (int):
        role (str):
        leader (Union[None, int]):
        term (int):
        last_log (Union[None, int]):
        applied (int):
        lag (int):
        voters (list[int]):
        learners (list[int]):
        state_bytes (Union[None, int]):
        stopped (bool):
    """

    family: str
    key: str
    group: int
    role: str
    leader: Union[None, int]
    term: int
    last_log: Union[None, int]
    applied: int
    lag: int
    voters: list[int]
    learners: list[int]
    state_bytes: Union[None, int]
    stopped: bool
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        family = self.family

        key = self.key

        group = self.group

        role = self.role

        leader: Union[None, int]
        leader = self.leader

        term = self.term

        last_log: Union[None, int]
        last_log = self.last_log

        applied = self.applied

        lag = self.lag

        voters = self.voters

        learners = self.learners

        state_bytes: Union[None, int]
        state_bytes = self.state_bytes

        stopped = self.stopped

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "family": family,
                "key": key,
                "group": group,
                "role": role,
                "leader": leader,
                "term": term,
                "lastLog": last_log,
                "applied": applied,
                "lag": lag,
                "voters": voters,
                "learners": learners,
                "stateBytes": state_bytes,
                "stopped": stopped,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        family = d.pop("family")

        key = d.pop("key")

        group = d.pop("group")

        role = d.pop("role")

        def _parse_leader(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        leader = _parse_leader(d.pop("leader"))

        term = d.pop("term")

        def _parse_last_log(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        last_log = _parse_last_log(d.pop("lastLog"))

        applied = d.pop("applied")

        lag = d.pop("lag")

        voters = cast(list[int], d.pop("voters"))

        learners = cast(list[int], d.pop("learners"))

        def _parse_state_bytes(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        state_bytes = _parse_state_bytes(d.pop("stateBytes"))

        stopped = d.pop("stopped")

        ops_groups_groups_item = cls(
            family=family,
            key=key,
            group=group,
            role=role,
            leader=leader,
            term=term,
            last_log=last_log,
            applied=applied,
            lag=lag,
            voters=voters,
            learners=learners,
            state_bytes=state_bytes,
            stopped=stopped,
        )

        ops_groups_groups_item.additional_properties = d
        return ops_groups_groups_item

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
