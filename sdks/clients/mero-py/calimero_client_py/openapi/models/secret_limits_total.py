from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..types import UNSET, Unset
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.secret_limits_total_units import SecretLimitsTotalUnits


T = TypeVar("T", bound="SecretLimitsTotal")


@_attrs_define
class SecretLimitsTotal:
    """
    Attributes:
        requests (Union[Unset, int]):
        units (Union[Unset, SecretLimitsTotalUnits]):
    """

    requests: Union[Unset, int] = UNSET
    units: Union[Unset, "SecretLimitsTotalUnits"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.secret_limits_total_units import SecretLimitsTotalUnits

        requests = self.requests

        units: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.units, Unset):
            units = self.units.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update({})
        if requests is not UNSET:
            field_dict["requests"] = requests
        if units is not UNSET:
            field_dict["units"] = units

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.secret_limits_total_units import SecretLimitsTotalUnits

        d = dict(src_dict)
        requests = d.pop("requests", UNSET)

        _units = d.pop("units", UNSET)
        units: Union[Unset, SecretLimitsTotalUnits]
        if isinstance(_units, Unset):
            units = UNSET
        else:
            units = SecretLimitsTotalUnits.from_dict(_units)

        secret_limits_total = cls(
            requests=requests,
            units=units,
        )

        secret_limits_total.additional_properties = d
        return secret_limits_total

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
