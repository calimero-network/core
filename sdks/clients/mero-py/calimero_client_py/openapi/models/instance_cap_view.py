from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.instance_cap_view_cap import InstanceCapViewCap


T = TypeVar("T", bound="InstanceCapView")


@_attrs_define
class InstanceCapView:
    """A deployment's instance cap (`cap`: `total`, the instances made from it that exist at once, a unit's apps not
    counted, and `perMinute`, the installs the whole cluster admits in one minute; a bound absent is none, `{}` no cap),
    the instances counted against it (`instances`: those made from it, with the places installs underway hold) and the
    installs admitted this minute (`madeThisMinute`).

        Attributes:
            deployment (str):
            cap (InstanceCapViewCap):
            instances (int):
            made_this_minute (int):
    """

    deployment: str
    cap: "InstanceCapViewCap"
    instances: int
    made_this_minute: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.instance_cap_view_cap import InstanceCapViewCap

        deployment = self.deployment

        cap = self.cap.to_dict()

        instances = self.instances

        made_this_minute = self.made_this_minute

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "deployment": deployment,
                "cap": cap,
                "instances": instances,
                "madeThisMinute": made_this_minute,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.instance_cap_view_cap import InstanceCapViewCap

        d = dict(src_dict)
        deployment = d.pop("deployment")

        cap = InstanceCapViewCap.from_dict(d.pop("cap"))

        instances = d.pop("instances")

        made_this_minute = d.pop("madeThisMinute")

        instance_cap_view = cls(
            deployment=deployment,
            cap=cap,
            instances=instances,
            made_this_minute=made_this_minute,
        )

        instance_cap_view.additional_properties = d
        return instance_cap_view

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
