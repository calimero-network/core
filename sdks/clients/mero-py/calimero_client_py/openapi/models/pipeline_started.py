from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.pipeline_usage import PipelineUsage


T = TypeVar("T", bound="PipelineStarted")


@_attrs_define
class PipelineStarted:
    """What a pipeline run's start (and retry) answers: its id, its worst-case usage under a budget, and the run it
    retries.

        Attributes:
            run (str):
            worst_case (Union[Unset, PipelineUsage]): An amount of fuel and wall time, both decimal strings; `wallMs` is the
                total of the jobs' own wall time, not the clock's.
            retry_of (Union[Unset, str]):
    """

    run: str
    worst_case: Union[Unset, "PipelineUsage"] = UNSET
    retry_of: Union[Unset, str] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.pipeline_usage import PipelineUsage

        run = self.run

        worst_case: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.worst_case, Unset):
            worst_case = self.worst_case.to_dict()

        retry_of = self.retry_of

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "run": run,
            }
        )
        if worst_case is not UNSET:
            field_dict["worstCase"] = worst_case
        if retry_of is not UNSET:
            field_dict["retryOf"] = retry_of

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.pipeline_usage import PipelineUsage

        d = dict(src_dict)
        run = d.pop("run")

        _worst_case = d.pop("worstCase", UNSET)
        worst_case: Union[Unset, PipelineUsage]
        if isinstance(_worst_case, Unset):
            worst_case = UNSET
        else:
            worst_case = PipelineUsage.from_dict(_worst_case)

        retry_of = d.pop("retryOf", UNSET)

        pipeline_started = cls(
            run=run,
            worst_case=worst_case,
            retry_of=retry_of,
        )

        pipeline_started.additional_properties = d
        return pipeline_started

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
