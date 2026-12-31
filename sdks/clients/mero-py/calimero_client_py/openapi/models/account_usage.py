from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast

if TYPE_CHECKING:
    from ..models.quotas import Quotas
    from ..models.account_usage_file_bytes import AccountUsageFileBytes


T = TypeVar("T", bound="AccountUsage")


@_attrs_define
class AccountUsage:
    """`GET /auth/usage`: what the account uses against the quotas, and its developer usage today (64-bit sums as decimal
    strings).

        Attributes:
            apps (int):
            bundle_bytes (str): an unsigned 64-bit integer as a decimal string, exact past 2^53
            api_keys (int):
            orgs_owned (int):
            file_bytes (AccountUsageFileBytes):
            quotas (Quotas): The per-account limits, and the compute and file limits of each organization (or personal
                account) that has no override. `maxFuelPerDeveloperPerDay` (0: no limit) is a decimal string; the others are
                JSON numbers. `maxTeamsPerOrg`, `maxMetadataBytesPerOrg` and `maxMetadataBytesPerAccount` bound what an
                organization, and the organizations an account owns, keep in the system state. `maxBodiesPerAccount`, the
                `maxViewStreams*` and `maxAnonymousViewStreams*` shares, `maxExportStreamsPerNode`, `maxRefExportStreamsPerNode`
                (the single-file exports, at most `maxExportStreamsPerNode`) and `maxEgressStartsPerMinute` cap the byte bodies,
                view streams, export streams and starts of bytes egress a node admits; each is at least 1, a share is at most
                the node's, and a change applies to the next body or stream (`409 UPGRADE_PENDING` while a node runs an earlier
                release and a cap is not its default). `maxClientConnectionsPerNode` (1 to 12288) and
                `maxReservedConnectionsPerNode` (1024 to 8192, for the cluster's nodes and the operator) are the connections a
                node takes, each at most a quarter of the files the node may open; a change applies to the next connection, and
                a lower one closes only connections that have not asked for anything yet (in the reserve: whose caller has not
                proven to be a node or the operator), with the same `409`. `backupKeptDays` and `deletedAppBackupKeptDays` (7 to
                30: how long a node keeps every backup it wrote, and those of a deleted app), `restoreFilesKeptHours` (24 to
                168: files brought back for a restore, and states built for one), `maxRestoreBuildHours` (1 to 24), and
                `backupLogBytesPerApp` (64 MiB to 4 GiB) and `backupLogBytesPerNode` (1 GiB to 64 GiB, no less than one app's)
                are the backup limits: a change applies at a node's next look, build or backup pass, and a shorter time lets go
                of what is older then; with the same `409`.
            developer_fuel_today (str): an unsigned 64-bit integer as a decimal string, exact past 2^53
            developer_writes_today (str): an unsigned 64-bit integer as a decimal string, exact past 2^53
    """

    apps: int
    bundle_bytes: str
    api_keys: int
    orgs_owned: int
    file_bytes: "AccountUsageFileBytes"
    quotas: "Quotas"
    developer_fuel_today: str
    developer_writes_today: str
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        from ..models.quotas import Quotas
        from ..models.account_usage_file_bytes import AccountUsageFileBytes

        apps = self.apps

        bundle_bytes = self.bundle_bytes

        api_keys = self.api_keys

        orgs_owned = self.orgs_owned

        file_bytes = self.file_bytes.to_dict()

        quotas = self.quotas.to_dict()

        developer_fuel_today = self.developer_fuel_today

        developer_writes_today = self.developer_writes_today

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "apps": apps,
                "bundleBytes": bundle_bytes,
                "apiKeys": api_keys,
                "orgsOwned": orgs_owned,
                "fileBytes": file_bytes,
                "quotas": quotas,
                "developerFuelToday": developer_fuel_today,
                "developerWritesToday": developer_writes_today,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.quotas import Quotas
        from ..models.account_usage_file_bytes import AccountUsageFileBytes

        d = dict(src_dict)
        apps = d.pop("apps")

        bundle_bytes = d.pop("bundleBytes")

        api_keys = d.pop("apiKeys")

        orgs_owned = d.pop("orgsOwned")

        file_bytes = AccountUsageFileBytes.from_dict(d.pop("fileBytes"))

        quotas = Quotas.from_dict(d.pop("quotas"))

        developer_fuel_today = d.pop("developerFuelToday")

        developer_writes_today = d.pop("developerWritesToday")

        account_usage = cls(
            apps=apps,
            bundle_bytes=bundle_bytes,
            api_keys=api_keys,
            orgs_owned=orgs_owned,
            file_bytes=file_bytes,
            quotas=quotas,
            developer_fuel_today=developer_fuel_today,
            developer_writes_today=developer_writes_today,
        )

        account_usage.additional_properties = d
        return account_usage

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
