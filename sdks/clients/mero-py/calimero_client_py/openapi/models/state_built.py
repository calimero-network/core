from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.state_built_unread_item import StateBuiltUnreadItem


T = TypeVar("T", bound="StateBuilt")


@_attrs_define
class StateBuilt:
    """`POST /ops/apps/{app}/build`: a state that was built. `name` is what a restore names, on the same node; `sha256` is
    of that file. `founding`, `group`, `term` and `index` say which entry is its last, and `at` when that was applied
    (Unix seconds; `null`: no file says it). `proven`: a majority of the replicas agreed on this state; not that it is
    the newest. `newestMinute`: the newest Unix minute at hand of the app, by the clock of the node that wrote the pack,
    also where that pack says it is incomplete. `holeAfter`: the backups show that the log went on after `index`, and
    the next entries are missing. `packsFrom`: the nodes whose packs of that minute were at hand; `voters`: the nodes
    that vote, by the proof the state was judged by (empty: there is none). A voter that is not in `packsFrom` may have
    known of later entries of that minute. `unread`: the first of the files that may be of the app and were not used,
    and why; `moreUnread`: how many more there are.

        Attributes:
            name (str):
            sha256 (str):
            minute (int):
            founding (str):
            group (int):
            term (int):
            index (int):
            at (Union[None, int]):
            proven (bool):
            newest_minute (int):
            hole_after (bool):
            packs_from (list[int]):
            voters (list[int]):
            unread (list['StateBuiltUnreadItem']):
            more_unread (int):
    """

    name: str
    sha256: str
    minute: int
    founding: str
    group: int
    term: int
    index: int
    at: Union[None, int]
    proven: bool
    newest_minute: int
    hole_after: bool
    packs_from: list[int]
    voters: list[int]
    unread: list["StateBuiltUnreadItem"]
    more_unread: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.state_built_unread_item import StateBuiltUnreadItem

        name = self.name

        sha256 = self.sha256

        minute = self.minute

        founding = self.founding

        group = self.group

        term = self.term

        index = self.index

        at: Union[None, int]
        at = self.at

        proven = self.proven

        newest_minute = self.newest_minute

        hole_after = self.hole_after

        packs_from = self.packs_from

        voters = self.voters

        unread = []
        for unread_item_data in self.unread:
            unread_item = unread_item_data.to_dict()
            unread.append(unread_item)

        more_unread = self.more_unread

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "name": name,
                "sha256": sha256,
                "minute": minute,
                "founding": founding,
                "group": group,
                "term": term,
                "index": index,
                "at": at,
                "proven": proven,
                "newestMinute": newest_minute,
                "holeAfter": hole_after,
                "packsFrom": packs_from,
                "voters": voters,
                "unread": unread,
                "moreUnread": more_unread,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.state_built_unread_item import StateBuiltUnreadItem

        d = dict(src_dict)
        name = d.pop("name")

        sha256 = d.pop("sha256")

        minute = d.pop("minute")

        founding = d.pop("founding")

        group = d.pop("group")

        term = d.pop("term")

        index = d.pop("index")

        def _parse_at(data: object) -> Union[None, int]:
            if data is None:
                return data
            return cast(Union[None, int], data)

        at = _parse_at(d.pop("at"))

        proven = d.pop("proven")

        newest_minute = d.pop("newestMinute")

        hole_after = d.pop("holeAfter")

        packs_from = cast(list[int], d.pop("packsFrom"))

        voters = cast(list[int], d.pop("voters"))

        unread = []
        _unread = d.pop("unread")
        for unread_item_data in _unread:
            unread_item = StateBuiltUnreadItem.from_dict(unread_item_data)

            unread.append(unread_item)

        more_unread = d.pop("moreUnread")

        state_built = cls(
            name=name,
            sha256=sha256,
            minute=minute,
            founding=founding,
            group=group,
            term=term,
            index=index,
            at=at,
            proven=proven,
            newest_minute=newest_minute,
            hole_after=hole_after,
            packs_from=packs_from,
            voters=voters,
            unread=unread,
            more_unread=more_unread,
        )

        state_built.additional_properties = d
        return state_built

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
