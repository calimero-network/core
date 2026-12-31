from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.confirm import Confirm


T = TypeVar("T", bound="AppUndoBody")


@_attrs_define
class AppUndoBody:
    """
    Attributes:
        without_kept_state (Union[Unset, bool]):
        use_backup_secrets (Union[Unset, bool]):
        confirm (Union[Unset, Confirm]): A passkey assertion over the challenge a `412 CONFIRM_REQUIRED` named: the same
            request sent again with it approves exactly that request.
    """

    without_kept_state: Union[Unset, bool] = UNSET
    use_backup_secrets: Union[Unset, bool] = UNSET
    confirm: Union[Unset, "Confirm"] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.confirm import Confirm

        without_kept_state = self.without_kept_state

        use_backup_secrets = self.use_backup_secrets

        confirm: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.confirm, Unset):
            confirm = self.confirm.to_dict()

        field_dict: dict[str, Any] = {}

        field_dict.update({})
        if without_kept_state is not UNSET:
            field_dict["withoutKeptState"] = without_kept_state
        if use_backup_secrets is not UNSET:
            field_dict["useBackupSecrets"] = use_backup_secrets
        if confirm is not UNSET:
            field_dict["confirm"] = confirm

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.confirm import Confirm

        d = dict(src_dict)
        without_kept_state = d.pop("withoutKeptState", UNSET)

        use_backup_secrets = d.pop("useBackupSecrets", UNSET)

        _confirm = d.pop("confirm", UNSET)
        confirm: Union[Unset, Confirm]
        if isinstance(_confirm, Unset):
            confirm = UNSET
        else:
            confirm = Confirm.from_dict(_confirm)

        app_undo_body = cls(
            without_kept_state=without_kept_state,
            use_backup_secrets=use_backup_secrets,
            confirm=confirm,
        )

        return app_undo_body
