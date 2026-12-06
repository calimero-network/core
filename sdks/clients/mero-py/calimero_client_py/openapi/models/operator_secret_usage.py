from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.operator_secret_usage_total import OperatorSecretUsageTotal
    from ..models.secret_limits import SecretLimits
    from ..models.operator_secret_usage_grantees import OperatorSecretUsageGrantees


T = TypeVar("T", bound="OperatorSecretUsage")


@_attrs_define
class OperatorSecretUsage:
    """`GET /ops/secrets/{name}/usage`: the UTC month (`yyyymm`), the secret's limits, what every run that carried it spent
    that month (`total`) and what each grantee spent, as the system log holds them.

        Attributes:
            month (int):
            limits (SecretLimits): The operator's monthly ceiling on one of its secrets, per grantee (each instance and each
                organization it grants) and in `total` over every grantee and instance it reached, whatever grant reached it,
                reset when the UTC month turns: `requests`, the requests the node sent carrying it; `units`, by pattern (a
                unit's name, or a prefix ending in `*`; at most 16), what the runs that carried it reported with `env::usage`.
                Unit limits need a request limit beside them, per grantee and in `total`: units are the app's word, requests the
                node's count. Reached, a request that would carry the secret is refused `SecretLimitReached` and the secret is
                not attached.
            total (OperatorSecretUsageTotal):
            grantees (OperatorSecretUsageGrantees):
    """

    month: int
    limits: "SecretLimits"
    total: "OperatorSecretUsageTotal"
    grantees: "OperatorSecretUsageGrantees"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_secret_usage_total import OperatorSecretUsageTotal
        from ..models.secret_limits import SecretLimits
        from ..models.operator_secret_usage_grantees import OperatorSecretUsageGrantees

        month = self.month

        limits = self.limits.to_dict()

        total = self.total.to_dict()

        grantees = self.grantees.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "month": month,
                "limits": limits,
                "total": total,
                "grantees": grantees,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_secret_usage_total import OperatorSecretUsageTotal
        from ..models.secret_limits import SecretLimits
        from ..models.operator_secret_usage_grantees import OperatorSecretUsageGrantees

        d = dict(src_dict)
        month = d.pop("month")

        limits = SecretLimits.from_dict(d.pop("limits"))

        total = OperatorSecretUsageTotal.from_dict(d.pop("total"))

        grantees = OperatorSecretUsageGrantees.from_dict(d.pop("grantees"))

        operator_secret_usage = cls(
            month=month,
            limits=limits,
            total=total,
            grantees=grantees,
        )

        operator_secret_usage.additional_properties = d
        return operator_secret_usage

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
