from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

T = TypeVar("T", bound="Quotas")


@_attrs_define
class Quotas:
    """The per-account limits, and the compute and file limits of each organization (or personal account) that has no
    override. `maxFuelPerDeveloperPerDay` (0: no limit) is a decimal string; the others are JSON numbers.
    `maxTeamsPerOrg`, `maxMetadataBytesPerOrg` and `maxMetadataBytesPerAccount` bound what an organization, and the
    organizations an account owns, keep in the system state. `maxBodiesPerAccount`, the `maxViewStreams*` and
    `maxAnonymousViewStreams*` shares, `maxExportStreamsPerNode`, `maxRefExportStreamsPerNode` (the single-file exports,
    at most `maxExportStreamsPerNode`) and `maxEgressStartsPerMinute` cap the byte bodies, view streams, export streams
    and starts of bytes egress a node admits; each is at least 1, a share is at most the node's, and a change applies to
    the next body or stream (`409 UPGRADE_PENDING` while a node runs an earlier release and a cap is not its default).
    `maxClientConnectionsPerNode` (1 to 12288) and `maxReservedConnectionsPerNode` (1024 to 8192, for the cluster's
    nodes and the operator) are the connections a node takes, each at most a quarter of the files the node may open; a
    change applies to the next connection, and a lower one closes only connections that have not asked for anything yet
    (in the reserve: whose caller has not proven to be a node or the operator), with the same `409`. `backupKeptDays`
    and `deletedAppBackupKeptDays` (7 to 30: how long a node keeps every backup it wrote, and those of a deleted app),
    `restoreFilesKeptHours` (24 to 168: files brought back for a restore, and states built for one),
    `maxRestoreBuildHours` (1 to 24), and `backupLogBytesPerApp` (64 MiB to 4 GiB) and `backupLogBytesPerNode` (1 GiB to
    64 GiB, no less than one app's) are the backup limits: a change applies at a node's next look, build or backup pass,
    and a shorter time lets go of what is older then; with the same `409`.

        Attributes:
            max_apps_per_account (int):
            max_bundle_bytes_per_account (int):
            max_api_keys_per_account (int):
            max_orgs_per_account (int):
            max_accounts (int):
            max_file_bytes_per_org (int):
            max_concurrent_runs_per_org (int):
            compute_fuel_per_org (int):
            max_fuel_per_developer_per_day (str): an unsigned 64-bit integer as a decimal string, exact past 2^53
            max_teams_per_org (int):
            max_metadata_bytes_per_org (int):
            max_metadata_bytes_per_account (int):
            max_bodies_per_account (int):
            max_view_streams_per_node (int):
            max_view_streams_per_account (int):
            max_view_streams_per_app (int):
            max_anonymous_view_streams_per_app (int):
            max_anonymous_view_streams_per_node (int):
            max_egress_starts_per_minute (int):
            max_export_streams_per_node (int):
            max_ref_export_streams_per_node (int):
            max_client_connections_per_node (int):
            max_reserved_connections_per_node (int):
            backup_kept_days (int):
            deleted_app_backup_kept_days (int):
            restore_files_kept_hours (int):
            max_restore_build_hours (int):
            backup_log_bytes_per_app (int):
            backup_log_bytes_per_node (int):
    """

    max_apps_per_account: int
    max_bundle_bytes_per_account: int
    max_api_keys_per_account: int
    max_orgs_per_account: int
    max_accounts: int
    max_file_bytes_per_org: int
    max_concurrent_runs_per_org: int
    compute_fuel_per_org: int
    max_fuel_per_developer_per_day: str
    max_teams_per_org: int
    max_metadata_bytes_per_org: int
    max_metadata_bytes_per_account: int
    max_bodies_per_account: int
    max_view_streams_per_node: int
    max_view_streams_per_account: int
    max_view_streams_per_app: int
    max_anonymous_view_streams_per_app: int
    max_anonymous_view_streams_per_node: int
    max_egress_starts_per_minute: int
    max_export_streams_per_node: int
    max_ref_export_streams_per_node: int
    max_client_connections_per_node: int
    max_reserved_connections_per_node: int
    backup_kept_days: int
    deleted_app_backup_kept_days: int
    restore_files_kept_hours: int
    max_restore_build_hours: int
    backup_log_bytes_per_app: int
    backup_log_bytes_per_node: int
    additional_properties: dict[str, Any] = _attrs_field(init=False, factory=dict)

    def to_dict(self) -> dict[str, Any]:
        max_apps_per_account = self.max_apps_per_account

        max_bundle_bytes_per_account = self.max_bundle_bytes_per_account

        max_api_keys_per_account = self.max_api_keys_per_account

        max_orgs_per_account = self.max_orgs_per_account

        max_accounts = self.max_accounts

        max_file_bytes_per_org = self.max_file_bytes_per_org

        max_concurrent_runs_per_org = self.max_concurrent_runs_per_org

        compute_fuel_per_org = self.compute_fuel_per_org

        max_fuel_per_developer_per_day = self.max_fuel_per_developer_per_day

        max_teams_per_org = self.max_teams_per_org

        max_metadata_bytes_per_org = self.max_metadata_bytes_per_org

        max_metadata_bytes_per_account = self.max_metadata_bytes_per_account

        max_bodies_per_account = self.max_bodies_per_account

        max_view_streams_per_node = self.max_view_streams_per_node

        max_view_streams_per_account = self.max_view_streams_per_account

        max_view_streams_per_app = self.max_view_streams_per_app

        max_anonymous_view_streams_per_app = self.max_anonymous_view_streams_per_app

        max_anonymous_view_streams_per_node = self.max_anonymous_view_streams_per_node

        max_egress_starts_per_minute = self.max_egress_starts_per_minute

        max_export_streams_per_node = self.max_export_streams_per_node

        max_ref_export_streams_per_node = self.max_ref_export_streams_per_node

        max_client_connections_per_node = self.max_client_connections_per_node

        max_reserved_connections_per_node = self.max_reserved_connections_per_node

        backup_kept_days = self.backup_kept_days

        deleted_app_backup_kept_days = self.deleted_app_backup_kept_days

        restore_files_kept_hours = self.restore_files_kept_hours

        max_restore_build_hours = self.max_restore_build_hours

        backup_log_bytes_per_app = self.backup_log_bytes_per_app

        backup_log_bytes_per_node = self.backup_log_bytes_per_node

        field_dict: dict[str, Any] = {}
        field_dict.update(self.additional_properties)
        field_dict.update(
            {
                "maxAppsPerAccount": max_apps_per_account,
                "maxBundleBytesPerAccount": max_bundle_bytes_per_account,
                "maxApiKeysPerAccount": max_api_keys_per_account,
                "maxOrgsPerAccount": max_orgs_per_account,
                "maxAccounts": max_accounts,
                "maxFileBytesPerOrg": max_file_bytes_per_org,
                "maxConcurrentRunsPerOrg": max_concurrent_runs_per_org,
                "computeFuelPerOrg": compute_fuel_per_org,
                "maxFuelPerDeveloperPerDay": max_fuel_per_developer_per_day,
                "maxTeamsPerOrg": max_teams_per_org,
                "maxMetadataBytesPerOrg": max_metadata_bytes_per_org,
                "maxMetadataBytesPerAccount": max_metadata_bytes_per_account,
                "maxBodiesPerAccount": max_bodies_per_account,
                "maxViewStreamsPerNode": max_view_streams_per_node,
                "maxViewStreamsPerAccount": max_view_streams_per_account,
                "maxViewStreamsPerApp": max_view_streams_per_app,
                "maxAnonymousViewStreamsPerApp": max_anonymous_view_streams_per_app,
                "maxAnonymousViewStreamsPerNode": max_anonymous_view_streams_per_node,
                "maxEgressStartsPerMinute": max_egress_starts_per_minute,
                "maxExportStreamsPerNode": max_export_streams_per_node,
                "maxRefExportStreamsPerNode": max_ref_export_streams_per_node,
                "maxClientConnectionsPerNode": max_client_connections_per_node,
                "maxReservedConnectionsPerNode": max_reserved_connections_per_node,
                "backupKeptDays": backup_kept_days,
                "deletedAppBackupKeptDays": deleted_app_backup_kept_days,
                "restoreFilesKeptHours": restore_files_kept_hours,
                "maxRestoreBuildHours": max_restore_build_hours,
                "backupLogBytesPerApp": backup_log_bytes_per_app,
                "backupLogBytesPerNode": backup_log_bytes_per_node,
            }
        )

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        d = dict(src_dict)
        max_apps_per_account = d.pop("maxAppsPerAccount")

        max_bundle_bytes_per_account = d.pop("maxBundleBytesPerAccount")

        max_api_keys_per_account = d.pop("maxApiKeysPerAccount")

        max_orgs_per_account = d.pop("maxOrgsPerAccount")

        max_accounts = d.pop("maxAccounts")

        max_file_bytes_per_org = d.pop("maxFileBytesPerOrg")

        max_concurrent_runs_per_org = d.pop("maxConcurrentRunsPerOrg")

        compute_fuel_per_org = d.pop("computeFuelPerOrg")

        max_fuel_per_developer_per_day = d.pop("maxFuelPerDeveloperPerDay")

        max_teams_per_org = d.pop("maxTeamsPerOrg")

        max_metadata_bytes_per_org = d.pop("maxMetadataBytesPerOrg")

        max_metadata_bytes_per_account = d.pop("maxMetadataBytesPerAccount")

        max_bodies_per_account = d.pop("maxBodiesPerAccount")

        max_view_streams_per_node = d.pop("maxViewStreamsPerNode")

        max_view_streams_per_account = d.pop("maxViewStreamsPerAccount")

        max_view_streams_per_app = d.pop("maxViewStreamsPerApp")

        max_anonymous_view_streams_per_app = d.pop("maxAnonymousViewStreamsPerApp")

        max_anonymous_view_streams_per_node = d.pop("maxAnonymousViewStreamsPerNode")

        max_egress_starts_per_minute = d.pop("maxEgressStartsPerMinute")

        max_export_streams_per_node = d.pop("maxExportStreamsPerNode")

        max_ref_export_streams_per_node = d.pop("maxRefExportStreamsPerNode")

        max_client_connections_per_node = d.pop("maxClientConnectionsPerNode")

        max_reserved_connections_per_node = d.pop("maxReservedConnectionsPerNode")

        backup_kept_days = d.pop("backupKeptDays")

        deleted_app_backup_kept_days = d.pop("deletedAppBackupKeptDays")

        restore_files_kept_hours = d.pop("restoreFilesKeptHours")

        max_restore_build_hours = d.pop("maxRestoreBuildHours")

        backup_log_bytes_per_app = d.pop("backupLogBytesPerApp")

        backup_log_bytes_per_node = d.pop("backupLogBytesPerNode")

        quotas = cls(
            max_apps_per_account=max_apps_per_account,
            max_bundle_bytes_per_account=max_bundle_bytes_per_account,
            max_api_keys_per_account=max_api_keys_per_account,
            max_orgs_per_account=max_orgs_per_account,
            max_accounts=max_accounts,
            max_file_bytes_per_org=max_file_bytes_per_org,
            max_concurrent_runs_per_org=max_concurrent_runs_per_org,
            compute_fuel_per_org=compute_fuel_per_org,
            max_fuel_per_developer_per_day=max_fuel_per_developer_per_day,
            max_teams_per_org=max_teams_per_org,
            max_metadata_bytes_per_org=max_metadata_bytes_per_org,
            max_metadata_bytes_per_account=max_metadata_bytes_per_account,
            max_bodies_per_account=max_bodies_per_account,
            max_view_streams_per_node=max_view_streams_per_node,
            max_view_streams_per_account=max_view_streams_per_account,
            max_view_streams_per_app=max_view_streams_per_app,
            max_anonymous_view_streams_per_app=max_anonymous_view_streams_per_app,
            max_anonymous_view_streams_per_node=max_anonymous_view_streams_per_node,
            max_egress_starts_per_minute=max_egress_starts_per_minute,
            max_export_streams_per_node=max_export_streams_per_node,
            max_ref_export_streams_per_node=max_ref_export_streams_per_node,
            max_client_connections_per_node=max_client_connections_per_node,
            max_reserved_connections_per_node=max_reserved_connections_per_node,
            backup_kept_days=backup_kept_days,
            deleted_app_backup_kept_days=deleted_app_backup_kept_days,
            restore_files_kept_hours=restore_files_kept_hours,
            max_restore_build_hours=max_restore_build_hours,
            backup_log_bytes_per_app=backup_log_bytes_per_app,
            backup_log_bytes_per_node=backup_log_bytes_per_node,
        )

        quotas.additional_properties = d
        return quotas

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
