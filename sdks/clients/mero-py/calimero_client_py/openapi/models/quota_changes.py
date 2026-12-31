from collections.abc import Mapping
from typing import Any, TypeVar, Optional, BinaryIO, TextIO, TYPE_CHECKING, Generator

from attrs import define as _attrs_define
from attrs import field as _attrs_field

from ..types import UNSET, Unset

from typing import cast
from typing import cast, Union
from typing import Union

if TYPE_CHECKING:
    from ..models.operator_proof import OperatorProof


T = TypeVar("T", bound="QuotaChanges")


@_attrs_define
class QuotaChanges:
    """The limits `POST /ops/quotas` changes, each optional: without `org`, the cluster's (those `GET /ops/quotas` answers,
    `maxFuelPerDeveloperPerDay` a decimal string; a byte or connection cap or a backup limit out of range is refused
    `400 BAD_REQUEST` naming it); with `org`, one payer's (`maxConcurrentRuns`, `computeFuel` a decimal string,
    `maxFileBytes`, `maxOrgs`, `uncompressedBackups`; `null` clears one). `orgs` is ignored. Any other property is
    refused `400 UNKNOWN_QUOTA`.

        Attributes:
            org (Union[Unset, str]):
            operator_proof (Union[Unset, OperatorProof]): The operator key's Ed25519 signature (hex) over the statement a
                `428 OPERATOR_SIGNATURE_REQUIRED` named, with that statement's nonce, or better one of the signer's own in the
                same form, whose expiry its own clock names.
            orgs (Union[Unset, Any]): Free-form JSON: its shape is not this API's (see the description around it for whose
                it is).
            max_apps_per_account (Union[Unset, int]):
            max_bundle_bytes_per_account (Union[Unset, int]):
            max_api_keys_per_account (Union[Unset, int]):
            max_orgs_per_account (Union[Unset, int]):
            max_accounts (Union[Unset, int]):
            max_file_bytes_per_org (Union[Unset, int]):
            max_concurrent_runs_per_org (Union[Unset, int]):
            compute_fuel_per_org (Union[Unset, int]):
            max_fuel_per_developer_per_day (Union[Unset, str]): an unsigned 64-bit integer as a decimal string, exact past
                2^53
            max_teams_per_org (Union[Unset, int]):
            max_metadata_bytes_per_org (Union[Unset, int]):
            max_metadata_bytes_per_account (Union[Unset, int]):
            max_bodies_per_account (Union[Unset, int]):
            max_view_streams_per_node (Union[Unset, int]):
            max_view_streams_per_account (Union[Unset, int]):
            max_view_streams_per_app (Union[Unset, int]):
            max_anonymous_view_streams_per_app (Union[Unset, int]):
            max_anonymous_view_streams_per_node (Union[Unset, int]):
            max_egress_starts_per_minute (Union[Unset, int]):
            max_export_streams_per_node (Union[Unset, int]):
            max_ref_export_streams_per_node (Union[Unset, int]):
            max_client_connections_per_node (Union[Unset, int]):
            max_reserved_connections_per_node (Union[Unset, int]):
            backup_kept_days (Union[Unset, int]):
            deleted_app_backup_kept_days (Union[Unset, int]):
            restore_files_kept_hours (Union[Unset, int]):
            max_restore_build_hours (Union[Unset, int]):
            backup_log_bytes_per_app (Union[Unset, int]):
            backup_log_bytes_per_node (Union[Unset, int]):
            max_concurrent_runs (Union[None, Unset, int]):
            compute_fuel (Union[None, Unset, str]): an unsigned 64-bit integer as a decimal string, exact past 2^53
            max_file_bytes (Union[None, Unset, int]):
            max_orgs (Union[None, Unset, int]):
            uncompressed_backups (Union[None, Unset, bool]):
    """

    org: Union[Unset, str] = UNSET
    operator_proof: Union[Unset, "OperatorProof"] = UNSET
    orgs: Union[Unset, Any] = UNSET
    max_apps_per_account: Union[Unset, int] = UNSET
    max_bundle_bytes_per_account: Union[Unset, int] = UNSET
    max_api_keys_per_account: Union[Unset, int] = UNSET
    max_orgs_per_account: Union[Unset, int] = UNSET
    max_accounts: Union[Unset, int] = UNSET
    max_file_bytes_per_org: Union[Unset, int] = UNSET
    max_concurrent_runs_per_org: Union[Unset, int] = UNSET
    compute_fuel_per_org: Union[Unset, int] = UNSET
    max_fuel_per_developer_per_day: Union[Unset, str] = UNSET
    max_teams_per_org: Union[Unset, int] = UNSET
    max_metadata_bytes_per_org: Union[Unset, int] = UNSET
    max_metadata_bytes_per_account: Union[Unset, int] = UNSET
    max_bodies_per_account: Union[Unset, int] = UNSET
    max_view_streams_per_node: Union[Unset, int] = UNSET
    max_view_streams_per_account: Union[Unset, int] = UNSET
    max_view_streams_per_app: Union[Unset, int] = UNSET
    max_anonymous_view_streams_per_app: Union[Unset, int] = UNSET
    max_anonymous_view_streams_per_node: Union[Unset, int] = UNSET
    max_egress_starts_per_minute: Union[Unset, int] = UNSET
    max_export_streams_per_node: Union[Unset, int] = UNSET
    max_ref_export_streams_per_node: Union[Unset, int] = UNSET
    max_client_connections_per_node: Union[Unset, int] = UNSET
    max_reserved_connections_per_node: Union[Unset, int] = UNSET
    backup_kept_days: Union[Unset, int] = UNSET
    deleted_app_backup_kept_days: Union[Unset, int] = UNSET
    restore_files_kept_hours: Union[Unset, int] = UNSET
    max_restore_build_hours: Union[Unset, int] = UNSET
    backup_log_bytes_per_app: Union[Unset, int] = UNSET
    backup_log_bytes_per_node: Union[Unset, int] = UNSET
    max_concurrent_runs: Union[None, Unset, int] = UNSET
    compute_fuel: Union[None, Unset, str] = UNSET
    max_file_bytes: Union[None, Unset, int] = UNSET
    max_orgs: Union[None, Unset, int] = UNSET
    uncompressed_backups: Union[None, Unset, bool] = UNSET

    def to_dict(self) -> dict[str, Any]:
        from ..models.operator_proof import OperatorProof

        org = self.org

        operator_proof: Union[Unset, dict[str, Any]] = UNSET
        if not isinstance(self.operator_proof, Unset):
            operator_proof = self.operator_proof.to_dict()

        orgs = self.orgs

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

        max_concurrent_runs: Union[None, Unset, int]
        if isinstance(self.max_concurrent_runs, Unset):
            max_concurrent_runs = UNSET
        else:
            max_concurrent_runs = self.max_concurrent_runs

        compute_fuel: Union[None, Unset, str]
        if isinstance(self.compute_fuel, Unset):
            compute_fuel = UNSET
        else:
            compute_fuel = self.compute_fuel

        max_file_bytes: Union[None, Unset, int]
        if isinstance(self.max_file_bytes, Unset):
            max_file_bytes = UNSET
        else:
            max_file_bytes = self.max_file_bytes

        max_orgs: Union[None, Unset, int]
        if isinstance(self.max_orgs, Unset):
            max_orgs = UNSET
        else:
            max_orgs = self.max_orgs

        uncompressed_backups: Union[None, Unset, bool]
        if isinstance(self.uncompressed_backups, Unset):
            uncompressed_backups = UNSET
        else:
            uncompressed_backups = self.uncompressed_backups

        field_dict: dict[str, Any] = {}

        field_dict.update({})
        if org is not UNSET:
            field_dict["org"] = org
        if operator_proof is not UNSET:
            field_dict["operatorProof"] = operator_proof
        if orgs is not UNSET:
            field_dict["orgs"] = orgs
        if max_apps_per_account is not UNSET:
            field_dict["maxAppsPerAccount"] = max_apps_per_account
        if max_bundle_bytes_per_account is not UNSET:
            field_dict["maxBundleBytesPerAccount"] = max_bundle_bytes_per_account
        if max_api_keys_per_account is not UNSET:
            field_dict["maxApiKeysPerAccount"] = max_api_keys_per_account
        if max_orgs_per_account is not UNSET:
            field_dict["maxOrgsPerAccount"] = max_orgs_per_account
        if max_accounts is not UNSET:
            field_dict["maxAccounts"] = max_accounts
        if max_file_bytes_per_org is not UNSET:
            field_dict["maxFileBytesPerOrg"] = max_file_bytes_per_org
        if max_concurrent_runs_per_org is not UNSET:
            field_dict["maxConcurrentRunsPerOrg"] = max_concurrent_runs_per_org
        if compute_fuel_per_org is not UNSET:
            field_dict["computeFuelPerOrg"] = compute_fuel_per_org
        if max_fuel_per_developer_per_day is not UNSET:
            field_dict["maxFuelPerDeveloperPerDay"] = max_fuel_per_developer_per_day
        if max_teams_per_org is not UNSET:
            field_dict["maxTeamsPerOrg"] = max_teams_per_org
        if max_metadata_bytes_per_org is not UNSET:
            field_dict["maxMetadataBytesPerOrg"] = max_metadata_bytes_per_org
        if max_metadata_bytes_per_account is not UNSET:
            field_dict["maxMetadataBytesPerAccount"] = max_metadata_bytes_per_account
        if max_bodies_per_account is not UNSET:
            field_dict["maxBodiesPerAccount"] = max_bodies_per_account
        if max_view_streams_per_node is not UNSET:
            field_dict["maxViewStreamsPerNode"] = max_view_streams_per_node
        if max_view_streams_per_account is not UNSET:
            field_dict["maxViewStreamsPerAccount"] = max_view_streams_per_account
        if max_view_streams_per_app is not UNSET:
            field_dict["maxViewStreamsPerApp"] = max_view_streams_per_app
        if max_anonymous_view_streams_per_app is not UNSET:
            field_dict["maxAnonymousViewStreamsPerApp"] = (
                max_anonymous_view_streams_per_app
            )
        if max_anonymous_view_streams_per_node is not UNSET:
            field_dict["maxAnonymousViewStreamsPerNode"] = (
                max_anonymous_view_streams_per_node
            )
        if max_egress_starts_per_minute is not UNSET:
            field_dict["maxEgressStartsPerMinute"] = max_egress_starts_per_minute
        if max_export_streams_per_node is not UNSET:
            field_dict["maxExportStreamsPerNode"] = max_export_streams_per_node
        if max_ref_export_streams_per_node is not UNSET:
            field_dict["maxRefExportStreamsPerNode"] = max_ref_export_streams_per_node
        if max_client_connections_per_node is not UNSET:
            field_dict["maxClientConnectionsPerNode"] = max_client_connections_per_node
        if max_reserved_connections_per_node is not UNSET:
            field_dict["maxReservedConnectionsPerNode"] = (
                max_reserved_connections_per_node
            )
        if backup_kept_days is not UNSET:
            field_dict["backupKeptDays"] = backup_kept_days
        if deleted_app_backup_kept_days is not UNSET:
            field_dict["deletedAppBackupKeptDays"] = deleted_app_backup_kept_days
        if restore_files_kept_hours is not UNSET:
            field_dict["restoreFilesKeptHours"] = restore_files_kept_hours
        if max_restore_build_hours is not UNSET:
            field_dict["maxRestoreBuildHours"] = max_restore_build_hours
        if backup_log_bytes_per_app is not UNSET:
            field_dict["backupLogBytesPerApp"] = backup_log_bytes_per_app
        if backup_log_bytes_per_node is not UNSET:
            field_dict["backupLogBytesPerNode"] = backup_log_bytes_per_node
        if max_concurrent_runs is not UNSET:
            field_dict["maxConcurrentRuns"] = max_concurrent_runs
        if compute_fuel is not UNSET:
            field_dict["computeFuel"] = compute_fuel
        if max_file_bytes is not UNSET:
            field_dict["maxFileBytes"] = max_file_bytes
        if max_orgs is not UNSET:
            field_dict["maxOrgs"] = max_orgs
        if uncompressed_backups is not UNSET:
            field_dict["uncompressedBackups"] = uncompressed_backups

        return field_dict

    @classmethod
    def from_dict(cls: type[T], src_dict: Mapping[str, Any]) -> T:
        from ..models.operator_proof import OperatorProof

        d = dict(src_dict)
        org = d.pop("org", UNSET)

        _operator_proof = d.pop("operatorProof", UNSET)
        operator_proof: Union[Unset, OperatorProof]
        if isinstance(_operator_proof, Unset):
            operator_proof = UNSET
        else:
            operator_proof = OperatorProof.from_dict(_operator_proof)

        orgs = d.pop("orgs", UNSET)

        max_apps_per_account = d.pop("maxAppsPerAccount", UNSET)

        max_bundle_bytes_per_account = d.pop("maxBundleBytesPerAccount", UNSET)

        max_api_keys_per_account = d.pop("maxApiKeysPerAccount", UNSET)

        max_orgs_per_account = d.pop("maxOrgsPerAccount", UNSET)

        max_accounts = d.pop("maxAccounts", UNSET)

        max_file_bytes_per_org = d.pop("maxFileBytesPerOrg", UNSET)

        max_concurrent_runs_per_org = d.pop("maxConcurrentRunsPerOrg", UNSET)

        compute_fuel_per_org = d.pop("computeFuelPerOrg", UNSET)

        max_fuel_per_developer_per_day = d.pop("maxFuelPerDeveloperPerDay", UNSET)

        max_teams_per_org = d.pop("maxTeamsPerOrg", UNSET)

        max_metadata_bytes_per_org = d.pop("maxMetadataBytesPerOrg", UNSET)

        max_metadata_bytes_per_account = d.pop("maxMetadataBytesPerAccount", UNSET)

        max_bodies_per_account = d.pop("maxBodiesPerAccount", UNSET)

        max_view_streams_per_node = d.pop("maxViewStreamsPerNode", UNSET)

        max_view_streams_per_account = d.pop("maxViewStreamsPerAccount", UNSET)

        max_view_streams_per_app = d.pop("maxViewStreamsPerApp", UNSET)

        max_anonymous_view_streams_per_app = d.pop(
            "maxAnonymousViewStreamsPerApp", UNSET
        )

        max_anonymous_view_streams_per_node = d.pop(
            "maxAnonymousViewStreamsPerNode", UNSET
        )

        max_egress_starts_per_minute = d.pop("maxEgressStartsPerMinute", UNSET)

        max_export_streams_per_node = d.pop("maxExportStreamsPerNode", UNSET)

        max_ref_export_streams_per_node = d.pop("maxRefExportStreamsPerNode", UNSET)

        max_client_connections_per_node = d.pop("maxClientConnectionsPerNode", UNSET)

        max_reserved_connections_per_node = d.pop(
            "maxReservedConnectionsPerNode", UNSET
        )

        backup_kept_days = d.pop("backupKeptDays", UNSET)

        deleted_app_backup_kept_days = d.pop("deletedAppBackupKeptDays", UNSET)

        restore_files_kept_hours = d.pop("restoreFilesKeptHours", UNSET)

        max_restore_build_hours = d.pop("maxRestoreBuildHours", UNSET)

        backup_log_bytes_per_app = d.pop("backupLogBytesPerApp", UNSET)

        backup_log_bytes_per_node = d.pop("backupLogBytesPerNode", UNSET)

        def _parse_max_concurrent_runs(data: object) -> Union[None, Unset, int]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, int], data)

        max_concurrent_runs = _parse_max_concurrent_runs(
            d.pop("maxConcurrentRuns", UNSET)
        )

        def _parse_compute_fuel(data: object) -> Union[None, Unset, str]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, str], data)

        compute_fuel = _parse_compute_fuel(d.pop("computeFuel", UNSET))

        def _parse_max_file_bytes(data: object) -> Union[None, Unset, int]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, int], data)

        max_file_bytes = _parse_max_file_bytes(d.pop("maxFileBytes", UNSET))

        def _parse_max_orgs(data: object) -> Union[None, Unset, int]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, int], data)

        max_orgs = _parse_max_orgs(d.pop("maxOrgs", UNSET))

        def _parse_uncompressed_backups(data: object) -> Union[None, Unset, bool]:
            if data is None:
                return data
            if isinstance(data, Unset):
                return data
            return cast(Union[None, Unset, bool], data)

        uncompressed_backups = _parse_uncompressed_backups(
            d.pop("uncompressedBackups", UNSET)
        )

        quota_changes = cls(
            org=org,
            operator_proof=operator_proof,
            orgs=orgs,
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
            max_concurrent_runs=max_concurrent_runs,
            compute_fuel=compute_fuel,
            max_file_bytes=max_file_bytes,
            max_orgs=max_orgs,
            uncompressed_backups=uncompressed_backups,
        )

        return quota_changes
