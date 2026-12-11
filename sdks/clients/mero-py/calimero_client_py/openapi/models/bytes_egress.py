from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.bytes_egress_switch_type_0 import BytesEgressSwitchType0


T = TypeVar("T", bound="BytesEgress")


@_attrs_define
class BytesEgress:
    """`GET /apps/{app}/egress/bytes`: whether the app's release declares `bytes.egress` and whether "Allow public file
    links" is on: whether callers outside the instance's grants may receive the app's bytes (declared and switched on;
    callers its grants admit stream regardless), and the switch as last set (absent while it never was: off, and for a
    member), and `canChange`: whether the caller may change it (the owner or an admin), which `switch` cannot say while
    it never was set.

        Attributes:
            declared (bool):
            switch (Union['BytesEgressSwitchType0', None]):
            on (Union[Unset, bool]):
            can_change (Union[Unset, bool]):
    """

    declared: bool
    switch: Union["BytesEgressSwitchType0", None]
    on: Union[Unset, bool] = UNSET
    can_change: Union[Unset, bool] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.bytes_egress_switch_type_0 import BytesEgressSwitchType0

        declared = self.declared

        switch: Union[None, dict[str, Any]]
        if isinstance(self.switch, BytesEgressSwitchType0):
            switch = self.switch.to_dict()
        else:
            switch = self.switch

        on = self.on

        can_change = self.can_change

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "declared": declared,
                "switch": switch,
            }
        )
        if on is not UNSET:
            field_dict["on"] = on
        if can_change is not UNSET:
            field_dict["canChange"] = can_change

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.bytes_egress_switch_type_0 import BytesEgressSwitchType0

        d = dict(src_dict)
        declared = d.pop("declared")

        def _parse_switch(data: object) -> Union["BytesEgressSwitchType0", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                switch_type_0 = BytesEgressSwitchType0.from_dict(data)

                return switch_type_0
            except:  # noqa: E722
                pass
            return cast(Union["BytesEgressSwitchType0", None], data)

        switch = _parse_switch(d.pop("switch"))

        on = d.pop("on", UNSET)

        can_change = d.pop("canChange", UNSET)

        bytes_egress = cls(
            declared=declared,
            switch=switch,
            on=on,
            can_change=can_change,
        )

        bytes_egress.additional_properties = d
        return bytes_egress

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
