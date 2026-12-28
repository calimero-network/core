from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.state_built_not_proven import StateBuiltNotProven
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.state_built_named_until import StateBuiltNamedUntil
    from ..models.state_built_unread_item import StateBuiltUnreadItem


T = TypeVar("T", bound="StateBuilt")


@_attrs_define
class StateBuilt:
    """`POST /ops/apps/{app}/build`: a state that was built. `name` is what a restore names, on the same node; `sha256` is
    of that file. `founding`, `group`, `term` and `index` say which entry is its last, and `at` when that was applied,
    as the files say (Unix seconds). `asOf`: up to when the state holds every entry (Unix seconds), at most the end of
    the minute: where it is before that, later entries of the minute may be missing. `laterIndex`: the last entry the
    files show to have come before the end of the minute, where the state lacks it. `proven`: a majority of the replicas
    agreed on this state; not that it is the newest. `notProven`: why it is not: too few replicas confirmed it
    (`tooFew`), they are known to have had different states (`replicasDiffer`), or no pack at hand names the app's log,
    so whether they differed is not known (`noPack`). `newestMinute`: the newest Unix minute of a pack at hand that
    reads, by the clock of the node that wrote it. `namedUntil`: by node, the last Unix minute in which its packs at
    hand tell of the app; what was found about the app after that is not known here. `holeAfter`: the backups show that
    the log went on after `index`, and the next entries are missing. `packsFrom`: the nodes whose packs of that minute
    were at hand; `voters`: the nodes that vote, by the proof the state was judged by (empty: there is none). A voter
    that is not in `packsFrom` may have known of later entries of that minute. `unread`: the first of the files that may
    be of the app and were not used, and why; `moreUnread`: how many more there are. `missingSegments`: the first of the
    segments of the state's files that are neither in this node's store nor in its backup directory, by their names in
    `segments/`; `moreMissing`: how many more there are. `segmentsUnchecked`: the build's time was over before they were
    looked for. A restore asks the other nodes for them, and is refused while one is not to be had.

        Attributes:
            name (str):
            sha256 (str):
            minute (int):
            founding (str):
            group (int):
            term (int):
            index (int):
            at (int):
            as_of (int):
            proven (bool):
            newest_minute (int):
            named_until (StateBuiltNamedUntil):
            hole_after (bool):
            packs_from (list[int]):
            voters (list[int]):
            unread (list['StateBuiltUnreadItem']):
            more_unread (int):
            missing_segments (list[str]):
            more_missing (int):
            later_index (Union[Unset, int]):
            not_proven (Union[Unset, StateBuiltNotProven]):
            segments_unchecked (Union[Unset, bool]):
    """

    name: str
    sha256: str
    minute: int
    founding: str
    group: int
    term: int
    index: int
    at: int
    as_of: int
    proven: bool
    newest_minute: int
    named_until: "StateBuiltNamedUntil"
    hole_after: bool
    packs_from: list[int]
    voters: list[int]
    unread: list["StateBuiltUnreadItem"]
    more_unread: int
    missing_segments: list[str]
    more_missing: int
    later_index: Union[Unset, int] = UNSET
    not_proven: Union[Unset, StateBuiltNotProven] = UNSET
    segments_unchecked: Union[Unset, bool] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.state_built_named_until import StateBuiltNamedUntil
        from ..models.state_built_unread_item import StateBuiltUnreadItem

        name = self.name

        sha256 = self.sha256

        minute = self.minute

        founding = self.founding

        group = self.group

        term = self.term

        index = self.index

        at = self.at

        as_of = self.as_of

        proven = self.proven

        newest_minute = self.newest_minute

        named_until = self.named_until.to_dict()

        hole_after = self.hole_after

        packs_from = self.packs_from

        voters = self.voters

        unread = []
        for unread_item_data in self.unread:
            unread_item = unread_item_data.to_dict()
            unread.append(unread_item)

        more_unread = self.more_unread

        missing_segments = self.missing_segments

        more_missing = self.more_missing

        later_index = self.later_index

        not_proven: Union[Unset, str] = UNSET
        if not isinstance(self.not_proven, Unset):
            not_proven = self.not_proven.value

        segments_unchecked = self.segments_unchecked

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
                "asOf": as_of,
                "proven": proven,
                "newestMinute": newest_minute,
                "namedUntil": named_until,
                "holeAfter": hole_after,
                "packsFrom": packs_from,
                "voters": voters,
                "unread": unread,
                "moreUnread": more_unread,
                "missingSegments": missing_segments,
                "moreMissing": more_missing,
            }
        )
        if later_index is not UNSET:
            field_dict["laterIndex"] = later_index
        if not_proven is not UNSET:
            field_dict["notProven"] = not_proven
        if segments_unchecked is not UNSET:
            field_dict["segmentsUnchecked"] = segments_unchecked

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.state_built_named_until import StateBuiltNamedUntil
        from ..models.state_built_unread_item import StateBuiltUnreadItem

        d = dict(src_dict)
        name = d.pop("name")

        sha256 = d.pop("sha256")

        minute = d.pop("minute")

        founding = d.pop("founding")

        group = d.pop("group")

        term = d.pop("term")

        index = d.pop("index")

        at = d.pop("at")

        as_of = d.pop("asOf")

        proven = d.pop("proven")

        newest_minute = d.pop("newestMinute")

        named_until = StateBuiltNamedUntil.from_dict(d.pop("namedUntil"))

        hole_after = d.pop("holeAfter")

        packs_from = cast(list[int], d.pop("packsFrom"))

        voters = cast(list[int], d.pop("voters"))

        unread = []
        _unread = d.pop("unread")
        for unread_item_data in _unread:
            unread_item = StateBuiltUnreadItem.from_dict(unread_item_data)

            unread.append(unread_item)

        more_unread = d.pop("moreUnread")

        missing_segments = cast(list[str], d.pop("missingSegments"))

        more_missing = d.pop("moreMissing")

        later_index = d.pop("laterIndex", UNSET)

        _not_proven = d.pop("notProven", UNSET)
        not_proven: Union[Unset, StateBuiltNotProven]
        if isinstance(_not_proven, Unset):
            not_proven = UNSET
        else:
            not_proven = StateBuiltNotProven(_not_proven)

        segments_unchecked = d.pop("segmentsUnchecked", UNSET)

        state_built = cls(
            name=name,
            sha256=sha256,
            minute=minute,
            founding=founding,
            group=group,
            term=term,
            index=index,
            at=at,
            as_of=as_of,
            proven=proven,
            newest_minute=newest_minute,
            named_until=named_until,
            hole_after=hole_after,
            packs_from=packs_from,
            voters=voters,
            unread=unread,
            more_unread=more_unread,
            missing_segments=missing_segments,
            more_missing=more_missing,
            later_index=later_index,
            not_proven=not_proven,
            segments_unchecked=segments_unchecked,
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
