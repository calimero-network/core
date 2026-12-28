from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.account_change_type_0 import AccountChangeType0
    from ..models.account_change_type_1 import AccountChangeType1
    from ..models.confirm import Confirm


T = TypeVar("T", bound="ChangeCancelBody")


@_attrs_define
class ChangeCancelBody:
    """
    Attributes:
        change (Union['AccountChangeType0', 'AccountChangeType1']): A change of the account that waits: removing a
            passkey, or replacing or removing the recovery code.
        confirm (Union[Unset, Confirm]): A passkey assertion over the challenge a `412 CONFIRM_REQUIRED` named: the same
            request sent again with it approves exactly that request.
    """

    change: Union["AccountChangeType0", "AccountChangeType1"]
    confirm: Union[Unset, "Confirm"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1
        from ..models.confirm import Confirm

        change: dict[str, Any]
        if isinstance(self.change, AccountChangeType0):
            change = self.change.to_dict()
        else:
            change = self.change.to_dict()

        confirm: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.confirm, Unset):
            confirm = self.confirm.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "change": change,
            }
        )
        if confirm is not UNSET:
            field_dict["confirm"] = confirm

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1
        from ..models.confirm import Confirm

        d = dict(src_dict)

        def _parse_change(
            data: object,
        ) -> Union["AccountChangeType0", "AccountChangeType1"]:
            try:
                if not isinstance(data, dict):
                    raise TypeError()
                componentsschemas_account_change_type_0 = AccountChangeType0.from_dict(
                    data
                )

                return componentsschemas_account_change_type_0
            except:  # noqa: E722
                pass
            if not isinstance(data, dict):
                raise TypeError()
            componentsschemas_account_change_type_1 = AccountChangeType1.from_dict(data)

            return componentsschemas_account_change_type_1

        change = _parse_change(d.pop("change"))

        _confirm = d.pop("confirm", UNSET)
        confirm: Union[Unset, Confirm]
        if isinstance(_confirm, Unset):
            confirm = UNSET
        else:
            confirm = Confirm.from_dict(_confirm)

        change_cancel_body = cls(
            change=change,
            confirm=confirm,
        )

        return change_cancel_body
