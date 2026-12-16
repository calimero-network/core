from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.deployment_sign_up_policy import DeploymentSignUpPolicy

T = TypeVar("T", bound="DeploymentSignUp")


@_attrs_define
class DeploymentSignUp:
    """A deployment's sign-up setting: its policy, the accounts a minute it takes on each node (`perMinute`, the log admits
    that many times the cluster's replica nodes in a minute) and the accounts it takes in all (`total`). A deployment
    that never set one has none: under the cluster's `deployments` policy it takes no sign-ups (a deployment opts in),
    under any other the cluster's policy alone judges sign-ups through it.

        Attributes:
            policy (DeploymentSignUpPolicy): Who may sign up through a deployment: `open` anyone, within its allowance and
                total; `gated` someone its gate admitted first (until admissions are taken, no one: `403 ADMISSION_REQUIRED`);
                `none` no one, existing accounts only.
            per_minute (int):
            total (int):
    """

    policy: DeploymentSignUpPolicy
    per_minute: int
    total: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        policy = self.policy.value

        per_minute = self.per_minute

        total = self.total

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "policy": policy,
                "perMinute": per_minute,
                "total": total,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        policy = DeploymentSignUpPolicy(d.pop("policy"))

        per_minute = d.pop("perMinute")

        total = d.pop("total")

        deployment_sign_up = cls(
            policy=policy,
            per_minute=per_minute,
            total=total,
        )

        deployment_sign_up.additional_properties = d
        return deployment_sign_up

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
