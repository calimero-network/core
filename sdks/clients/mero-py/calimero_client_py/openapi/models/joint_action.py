from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.joint_action_release_type_0 import JointActionReleaseType0


T = TypeVar("T", bound="JointAction")


@_attrs_define
class JointAction:
    """An action of a joint account its members are approving: `method` on `subject` (an app) with `args`, until
    `expiresAt`, and the members who approved it. `id` names it in `POST /joint-accounts/{account}/approve` and
    `/withdraw`; `release` is the one an upgrade moves the app to, `null` for any other action, a raw bundle, a release
    you may not see, and a bundle several releases ship.

        Attributes:
            id (str):
            subject (str):
            method (str):
            args (Any): Free-form JSON: its shape is not this API's (see the description around it for whose it is).
            release (Union['JointActionReleaseType0', None]):
            expires_at (int):
            approved_by (list[str]):
    """

    id: str
    subject: str
    method: str
    args: Any
    release: Union["JointActionReleaseType0", None]
    expires_at: int
    approved_by: list[str]
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.joint_action_release_type_0 import JointActionReleaseType0

        id = self.id

        subject = self.subject

        method = self.method

        args = self.args

        release: Union[None, dict[str, Any]]
        if isinstance(self.release, JointActionReleaseType0):
            release = self.release.to_dict()
        else:
            release = self.release

        expires_at = self.expires_at

        approved_by = self.approved_by

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "id": id,
                "subject": subject,
                "method": method,
                "args": args,
                "release": release,
                "expiresAt": expires_at,
                "approvedBy": approved_by,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.joint_action_release_type_0 import JointActionReleaseType0

        d = dict(src_dict)
        id = d.pop("id")

        subject = d.pop("subject")

        method = d.pop("method")

        args = d.pop("args")

        def _parse_release(data: object) -> Union["JointActionReleaseType0", None]:
            if data is None:
                return data
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                release_type_0 = JointActionReleaseType0.from_dict(data)

                return release_type_0
            except:  # noqa: E722
                pass
            return cast(Union["JointActionReleaseType0", None], data)

        release = _parse_release(d.pop("release"))

        expires_at = d.pop("expiresAt")

        approved_by = cast(list[str], d.pop("approvedBy"))

        joint_action = cls(
            id=id,
            subject=subject,
            method=method,
            args=args,
            release=release,
            expires_at=expires_at,
            approved_by=approved_by,
        )

        joint_action.additional_properties = d
        return joint_action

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
