from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union

if TYPE_CHECKING:
    from ..models.account_change_type_0 import AccountChangeType0
    from ..models.account_change_type_1 import AccountChangeType1


T = TypeVar("T", bound="ChangeFinishBody")


@_attrs_define
class ChangeFinishBody:
    """
    Attributes:
        change (Union['AccountChangeType0', 'AccountChangeType1']): A change of the account that waits: removing a
            passkey, or replacing or removing the recovery code.
    """

    change: Union["AccountChangeType0", "AccountChangeType1"]

    def to_dict(self) -> dict[str, Any]:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1

        change: dict[str, Any]
        if isinstance(self.change, AccountChangeType0):
            change = self.change.to_dict()
        else:
            change = self.change.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update(
            {
                "change": change,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.account_change_type_0 import AccountChangeType0
        from ..models.account_change_type_1 import AccountChangeType1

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

        change_finish_body = cls(
            change=change,
        )

        return change_finish_body
