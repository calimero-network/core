from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.confirm import Confirm


T = TypeVar("T", bound="AppExport")


@_attrs_define
class AppExport:
    """What an export carries: `confirm` after a `412`; for a joint account's, `jointAccount` and the member who receives
    it (`to`, the caller when left out).

        Attributes:
            joint_account (Union[Unset, str]):
            to (Union[Unset, str]):
            confirm (Union[Unset, Confirm]): A passkey assertion over the challenge a `412 CONFIRM_REQUIRED` named: the same
                request sent again with it approves exactly that request.
    """

    joint_account: Union[Unset, str] = UNSET
    to: Union[Unset, str] = UNSET
    confirm: Union[Unset, "Confirm"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.confirm import Confirm

        joint_account = self.joint_account

        to = self.to

        confirm: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.confirm, Unset):
            confirm = self.confirm.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update({})
        if joint_account is not UNSET:
            field_dict["jointAccount"] = joint_account
        if to is not UNSET:
            field_dict["to"] = to
        if confirm is not UNSET:
            field_dict["confirm"] = confirm

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.confirm import Confirm

        d = dict(src_dict)
        joint_account = d.pop("jointAccount", UNSET)

        to = d.pop("to", UNSET)

        _confirm = d.pop("confirm", UNSET)
        confirm: Union[Unset, Confirm]
        if isinstance(_confirm, Unset):
            confirm = UNSET
        else:
            confirm = Confirm.from_dict(_confirm)

        app_export = cls(
            joint_account=joint_account,
            to=to,
            confirm=confirm,
        )

        return app_export
