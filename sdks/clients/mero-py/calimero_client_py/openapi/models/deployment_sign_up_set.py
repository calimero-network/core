from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.deployment_sign_up import DeploymentSignUp


T = TypeVar("T", bound="DeploymentSignUpSet")


@_attrs_define
class DeploymentSignUpSet:
    """What `SetDeploymentSignUp` answers: the setting now in force.

    Attributes:
        deployment (str):
        sign_up (DeploymentSignUp): A deployment's sign-up setting: its policy, the accounts a minute it takes on each
            node (`perMinute`, the log admits that many times the cluster's replica nodes in a minute) and the accounts it
            takes in all (`total`). A deployment that never set one has none: under the cluster's `deployments` policy it
            takes no sign-ups (a deployment opts in), under any other the cluster's policy alone judges sign-ups through it.
    """

    deployment: str
    sign_up: "DeploymentSignUp"
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.deployment_sign_up import DeploymentSignUp

        deployment = self.deployment

        sign_up = self.sign_up.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "deployment": deployment,
                "signUp": sign_up,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.deployment_sign_up import DeploymentSignUp

        d = dict(src_dict)
        deployment = d.pop("deployment")

        sign_up = DeploymentSignUp.from_dict(d.pop("signUp"))

        deployment_sign_up_set = cls(
            deployment=deployment,
            sign_up=sign_up,
        )

        deployment_sign_up_set.additional_properties = d
        return deployment_sign_up_set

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
