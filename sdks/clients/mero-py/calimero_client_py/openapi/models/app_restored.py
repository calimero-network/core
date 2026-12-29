from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import Union

if TYPE_CHECKING:
    from ..models.group_status import GroupStatus
    from ..models.app_restored_backup import AppRestoredBackup


T = TypeVar("T", bound="AppRestored")


@_attrs_define
class AppRestored:
    """An app restored from a backup or a recovery file: its new group, the rows seeded, the backup it came from and the
    group's status once every replica holds it. `useBackupSecrets`: the caller chose the backup's secret values.
    `secretsAsOf`: the app's present ones could not be read again once the restore was logged, so one changed since then
    (Unix seconds) may have its older value: set it again.

        Attributes:
            app (str):
            group (int):
            rows (int):
            backup (AppRestoredBackup):
            status (GroupStatus): A Raft group's status as one node sees it: the leader (`null`: none known), whether this
                node is it, the term, the last log index (`null`: an empty log), the applied index, and the voters and learners.
            use_backup_secrets (Union[Unset, bool]):
            secrets_as_of (Union[Unset, int]):
    """

    app: str
    group: int
    rows: int
    backup: "AppRestoredBackup"
    status: "GroupStatus"
    use_backup_secrets: Union[Unset, bool] = UNSET
    secrets_as_of: Union[Unset, int] = UNSET
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.group_status import GroupStatus
        from ..models.app_restored_backup import AppRestoredBackup

        app = self.app

        group = self.group

        rows = self.rows

        backup = self.backup.to_dict()

        status = self.status.to_dict()

        use_backup_secrets = self.use_backup_secrets

        secrets_as_of = self.secrets_as_of

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "app": app,
                "group": group,
                "rows": rows,
                "backup": backup,
                "status": status,
            }
        )
        if use_backup_secrets is not UNSET:
            field_dict["useBackupSecrets"] = use_backup_secrets
        if secrets_as_of is not UNSET:
            field_dict["secretsAsOf"] = secrets_as_of

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.group_status import GroupStatus
        from ..models.app_restored_backup import AppRestoredBackup

        d = dict(src_dict)
        app = d.pop("app")

        group = d.pop("group")

        rows = d.pop("rows")

        backup = AppRestoredBackup.from_dict(d.pop("backup"))

        status = GroupStatus.from_dict(d.pop("status"))

        use_backup_secrets = d.pop("useBackupSecrets", UNSET)

        secrets_as_of = d.pop("secretsAsOf", UNSET)

        app_restored = cls(
            app=app,
            group=group,
            rows=rows,
            backup=backup,
            status=status,
            use_backup_secrets=use_backup_secrets,
            secrets_as_of=secrets_as_of,
        )

        app_restored.additional_properties = d
        return app_restored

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
