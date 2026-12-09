from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.pipelines_retry_body_limits import PipelinesRetryBodyLimits
    from ..models.pipelines_retry_body_max_usage import PipelinesRetryBodyMaxUsage


T = TypeVar("T", bound="PipelinesRetryBody")


@_attrs_define
class PipelinesRetryBody:
    """
    Attributes:
        limits (Union[Unset, PipelinesRetryBodyLimits]):
        max_usage (Union[Unset, PipelinesRetryBodyMaxUsage]):
        idempotency_key (Union[Unset, str]):
    """

    limits: Union[Unset, "PipelinesRetryBodyLimits"] = UNSET
    max_usage: Union[Unset, "PipelinesRetryBodyMaxUsage"] = UNSET
    idempotency_key: Union[Unset, str] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.pipelines_retry_body_limits import PipelinesRetryBodyLimits
        from ..models.pipelines_retry_body_max_usage import PipelinesRetryBodyMaxUsage

        limits: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.limits, Unset):
            limits = self.limits.to_dict()

        max_usage: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.max_usage, Unset):
            max_usage = self.max_usage.to_dict()

        idempotency_key = self.idempotency_key

        field_dict: dict[str, Any] = {}

        field_dict.update({})
        if limits is not UNSET:
            field_dict["limits"] = limits
        if max_usage is not UNSET:
            field_dict["maxUsage"] = max_usage
        if idempotency_key is not UNSET:
            field_dict["idempotencyKey"] = idempotency_key

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.pipelines_retry_body_limits import PipelinesRetryBodyLimits
        from ..models.pipelines_retry_body_max_usage import PipelinesRetryBodyMaxUsage

        d = dict(src_dict)
        _limits = d.pop("limits", UNSET)
        limits: Union[Unset, PipelinesRetryBodyLimits]
        if isinstance(_limits, Unset):
            limits = UNSET
        else:
            limits = PipelinesRetryBodyLimits.from_dict(_limits)

        _max_usage = d.pop("maxUsage", UNSET)
        max_usage: Union[Unset, PipelinesRetryBodyMaxUsage]
        if isinstance(_max_usage, Unset):
            max_usage = UNSET
        else:
            max_usage = PipelinesRetryBodyMaxUsage.from_dict(_max_usage)

        idempotency_key = d.pop("idempotencyKey", UNSET)

        pipelines_retry_body = cls(
            limits=limits,
            max_usage=max_usage,
            idempotency_key=idempotency_key,
        )

        return pipelines_retry_body
