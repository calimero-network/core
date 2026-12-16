from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from ..models.deployment_sign_up_policy import DeploymentSignUpPolicy
from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.confirm import Confirm


T = TypeVar("T", bound="DeploymentSignUpBody")


@_attrs_define
class DeploymentSignUpBody:
    """The request body of `PUT /deployments/{id}/sign-up`: `perMinute` and `total` are their defaults (10 and 10,000) when
    left out.

        Attributes:
            policy (DeploymentSignUpPolicy): Who may sign up through a deployment: `open` anyone, within its allowance and
                total; `gated` someone its gate admitted first (until admissions are taken, no one: `403 ADMISSION_REQUIRED`);
                `none` no one, existing accounts only.
            per_minute (Union[Unset, int]):
            total (Union[Unset, int]):
            confirm (Union[Unset, Confirm]): A passkey assertion over the challenge a `412 CONFIRM_REQUIRED` named: the same
                request sent again with it approves exactly that request.
    """

    policy: DeploymentSignUpPolicy
    per_minute: Union[Unset, int] = UNSET
    total: Union[Unset, int] = UNSET
    confirm: Union[Unset, "Confirm"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.confirm import Confirm

        policy = self.policy.value

        per_minute = self.per_minute

        total = self.total

        confirm: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.confirm, Unset):
            confirm = self.confirm.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "policy": policy,
            }
        )
        if per_minute is not UNSET:
            field_dict["perMinute"] = per_minute
        if total is not UNSET:
            field_dict["total"] = total
        if confirm is not UNSET:
            field_dict["confirm"] = confirm

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.confirm import Confirm

        d = dict(src_dict)
        policy = DeploymentSignUpPolicy(d.pop("policy"))

        per_minute = d.pop("perMinute", UNSET)

        total = d.pop("total", UNSET)

        _confirm = d.pop("confirm", UNSET)
        confirm: Union[Unset, Confirm]
        if isinstance(_confirm, Unset):
            confirm = UNSET
        else:
            confirm = Confirm.from_dict(_confirm)

        deployment_sign_up_body = cls(
            policy=policy,
            per_minute=per_minute,
            total=total,
            confirm=confirm,
        )

        return deployment_sign_up_body
