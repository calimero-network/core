from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.gate_keys_gate_keys import GateKeysGateKeys


T = TypeVar("T", bound="GateKeys")


@_attrs_define
class GateKeys:
    """A deployment's gate keys, by key (base64url): each one's name (`label`, left out when it has none), who registered
    it (`addedBy`) and when (`addedAt`, Unix seconds).

        Attributes:
            deployment (str):
            gate_keys (GateKeysGateKeys):
    """

    deployment: str
    gate_keys: "GateKeysGateKeys"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.gate_keys_gate_keys import GateKeysGateKeys

        deployment = self.deployment

        gate_keys = self.gate_keys.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "deployment": deployment,
                "gateKeys": gate_keys,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.gate_keys_gate_keys import GateKeysGateKeys

        d = dict(src_dict)
        deployment = d.pop("deployment")

        gate_keys = GateKeysGateKeys.from_dict(d.pop("gateKeys"))

        gate_keys = cls(
            deployment=deployment,
            gate_keys=gate_keys,
        )

        gate_keys.additional_properties = d
        return gate_keys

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
