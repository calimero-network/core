from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.sign_up_gate import SignUpGate


T = TypeVar("T", bound="DeploymentGateSet")


@_attrs_define
class DeploymentGateSet:
    """What `SetDeploymentGate` answers: the deployment's sign-up gate after (`null`: dropped).

    Attributes:
        deployment (str):
        gate (Union['SignUpGate', None]):
    """

    deployment: str
    gate: Union["SignUpGate", None]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.sign_up_gate import SignUpGate

        deployment = self.deployment

        gate: Union[None, dict[str, Any]]
        if isinstance(self.gate, SignUpGate):
            gate = self.gate.to_dict()
        else:
            gate = self.gate

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "deployment": deployment,
                "gate": gate,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.sign_up_gate import SignUpGate

        d = dict(src_dict)
        deployment = d.pop("deployment")

        def _parse_gate(data: object) -> Union["SignUpGate", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                gate_type_0 = SignUpGate.from_dict(data)

                return gate_type_0
            except:  # noqa: E722
                pass
            return cast(Union["SignUpGate", None], data)

        gate = _parse_gate(d.pop("gate"))

        deployment_gate_set = cls(
            deployment=deployment,
            gate=gate,
        )

        deployment_gate_set.additional_properties = d
        return deployment_gate_set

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
