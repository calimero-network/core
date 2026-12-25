from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.secret_limits_per_org import SecretLimitsPerOrg
    from ..models.secret_limits_units import SecretLimitsUnits
    from ..models.secret_limits_total import SecretLimitsTotal


T = TypeVar("T", bound="SecretLimits")


@_attrs_define
class SecretLimits:
    """The operator's monthly ceiling on one of its secrets, per grantee (each instance and each organization it grants) in
    `total` over every grantee and instance it reached, whatever grant reached it, and in `perOrg` for each organization
    whose instances it reached, whatever grant reached them, reset when the UTC month turns: `requests`, the requests
    the node sent carrying it; `units`, by pattern (a unit's name, or a prefix ending in `*`; at most 16), what the runs
    that carried it reported with `env::usage`. Unit limits need a request limit beside them, per grantee, in `total`
    and in `perOrg`: units are the app's word, requests the node's count. Reached, a request that would carry the secret
    is refused `SecretLimitReached` and the secret is not attached.

        Attributes:
            requests (Union[Unset, int]):
            units (Union[Unset, SecretLimitsUnits]):
            total (Union[Unset, SecretLimitsTotal]):
            per_org (Union[Unset, SecretLimitsPerOrg]):
    """

    requests: Union[Unset, int] = UNSET
    units: Union[Unset, "SecretLimitsUnits"] = UNSET
    total: Union[Unset, "SecretLimitsTotal"] = UNSET
    per_org: Union[Unset, "SecretLimitsPerOrg"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.secret_limits_per_org import SecretLimitsPerOrg
        from ..models.secret_limits_units import SecretLimitsUnits
        from ..models.secret_limits_total import SecretLimitsTotal

        requests = self.requests

        units: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.units, Unset):
            units = self.units.to_dict()

        total: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.total, Unset):
            total = self.total.to_dict()

        per_org: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.per_org, Unset):
            per_org = self.per_org.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if requests is not UNSET:
            field_dict["requests"] = requests
        if units is not UNSET:
            field_dict["units"] = units
        if total is not UNSET:
            field_dict["total"] = total
        if per_org is not UNSET:
            field_dict["perOrg"] = per_org

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.secret_limits_per_org import SecretLimitsPerOrg
        from ..models.secret_limits_units import SecretLimitsUnits
        from ..models.secret_limits_total import SecretLimitsTotal

        d = dict(src_dict)
        requests = d.pop("requests", UNSET)

        _units = d.pop("units", UNSET)
        units: Union[Unset, SecretLimitsUnits]
        if isinstance(_units, Unset):
            units = UNSET
        else:
            units = SecretLimitsUnits.from_dict(_units)

        _total = d.pop("total", UNSET)
        total: Union[Unset, SecretLimitsTotal]
        if isinstance(_total, Unset):
            total = UNSET
        else:
            total = SecretLimitsTotal.from_dict(_total)

        _per_org = d.pop("perOrg", UNSET)
        per_org: Union[Unset, SecretLimitsPerOrg]
        if isinstance(_per_org, Unset):
            per_org = UNSET
        else:
            per_org = SecretLimitsPerOrg.from_dict(_per_org)

        secret_limits = cls(
            requests=requests,
            units=units,
            total=total,
            per_org=per_org,
        )

        secret_limits.additional_properties = d
        return secret_limits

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
