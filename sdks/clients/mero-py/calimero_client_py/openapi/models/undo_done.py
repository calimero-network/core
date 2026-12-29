from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.undo_part import UndoPart
    from ..models.undo_done_kept_item import UndoDoneKeptItem
    from ..models.undo_done_groups import UndoDoneGroups
    from ..models.undo_done_secrets_as_of import UndoDoneSecretsAsOf


T = TypeVar("T", bound="UndoDone")


@_attrs_define
class UndoDone:
    """What `POST /apps/{app}/undo` answers: each app group restored (its restore point's index, `null` when none), whether
    every group takes calls again, each app reverted, `overtaken: true` where a later undo or restore gave an app
    another group since, and the newest state each had (`kept`): for a week an operator can restore it by its name
    `backup` on node `node`. `useBackupSecrets`: the caller chose the restore points' secret values. `secretsAsOf`: the
    apps restored whose record has that field, each with its value.

        Attributes:
            app (str):
            groups (UndoDoneGroups):
            restored (bool):
            apps (list['UndoPart']):
            kept (list['UndoDoneKeptItem']):
            overtaken (Union[Unset, bool]):
            use_backup_secrets (Union[Unset, bool]):
            secrets_as_of (Union[Unset, UndoDoneSecretsAsOf]):
    """

    app: str
    groups: "UndoDoneGroups"
    restored: bool
    apps: list["UndoPart"]
    kept: list["UndoDoneKeptItem"]
    overtaken: Union[Unset, bool] = UNSET
    use_backup_secrets: Union[Unset, bool] = UNSET
    secrets_as_of: Union[Unset, "UndoDoneSecretsAsOf"] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.undo_part import UndoPart
        from ..models.undo_done_kept_item import UndoDoneKeptItem
        from ..models.undo_done_groups import UndoDoneGroups
        from ..models.undo_done_secrets_as_of import UndoDoneSecretsAsOf

        app = self.app

        groups = self.groups.to_dict()

        restored = self.restored

        apps = []
        for apps_item_data in self.apps:
            apps_item = apps_item_data.to_dict()
            apps.append(apps_item)

        kept = []
        for kept_item_data in self.kept:
            kept_item = kept_item_data.to_dict()
            kept.append(kept_item)

        overtaken = self.overtaken

        use_backup_secrets = self.use_backup_secrets

        secrets_as_of: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.secrets_as_of, Unset):
            secrets_as_of = self.secrets_as_of.to_dict()

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "groups": groups,
                "restored": restored,
                "apps": apps,
                "kept": kept,
            }
        )
        if overtaken is not UNSET:
            field_dict["overtaken"] = overtaken
        if use_backup_secrets is not UNSET:
            field_dict["useBackupSecrets"] = use_backup_secrets
        if secrets_as_of is not UNSET:
            field_dict["secretsAsOf"] = secrets_as_of

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.undo_part import UndoPart
        from ..models.undo_done_kept_item import UndoDoneKeptItem
        from ..models.undo_done_groups import UndoDoneGroups
        from ..models.undo_done_secrets_as_of import UndoDoneSecretsAsOf

        d = dict(src_dict)
        app = d.pop("app")

        groups = UndoDoneGroups.from_dict(d.pop("groups"))

        restored = d.pop("restored")

        apps = []
        _apps = d.pop("apps")
        for apps_item_data in _apps:
            apps_item = UndoPart.from_dict(apps_item_data)

            apps.append(apps_item)

        kept = []
        _kept = d.pop("kept")
        for kept_item_data in _kept:
            kept_item = UndoDoneKeptItem.from_dict(kept_item_data)

            kept.append(kept_item)

        overtaken = d.pop("overtaken", UNSET)

        use_backup_secrets = d.pop("useBackupSecrets", UNSET)

        _secrets_as_of = d.pop("secretsAsOf", UNSET)
        secrets_as_of: Union[Unset, UndoDoneSecretsAsOf]
        if isinstance(_secrets_as_of, Unset):
            secrets_as_of = UNSET
        else:
            secrets_as_of = UndoDoneSecretsAsOf.from_dict(_secrets_as_of)

        undo_done = cls(
            app=app,
            groups=groups,
            restored=restored,
            apps=apps,
            kept=kept,
            overtaken=overtaken,
            use_backup_secrets=use_backup_secrets,
            secrets_as_of=secrets_as_of,
        )

        undo_done.additional_properties = d
        return undo_done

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
