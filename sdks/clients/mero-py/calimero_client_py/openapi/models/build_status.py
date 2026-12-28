from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.state_built import StateBuilt
    from ..models.build_status_error import BuildStatusError


T = TypeVar("T", bound="BuildStatus")


@_attrs_define
class BuildStatus:
    """`GET /ops/apps/{app}/build`: whether the last build of the app's state on this node runs (`running`), the Unix
    minute asked for, when it began and ended (Unix seconds), and what it `built` or the `error` it ended with
    (`NODE_STOPPING`, without `endedAt`: the node stopped before it said how it went).

        Attributes:
            running (bool):
            minute (int):
            started_at (int):
            ended_at (Union[Unset, int]):
            built (Union[Unset, StateBuilt]): `POST /ops/apps/{app}/build`: a state that was built. `name` is what a restore
                names, on the same node; `sha256` is of that file. `founding`, `group`, `term` and `index` say which entry is
                its last, and `at` when that was applied (Unix seconds; `null`: no file says it). `proven`: a majority of the
                replicas agreed on this state; not that it is the newest. `newestMinute`: the newest Unix minute at hand of the
                app, by the clock of the node that wrote the pack, also where that pack says it is incomplete. `holeAfter`: the
                backups show that the log went on after `index`, and the next entries are missing. `packsFrom`: the nodes whose
                packs of that minute were at hand; `voters`: the nodes that vote, by the proof the state was judged by (empty:
                there is none). A voter that is not in `packsFrom` may have known of later entries of that minute. `unread`: the
                first of the files that may be of the app and were not used, and why; `moreUnread`: how many more there are.
            error (Union[Unset, BuildStatusError]):
    """

    running: bool
    minute: int
    started_at: int
    ended_at: Union[Unset, int] = UNSET
    built: Union[Unset, "StateBuilt"] = UNSET
    error: Union[Unset, "BuildStatusError"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.state_built import StateBuilt
        from ..models.build_status_error import BuildStatusError

        running = self.running

        minute = self.minute

        started_at = self.started_at

        ended_at = self.ended_at

        built: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.built, Unset):
            built = self.built.to_dict()

        error: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.error, Unset):
            error = self.error.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "running": running,
                "minute": minute,
                "startedAt": started_at,
            }
        )
        if ended_at is not UNSET:
            field_dict["endedAt"] = ended_at
        if built is not UNSET:
            field_dict["built"] = built
        if error is not UNSET:
            field_dict["error"] = error

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.state_built import StateBuilt
        from ..models.build_status_error import BuildStatusError

        d = dict(src_dict)
        running = d.pop("running")

        minute = d.pop("minute")

        started_at = d.pop("startedAt")

        ended_at = d.pop("endedAt", UNSET)

        _built = d.pop("built", UNSET)
        built: Union[Unset, StateBuilt]
        if isinstance(_built, Unset):
            built = UNSET
        else:
            built = StateBuilt.from_dict(_built)

        _error = d.pop("error", UNSET)
        error: Union[Unset, BuildStatusError]
        if isinstance(_error, Unset):
            error = UNSET
        else:
            error = BuildStatusError.from_dict(_error)

        build_status = cls(
            running=running,
            minute=minute,
            started_at=started_at,
            ended_at=ended_at,
            built=built,
            error=error,
        )

        build_status.additional_properties = d
        return build_status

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
