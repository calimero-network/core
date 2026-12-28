from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.confirm import Confirm
    from ..models.sign_up_gate import SignUpGate


T = TypeVar("T", bound="DeploymentGateBody")


@_attrs_define
class DeploymentGateBody:
    """The request body of `PUT /deployments/{id}/gate`: the sign-up gate to name, or `null` to drop it.

    Attributes:
        gate (Union['SignUpGate', None, Unset]):
        confirm (Union[Unset, Confirm]): A passkey assertion over the challenge a `412 CONFIRM_REQUIRED` named: the same
            request sent again with it approves exactly that request.
    """

    gate: Union["SignUpGate", None, Unset] = UNSET
    confirm: Union[Unset, "Confirm"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.confirm import Confirm
        from ..models.sign_up_gate import SignUpGate

        gate: Union[None, Unset, dict[str, Any]]
        if isinstance(self.gate, Unset):
            gate = UNSET
        elif isinstance(self.gate, SignUpGate):
            gate = self.gate.to_dict()
        else:
            gate = self.gate

        confirm: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.confirm, Unset):
            confirm = self.confirm.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update({})
        if gate is not UNSET:
            field_dict["gate"] = gate
        if confirm is not UNSET:
            field_dict["confirm"] = confirm

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.confirm import Confirm
        from ..models.sign_up_gate import SignUpGate

        d = dict(src_dict)

        def _parse_gate(data: object) -> Union["SignUpGate", None, Unset]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                gate_type_0 = SignUpGate.from_dict(data)

                return gate_type_0
            except:  # noqa: E722
                pass
            return cast(Union["SignUpGate", None, Unset], data)

        gate = _parse_gate(d.pop("gate", UNSET))

        _confirm = d.pop("confirm", UNSET)
        confirm: Union[Unset, Confirm]
        if isinstance(_confirm, Unset):
            confirm = UNSET
        else:
            confirm = Confirm.from_dict(_confirm)

        deployment_gate_body = cls(
            gate=gate,
            confirm=confirm,
        )

        return deployment_gate_body
