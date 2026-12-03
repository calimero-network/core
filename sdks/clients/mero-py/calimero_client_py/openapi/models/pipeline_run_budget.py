from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.pipeline_usage import PipelineUsage


T = TypeVar("T", bound="PipelineRunBudget")


@_attrs_define
class PipelineRunBudget:
    """The usage budget of a pipeline run: the most all its jobs may use together, and what the pipeline could use at its
    caps.

        Attributes:
            max_usage (PipelineUsage): An amount of fuel and wall time, both decimal strings; `wallMs` is the total of the
                jobs' own wall time, not the clock's.
            worst_case (PipelineUsage): An amount of fuel and wall time, both decimal strings; `wallMs` is the total of the
                jobs' own wall time, not the clock's.
    """

    max_usage: "PipelineUsage"
    worst_case: "PipelineUsage"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.pipeline_usage import PipelineUsage

        max_usage = self.max_usage.to_dict()

        worst_case = self.worst_case.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "maxUsage": max_usage,
                "worstCase": worst_case,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.pipeline_usage import PipelineUsage

        d = dict(src_dict)
        max_usage = PipelineUsage.from_dict(d.pop("maxUsage"))

        worst_case = PipelineUsage.from_dict(d.pop("worstCase"))

        pipeline_run_budget = cls(
            max_usage=max_usage,
            worst_case=worst_case,
        )

        pipeline_run_budget.additional_properties = d
        return pipeline_run_budget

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
